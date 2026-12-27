//! The outbox: outgoing mail from "queued" to "sent" (its copy for Sent still due) to gone, or
//! parked as failed mail when the SMTP server refuses it for good.
//!
//! Every step is committed durably, and the bytes are a durable blob: once [`Engine::send`]
//! returns, a crash or power loss cannot lose the mail. It is never sent twice unasked: it is
//! "sending" (durably) before it goes to the SMTP server, and the step to "sent" and the mark of
//! its original are one durable transaction after the server took it; mail a crash left
//! "sending" may have gone out, so it is parked as failed mail for the user to retry or
//! discard. Queued mail may be held for an undo window ([`Engine::undo_send`]) until it is
//! "sending".

use crate::actor::ActorContext;
use crate::connector::Connector;
use crate::crypto::Protection;
use crate::engine::{ActionId, Engine, FailedDraft, SendOptions, UndoneSend};
use crate::error::Error;
use crate::operations::{MailboxRole, OriginalMark, OutboxEnvelope, OutgoingMail, now_millis};
use crate::replay::report;
use hermod_core::{AccountId, MessageId};
use hermod_imap::ImapSession;
use hermod_protocol::{EngineEvent, FailedMail};
use hermod_store::{Batch, NewOutgoing, OutboxState, OutgoingEntry, Store, TakenOutgoing};
use std::collections::HashMap;
use std::sync::PoisonError;

/// What was written in encrypted mail held for undo whose account has no own key, by action
/// ([`Engine::undo_send`]): kept in memory only, since a draft of it would be plaintext on disk
/// and on the server. Gone once the undo window closed (or Hermod quits: the mail is sent).
#[derive(Default)]
pub(crate) struct HeldDrafts {
    actions: HashMap<ActionId, (i64, FailedDraft)>,
}

impl HeldDrafts {
    /// Keeps `draft` of `action` until `due` (Unix milliseconds); forgets the expired.
    pub(crate) fn remember(&mut self, action: ActionId, due: i64, draft: FailedDraft) {
        let now = now_millis();
        self.actions.retain(|_, (until, _)| *until > now);
        self.actions.insert(action, (due, draft));
    }

    /// The draft of `action`, once.
    fn take(&mut self, action: ActionId) -> Option<FailedDraft> {
        self.actions.remove(&action).map(|(_, draft)| draft)
    }
}

/// One copy of a message to queue: its bytes and envelope.
pub(crate) struct QueuedCopy {
    pub(crate) raw: Vec<u8>,
    pub(crate) envelope: OutboxEnvelope,
}

impl<C: Connector> Engine<C> {
    /// Queues the copies of one message together, durably (all or none); the original is
    /// marked and the draft it was written in removed once the first copy is sent. Removes the
    /// refused mail it replaces in the same transaction.
    pub(crate) async fn enqueue_copies(
        &self,
        account: &AccountId,
        copies: Vec<(hermod_mime::ComposedMessage, bool)>,
        options: SendOptions,
        replaces_failed: Option<i64>,
    ) -> Result<ActionId, Error> {
        let mut original = match options.original {
            Some((message, kind)) => Some(OriginalMark::new(
                message,
                kind,
                self.is_local_original(message).await?,
            )),
            None => None,
        };
        let mut queued = Vec::new();
        for (composed, skip_sent_copy) in copies {
            let mail = outgoing_mail(composed, skip_sent_copy)?;
            queued.push(QueuedCopy {
                raw: mail.raw.into_bytes(),
                envelope: OutboxEnvelope {
                    envelope_from: mail.envelope_from,
                    recipients: mail.recipients,
                    skip_sent_copy,
                    original: original.take(),
                    draft: options.draft,
                },
            });
        }
        let hold = self.hold_until();
        let queue_account = account.clone();
        let batch = self
            .store
            .try_run(move |store| {
                let blobs = queued
                    .iter()
                    .map(|copy| store.write_durable_blob(&copy.raw))
                    .collect::<Result<Vec<_>, _>>()?;
                store.durably(|store| {
                    let batch = store.new_batch()?;
                    for (copy, blob) in queued.iter().zip(&blobs) {
                        let envelope = serde_json::to_string(&copy.envelope)?;
                        let mail = NewOutgoing {
                            batch,
                            blob,
                            envelope: &envelope,
                            not_before: hold,
                        };
                        store.add_outgoing(&queue_account, &mail)?;
                    }
                    if let Some(failed) = replaces_failed {
                        store.remove_outgoing(failed, OutboxState::Failed)?;
                    }
                    Ok::<_, Error>(batch)
                })
            })
            .await?;
        self.replay_soon(account).await?;
        Ok(ActionId(batch.0))
    }

    /// Takes queued mail back while its undo window is open: it is not sent, and comes back as
    /// the draft it was built from, with the protection it was to be sent with. Encrypted mail
    /// comes back as its sealed draft ([`UndoneSend::Sealed`]): the queued bytes are
    /// ciphertext; without an own key as what was written, kept in memory meanwhile
    /// ([`HeldDrafts`]). Too late once the window closed.
    pub async fn undo_send(&self, action: ActionId) -> Result<UndoneSend, Error> {
        let taken = self
            .store
            .run(move |store| store.take_held_outgoing(Batch(action.0), now_millis()))
            .await?
            .ok_or(Error::TooLateToUndo)?;
        let held = self
            .held_drafts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(action);
        // The visible copy (the one kept in Sent) carries every recipient but the Bcc ones of
        // S/MIME, which have copies of their own.
        let mut recipients = Vec::new();
        let mut visible = None;
        let mut original = None;
        let mut saved = None;
        for TakenOutgoing { entry, raw } in taken {
            let envelope: OutboxEnvelope = serde_json::from_str(&entry.envelope)?;
            recipients.extend(envelope.recipients);
            original = original.or(envelope.original);
            saved = saved.or(envelope.draft);
            if !envelope.skip_sent_copy {
                visible = Some((entry.account, raw));
            }
        }
        let (account, raw) = visible.ok_or(Error::TooLateToUndo)?;
        let saved = self.saved_draft(saved).await?;
        if let Some(mut held) = held {
            held.options.draft = saved;
            return Ok(UndoneSend::Fields(Box::new(held)));
        }
        let structure = hermod_mime::security_structure(&raw);
        if structure.is_encrypted()
            && let Some(sealed) = saved
        {
            return Ok(UndoneSend::Sealed(sealed));
        }
        let protection = protection_of_sent(&structure);
        Ok(UndoneSend::Fields(Box::new(FailedDraft {
            account,
            draft: hermod_mime::draft_of_sent(&raw, &recipients),
            options: SendOptions {
                original: original.map(|original| (original.message, original.kind())),
                protection,
                draft: saved,
                // It was queued unencrypted, so that was settled.
                unencrypted_chosen: !protection.encrypt,
                signature: hermod_protocol::DraftSigned::InText,
            },
        })))
    }

    /// The saved draft `id` if it is still there (the user may have discarded it meanwhile).
    pub(crate) async fn saved_draft(&self, id: Option<i64>) -> Result<Option<i64>, Error> {
        let Some(id) = id else {
            return Ok(None);
        };
        match self.store.run(move |store| store.draft(id)).await {
            Ok(_) => Ok(Some(id)),
            Err(Error::Store(hermod_store::Error::UnknownDraft(_))) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Outgoing mail of every account the SMTP server refused, oldest first.
    pub async fn failed_mail(&self) -> Result<Vec<FailedMail>, Error> {
        let failed = self
            .store
            .run(|store| {
                let entries = store.outgoing_in_state(None, OutboxState::Failed)?;
                entries
                    .into_iter()
                    .map(|entry| {
                        let raw = store.outgoing_raw(entry.id).unwrap_or_default();
                        Ok((entry, raw))
                    })
                    .collect::<Result<Vec<_>, hermod_store::Error>>()
            })
            .await?;
        Ok(failed
            .into_iter()
            .map(|(entry, raw)| {
                let envelope = serde_json::from_str::<OutboxEnvelope>(&entry.envelope).ok();
                FailedMail {
                    id: entry.id,
                    account: entry.account.to_string(),
                    subject: hermod_mime::index_fields(&raw).envelope.subject,
                    recipients: envelope.map_or_else(Vec::new, |envelope| envelope.recipients),
                    error: entry.error.unwrap_or_default(),
                }
            })
            .collect())
    }

    /// Queues refused mail for sending again, unchanged.
    pub async fn retry_failed_mail(&self, id: i64) -> Result<(), Error> {
        // Checked while changing: it may have been discarded (or retried) meanwhile.
        let account = self
            .store
            .run(move |store| {
                store.durably(|store| {
                    let entry = store.outgoing(id)?;
                    let retried = store.set_outgoing_state(
                        id,
                        OutboxState::Failed,
                        OutboxState::Queued,
                        None,
                    )?;
                    Ok(retried.then_some(entry.account))
                })
            })
            .await;
        match account {
            Ok(Some(account)) => self.replay_soon(&account).await,
            Ok(None) | Err(Error::Store(hermod_store::Error::UnknownOutgoing(_))) => {
                Err(Error::UnknownFailedMail(id))
            }
            Err(error) => Err(error),
        }
    }

    /// Drops refused mail for good (after the user edited and sent it again, or gave up).
    pub async fn discard_failed_mail(&self, id: i64) -> Result<(), Error> {
        let removed = self
            .store
            .run(move |store| store.durably(|store| store.remove_outgoing(id, OutboxState::Failed)))
            .await?;
        if removed {
            Ok(())
        } else {
            Err(Error::UnknownFailedMail(id))
        }
    }

    /// The account, bytes and envelope of the refused mail `id`.
    pub(crate) async fn failed(
        &self,
        id: i64,
    ) -> Result<(AccountId, Vec<u8>, OutboxEnvelope), Error> {
        let found = self
            .store
            .run(move |store| {
                let entry = store.outgoing(id)?;
                let raw = store.outgoing_raw(id)?;
                Ok((entry, raw))
            })
            .await;
        let (entry, raw) = match found {
            Ok(found) => found,
            Err(Error::Store(hermod_store::Error::UnknownOutgoing(_))) => {
                return Err(Error::UnknownFailedMail(id));
            }
            Err(error) => return Err(error),
        };
        if entry.state != OutboxState::Failed {
            return Err(Error::UnknownFailedMail(id));
        }
        let envelope = serde_json::from_str(&entry.envelope)?;
        Ok((entry.account, raw, envelope))
    }

    /// Whether the message a sent mail answers or forwards is local mail; false if it is gone
    /// (it is not marked then).
    async fn is_local_original(&self, message: MessageId) -> Result<bool, Error> {
        match self.is_local(message).await {
            Err(Error::Store(hermod_store::Error::UnknownMessage(_))) => Ok(false),
            other => other,
        }
    }
}

/// How queued mail is protected, as its bytes show.
fn protection_of_sent(structure: &hermod_mime::SecurityStructure) -> Protection {
    let scheme = structure
        .wrapped
        .as_ref()
        .map(|wrapped| wrapped.kind.scheme())
        .or_else(|| structure.signed.as_ref().map(|signed| signed.scheme))
        .unwrap_or_default();
    Protection {
        scheme,
        sign: structure.signed.is_some(),
        encrypt: structure.is_encrypted(),
    }
}

/// `composed` as queued mail, after checking its addresses: one the SMTP server could never
/// take is refused here, before it is queued.
pub(crate) fn outgoing_mail(
    composed: hermod_mime::ComposedMessage,
    skip_sent_copy: bool,
) -> Result<OutgoingMail, Error> {
    hermod_smtp::envelope(&composed.envelope_from, &composed.recipients)
        .map_err(|error| Error::InvalidAddress(error.to_string()))?;
    let raw = String::from_utf8(composed.bytes).map_err(|_| not_seven_bit())?;
    Ok(OutgoingMail {
        envelope_from: composed.envelope_from,
        recipients: composed.recipients,
        raw,
        skip_sent_copy,
    })
}

fn not_seven_bit() -> Error {
    Error::Smtp {
        reason: "the composed message is not 7-bit".to_owned(),
        permanent: true,
    }
}

// -- the actor's side --

/// Submits the queued outgoing mail by SMTP, independent of IMAP: each sent message is then
/// "sent" until its copy is in Sent ([`append_sent_copies`]; a POP3 account keeps it locally).
/// Stops at the first transient failure of the connection; mail the server only puts off stays
/// queued without holding up the mail behind it (see [`send_queued_mail`]). A message the SMTP
/// server refuses for good is parked as failed mail and reported, never dropped.
pub(crate) async fn send_outbox<C: Connector>(context: &ActorContext<C>) -> Result<(), Error> {
    let result = send_queued_mail(context).await;
    if context.account.pop3().is_some() {
        // A POP3 account keeps its Sent mail here; there is no server to append to.
        crate::pop::keep_sent_copies(context).await?;
    }
    result
}

/// Why mail found "sending" is parked: Hermod stopped between handing it to the SMTP server and
/// recording that the server took it.
pub(crate) const INTERRUPTED_SEND: &str = "Hermod stopped while sending this message, so it may \
     have been sent already; send it again only if the recipients did not get it";

/// Submits the due queued mail, oldest first; stops at the first transient failure, unless the
/// server put off only that message ([`Error::MailDeferred`]): it is queued again and tried
/// once per run, the mail behind it goes on, and the run still ends with that error, as a
/// retry is due. Mail left "sending" by a crash is parked first: only the user may send it
/// again.
async fn send_queued_mail<C: Connector>(context: &ActorContext<C>) -> Result<(), Error> {
    let account = context.account.id.clone();
    // Only this task sends for the account, one mail at a time: nothing is in flight now.
    let interrupted = context
        .store
        .run(move |store| store.park_interrupted_sends(&account, INTERRUPTED_SEND))
        .await?;
    if interrupted > 0 {
        context.emit(EngineEvent::SendFailed {
            account: context.account.id.to_string(),
            error: INTERRUPTED_SEND.to_owned(),
        });
    }
    let mut deferred: Vec<i64> = Vec::new();
    let mut outcome = Ok(());
    loop {
        let account = context.account.id.clone();
        let tried = deferred.clone();
        let Some((entry, raw)) = context
            .store
            .run(move |store| {
                let Some(entry) =
                    store.claim_due_outgoing_except(&account, now_millis(), &tried)?
                else {
                    return Ok(None);
                };
                let raw = store.outgoing_raw(entry.id);
                Ok(Some((entry, raw)))
            })
            .await?
        else {
            return outcome;
        };
        let id = entry.id;
        let result = match raw {
            Ok(raw) => submit(context, entry, raw).await,
            Err(error) => Err(Error::Store(error)),
        };
        match result {
            Err(error) if error.is_transient() && !is_damaged(&error) => {
                queue_again(context, id).await?;
                if !matches!(error, Error::MailDeferred(_)) {
                    return Err(error);
                }
                deferred.push(id);
                outcome = Err(error);
            }
            Err(error) => park(context, id, &error.to_string()).await?,
            Ok(submitted) => record_sent(context, submitted).await?,
        }
    }
}

/// Queues mail again that the server did not take, for the next try.
async fn queue_again<C: Connector>(context: &ActorContext<C>, id: i64) -> Result<(), Error> {
    context
        .store
        .run(move |store| {
            store.set_outgoing_state(id, OutboxState::Sending, OutboxState::Queued, None)
        })
        .await
        .map(drop)
}

fn is_damaged(error: &Error) -> bool {
    matches!(error, Error::Store(hermod_store::Error::MissingBlob(_)))
}

/// Mail the SMTP server took, still "sending": what [`record_sent`] does next.
struct Submitted {
    id: i64,
    skip_sent_copy: bool,
    original: Option<OriginalMark>,
    draft: Option<i64>,
}

/// Submits one message by SMTP. Only the actor's own task sends, one mail at a time.
async fn submit<C: Connector>(
    context: &ActorContext<C>,
    entry: OutgoingEntry,
    raw: Vec<u8>,
) -> Result<Submitted, Error> {
    let envelope: OutboxEnvelope = serde_json::from_str(&entry.envelope)?;
    let mail = OutgoingMail {
        envelope_from: envelope.envelope_from,
        recipients: envelope.recipients,
        raw: String::from_utf8(raw).map_err(|_| not_seven_bit())?,
        skip_sent_copy: envelope.skip_sent_copy,
    };
    context.connector.send_mail(&context.account, &mail).await?;
    Ok(Submitted {
        id: entry.id,
        skip_sent_copy: mail.skip_sent_copy,
        original: envelope.original,
        draft: envelope.draft,
    })
}

/// Makes mail the server took "sent" (or, for a copy not kept in Sent, removes it), marks its
/// original and removes its draft, in one durable transaction. If that fails, the mail went
/// out all the same: it is parked like mail a crash left "sending" (or, should parking fail
/// too, stays "sending" for the next run to park), never queued again.
async fn record_sent<C: Connector>(
    context: &ActorContext<C>,
    submitted: Submitted,
) -> Result<(), Error> {
    let Submitted {
        id,
        skip_sent_copy,
        original,
        draft,
    } = submitted;
    let recorded = context
        .store
        .try_run(move |store| {
            store.durably(|store| {
                if skip_sent_copy {
                    store.remove_outgoing(id, OutboxState::Sending)?;
                } else {
                    store.set_outgoing_state(id, OutboxState::Sending, OutboxState::Sent, None)?;
                }
                if let Some(draft) = draft {
                    // Gone already if another copy of the message was sent first.
                    let batch = store.new_batch()?;
                    crate::drafts::forget(store, draft, batch)?;
                }
                original.map_or(Ok(()), |original| original.apply(store))
            })
        })
        .await;
    if let Err(error) = recorded {
        park(context, id, INTERRUPTED_SEND).await?;
        return Err(error);
    }
    context.emit(EngineEvent::MessageSent {
        account: context.account.id.to_string(),
    });
    Ok(())
}

/// Parks refused mail as failed (durably) and reports it.
async fn park<C: Connector>(context: &ActorContext<C>, id: i64, reason: &str) -> Result<(), Error> {
    let reason = reason.to_owned();
    let stored = reason.clone();
    context
        .store
        .run(move |store| {
            store.durably(|store| {
                store.set_outgoing_state(
                    id,
                    OutboxState::Sending,
                    OutboxState::Failed,
                    Some(&stored),
                )
            })
        })
        .await?;
    context.emit(EngineEvent::SendFailed {
        account: context.account.id.to_string(),
        error: reason,
    });
    Ok(())
}

/// Appends the sent bytes unchanged to the Sent mailbox, marked `\Seen` (the next sync of Sent
/// downloads them), then forgets the mail. A copy the server refuses (or no Sent mailbox) is
/// reported and forgotten: the mail itself went out. True if a copy was filed.
pub(crate) async fn append_sent_copies<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
) -> Result<bool, Error> {
    let account = context.account.id.clone();
    let sent = context
        .store
        .run(move |store| store.outgoing_in_state(Some(&account), OutboxState::Sent))
        .await?;
    let mut filed = false;
    for entry in sent {
        let id = entry.id;
        match append_sent_copy(session, context, id).await {
            Err(error) if error.is_transient() => return Err(error),
            Err(error) => report(context, &error),
            Ok(()) => filed = true,
        }
        context
            .store
            .run(move |store| store.remove_outgoing(id, OutboxState::Sent).map(drop))
            .await?;
    }
    Ok(filed)
}

async fn append_sent_copy<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    id: i64,
) -> Result<(), Error> {
    let account = context.account.id.clone();
    let (sent, raw) = context
        .store
        .try_run(move |store| {
            let mut sent = sent_mailbox(store, &account)?;
            sent.name = crate::folders::server_name(store, &account, &sent.name)?;
            Ok((sent, store.outgoing_raw(id)?))
        })
        .await?;
    // Filed already if an earlier APPEND was stored but its answer lost (the connection broke):
    // a second copy would show the mail twice. Its Message-ID is unique to it.
    if let Some(message_id) = hermod_mime::envelope_of(&raw).message_id
        && filed(session, &sent.name, &message_id).await?
    {
        return Ok(());
    }
    let seen = ["\\Seen".to_owned()];
    session.append(&sent.name, &seen, &raw).await?;
    Ok(())
}

/// Whether `mailbox` holds a message with `message_id` (without angle brackets).
pub(crate) async fn filed(
    session: &mut impl ImapSession,
    mailbox: &str,
    message_id: &str,
) -> Result<bool, Error> {
    session.select(mailbox).await?;
    crate::replay::holds_message_id(session, message_id).await
}

/// The account's Sent mailbox (special use, else by name).
pub(crate) fn sent_mailbox(
    store: &Store,
    account: &AccountId,
) -> Result<hermod_store::StoredMailbox, Error> {
    MailboxRole::Sent
        .find(store, account)?
        .ok_or_else(|| Error::NoSentMailbox(account.to_string()))
}

/// When the account's next held outgoing mail or queued change becomes due, if any is held.
pub(crate) fn next_wakeup(store: &Store, account: &AccountId) -> Result<Option<i64>, Error> {
    let now = now_millis();
    let outbox = store.outbox_wakeup(account, now)?;
    let queue = store
        .next_operation(account)?
        .map(|head| head.not_before)
        .filter(|due| *due > now);
    Ok(match (outbox, queue) {
        (Some(outbox), Some(queue)) => Some(outbox.min(queue)),
        (outbox, queue) => outbox.or(queue),
    })
}
