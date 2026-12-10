//! Replays the op queue on the server, oldest change first, before every sync.
//!
//! The server wins: a message expunged there drops its change, and with CONDSTORE a flag
//! change on a message that changed there meanwhile (`UNCHANGEDSINCE` fails) is dropped and the
//! local flags are refreshed. A change the server refuses is dropped and reported (a refused
//! flag change refreshes the local flags too); network
//! trouble stops the replay and keeps the rest queued.

use crate::actor::ActorContext;
use crate::connector::Connector;
use crate::error::Error;
use crate::operations::{
    MailboxRole, MessageTarget, Operation, OriginalMark, OutgoingMail, mailbox_named,
    reported_flags, split_changes,
};
use hermod_core::{AccountId, MessageId, ModSeq, Uid};
use hermod_imap::{ChangeDetection, FlagAction, ImapSession, MailboxStatus, UidSet};
use hermod_protocol::EngineEvent;
use std::collections::BTreeMap;

/// Submits the queued outgoing mail by SMTP, independent of IMAP: each sent message becomes
/// its APPEND to Sent, which waits for [`replay_queue`]. Stops at the first transient failure;
/// a message the SMTP server refuses for good is parked as failed mail and reported, never
/// dropped.
pub(crate) async fn send_outbox<C: Connector>(context: &ActorContext<C>) -> Result<(), Error> {
    let result = send_queued_mail(context).await;
    if context.account.pop3().is_some() {
        // A POP3 account keeps its Sent mail here; there is no server to append to.
        crate::pop::keep_sent_copies(context).await?;
    }
    result
}

/// Submits the queued outgoing mail; stops at the first transient failure.
async fn send_queued_mail<C: Connector>(context: &ActorContext<C>) -> Result<(), Error> {
    let account = context.account.id.clone();
    let outbox: Vec<(i64, OutgoingMail, Option<OriginalMark>)> = context
        .store
        .run(move |store| store.queued_operations(&account))
        .await?
        .iter()
        .filter_map(|queued| match Operation::parse(queued) {
            Ok(Operation::Send { mail, original }) => Some((queued.id, mail, original)),
            _ => None,
        })
        .collect();
    for (id, mail, original) in outbox {
        match send(context, id, &mail, original.clone()).await {
            Err(error) if error.is_transient() => return Err(error),
            Err(error) => {
                let failed = Operation::FailedSend {
                    mail,
                    original,
                    error: error.to_string(),
                };
                context
                    .store
                    .try_run(move |store| failed.replace(store, id))
                    .await?;
                context.emit(EngineEvent::SendFailed {
                    account: context.account.id.to_string(),
                    error: error.to_string(),
                });
            }
            Ok(()) => {}
        }
    }
    Ok(())
}

/// Replays every queued change of the account but the outgoing mail ([`send_outbox`]); stops
/// at the first transient failure.
pub(crate) async fn replay_queue<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
) -> Result<(), Error> {
    let account = context.account.id.clone();
    loop {
        let queue_account = account.clone();
        let next = context
            .store
            .run(move |store| store.queued_operations(&queue_account))
            .await?
            .into_iter()
            .map(|queued| (Operation::parse(&queued), queued))
            .find(|(operation, _)| !operation.as_ref().is_ok_and(Operation::is_unsent_mail));
        let Some((operation, queued)) = next else {
            return Ok(());
        };
        let merges_changes = matches!(operation, Ok(Operation::Flags { .. }));
        let result = match operation {
            Ok(operation) => replay(session, context, queued.id, &operation).await,
            Err(error) => Err(error),
        };
        match result {
            Err(error) if error.is_transient() => return Err(error),
            Err(error) => {
                context.emit(EngineEvent::OperationFailed {
                    account: account.to_string(),
                    error: error.to_string(),
                });
                give_up(context, &queued).await?;
            }
            Ok(()) if merges_changes => finish(context, queued.id, queued.payload).await?,
            Ok(()) => {
                let id = queued.id;
                context
                    .store
                    .run(move |store| store.remove_operation(id))
                    .await?;
            }
        }
    }
}

async fn replay<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    id: i64,
    operation: &Operation,
) -> Result<(), Error> {
    match operation {
        Operation::Flags {
            target,
            changes,
            unchanged_since,
        } => {
            let current = current_target(context, target).await;
            // Moved since the change was queued: the queued modseq belongs to the old mailbox
            // and says nothing about the message's modseq in the new one, so the STORE is
            // unconditional (the user's change was made on the message as it was then).
            let moved = current.mailbox != target.mailbox || current.uid != target.uid;
            let condition = if moved {
                StoreCondition::None
            } else {
                StoreCondition::UnchangedSince(*unchanged_since)
            };
            replay_flags(session, context, &current, changes, condition).await
        }
        Operation::Move {
            target,
            destination,
        } => {
            let target = current_target(context, target).await;
            let step = MoveStep {
                id,
                target: &target,
                destination,
            };
            replay_move(session, context, &step).await
        }
        // Where it was copied from, not where the store may already list it.
        Operation::CopiedMove {
            target,
            destination,
            new_uid,
        } => {
            let step = MoveStep {
                id,
                target,
                destination,
            };
            finish_copied_move(session, context, &step, *new_uid).await
        }
        Operation::Delete { target } => {
            let target = current_target(context, target).await;
            replay_delete(session, context, &target).await
        }
        // Left to the outbox, which needs no IMAP connection.
        Operation::Send { .. } | Operation::FailedSend { .. } => Ok(()),
        Operation::AppendToSent { mail } => append_to_sent(session, context, mail).await,
    }
}

/// Where the message is now: an earlier replayed move may have relocated it since the change
/// was queued (e.g. flagged or deleted while its move was pending). The queued target if the
/// row is gone.
async fn current_target<C: Connector>(
    context: &ActorContext<C>,
    queued: &MessageTarget,
) -> MessageTarget {
    let message = queued.message;
    match context
        .store
        .run(move |store| store.message_state(message))
        .await
    {
        Ok(state) => MessageTarget {
            message,
            mailbox: state.location.mailbox_name,
            uid: state.location.uid,
            uid_validity: state.uid_validity,
        },
        Err(_) => queued.clone(),
    }
}

/// Removes a replayed flag change, unless a local change merged into it meanwhile: then it is
/// replayed again (its payload no longer matches), now from the modseq just recorded.
async fn finish<C: Connector>(
    context: &ActorContext<C>,
    id: i64,
    replayed_payload: String,
) -> Result<(), Error> {
    let account = context.account.id.clone();
    context
        .store
        .run(move |store| {
            let unchanged = store
                .queued_operations(&account)?
                .iter()
                .any(|queued| queued.id == id && queued.payload == replayed_payload);
            if unchanged {
                store.remove_operation(id)?;
            }
            Ok(())
        })
        .await
}

/// Drops a change the server refused; a moved or deleted message shows where it is again.
async fn give_up<C: Connector>(
    context: &ActorContext<C>,
    queued: &hermod_store::QueuedOperation,
) -> Result<(), Error> {
    let id = queued.id;
    let operation = Operation::parse(queued).ok();
    context
        .store
        .run(move |store| {
            // The row may be gone already; then there is nothing to show.
            match operation {
                Some(Operation::Move { target, .. } | Operation::CopiedMove { target, .. }) => {
                    let _ = store.set_pending_mailbox(target.message, None);
                }
                Some(Operation::Delete { target }) => {
                    let _ = store.set_hidden(target.message, false);
                }
                _ => {}
            }
            store.remove_operation(id)
        })
        .await
}

/// Selects the target's mailbox; None if the message is gone there (expunged, or the UIDs
/// renumbered), after removing it locally: the server wins over the local change.
async fn select_existing<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    target: &MessageTarget,
) -> Result<Option<MailboxStatus>, Error> {
    let status = session.select(&target.mailbox).await?;
    let renumbered = target
        .uid_validity
        .is_some_and(|known| status.uid_validity != Some(known));
    let exists = !renumbered && current_flags(session, target.uid).await?.is_some();
    if !exists {
        let message = target.message;
        context
            .store
            .run(move |store| store.remove_message(message))
            .await?;
    }
    Ok(exists.then_some(status))
}

fn one(uid: Uid) -> Result<UidSet, Error> {
    Ok(UidSet::from_uids(&[uid]).ok_or(hermod_imap::ImapError::ConnectionClosed)?)
}

fn first_target(mapping: &[(Uid, Uid)]) -> Option<Uid> {
    mapping.first().map(|(_, target)| *target)
}

async fn current_flags(
    session: &mut impl ImapSession,
    uid: Uid,
) -> Result<Option<hermod_imap::MessageFlags>, Error> {
    let uids = UidSet::from_uids(&[uid]).ok_or(hermod_imap::ImapError::ConnectionClosed)?;
    let fetched = session.fetch_flags(&uids, None).await?;
    Ok(fetched
        .messages
        .into_iter()
        .find(|message| message.uid == uid))
}

async fn replay_flags<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    target: &MessageTarget,
    changes: &BTreeMap<String, bool>,
    condition: StoreCondition,
) -> Result<(), Error> {
    let Some(status) = select_existing(session, context, target).await? else {
        return Ok(());
    };
    // A flag the server would not keep (not in PERMANENTFLAGS, e.g. `$Forwarded` without
    // `\\*`) is not sent; the local flags are refreshed from the server instead.
    let (kept, not_kept): (BTreeMap<String, bool>, BTreeMap<String, bool>) = changes
        .clone()
        .into_iter()
        .partition(|(flag, _)| status.keeps_flag(flag));
    let detection = session.change_detection();
    let mut condition = match condition {
        StoreCondition::UnchangedSince(queued) => {
            conditional_modseq(detection, context, target, queued).await?
        }
        StoreCondition::None => None,
    };
    let (set, cleared) = split_changes(&kept);
    for (action, flags) in [(FlagAction::Add, set), (FlagAction::Remove, cleared)] {
        if flags.is_empty() {
            continue;
        }
        let outcome = match session
            .store_flags(&one(target.uid)?, action, &flags, condition)
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let error = Error::from(error);
                if !error.is_transient() {
                    // Refused (e.g. a read-only mailbox): the server's flags win at once, as
                    // a later flag sync with CONDSTORE would not see the unchanged message.
                    refresh_flags(session, context, target).await?;
                }
                return Err(error);
            }
        };
        if !outcome.modified.is_empty() {
            return refresh_flags(session, context, target).await;
        }
        if let Some((flags, modseq)) = reported_flags(&outcome.updated, target.uid) {
            condition = condition.and(modseq).or(condition);
            record_flags(context, target, flags, modseq).await?;
        }
    }
    if !not_kept.is_empty() {
        refresh_flags(session, context, target).await?;
    }
    Ok(())
}

/// Whether a flag change is stored with CONDSTORE's `UNCHANGEDSINCE`.
enum StoreCondition {
    /// From the modseq queued with the change (or a newer one recorded since).
    UnchangedSince(Option<ModSeq>),
    /// Unconditionally: the message moved since, so no modseq of it is known.
    None,
}

/// The `UNCHANGEDSINCE` modseq: the queued one, or a newer one recorded by an earlier replay of
/// this message (a change merged in while that ran). None without CONDSTORE.
async fn conditional_modseq<C: Connector>(
    detection: ChangeDetection,
    context: &ActorContext<C>,
    target: &MessageTarget,
    unchanged_since: Option<ModSeq>,
) -> Result<Option<ModSeq>, Error> {
    if detection == ChangeDetection::UidAndFlagDiff {
        return Ok(None);
    }
    let message = target.message;
    let known = context
        .store
        .run(move |store| store.message_state(message))
        .await
        .ok()
        .and_then(|state| state.known_modseq);
    Ok(unchanged_since.max(known))
}

/// The server changed the message meanwhile or refused the change: its flags win.
async fn refresh_flags<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    target: &MessageTarget,
) -> Result<(), Error> {
    if let Some(current) = current_flags(session, target.uid).await? {
        record_flags(context, target, current.flags, current.modseq).await?;
    }
    Ok(())
}

async fn record_flags<C: Connector>(
    context: &ActorContext<C>,
    target: &MessageTarget,
    flags: hermod_core::Flags,
    modseq: Option<ModSeq>,
) -> Result<(), Error> {
    let message = target.message;
    context
        .store
        .run(move |store| {
            let Ok(state) = store.message_state(message) else {
                return Ok(());
            };
            let location = state.location;
            store.record_stored_flags(location.mailbox, location.uid, &flags, modseq)
        })
        .await
}

/// UID MOVE if the server has it, else COPY, `\Deleted` and (with UIDPLUS) UID EXPUNGE.
/// Without UIDPLUS nothing is expunged, since a plain EXPUNGE would also remove other
/// clients' deleted mail; the message then stays `\Deleted` in the source and hidden here.
async fn replay_move<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    step: &MoveStep<'_>,
) -> Result<(), Error> {
    let MoveStep {
        id,
        target,
        destination,
    } = *step;
    if select_existing(session, context, target).await?.is_none() {
        return Ok(());
    }
    if session.capabilities().supports_move() {
        let new_uid = first_target(
            &session
                .move_messages(&one(target.uid)?, destination)
                .await?,
        );
        return record_move(context, step, new_uid, true).await;
    }
    let new_uid = first_target(
        &session
            .copy_messages(&one(target.uid)?, destination)
            .await?,
    );
    // Recorded before the original is deleted, so a retry (e.g. after the connection broke)
    // does not copy it a second time.
    let copied = Operation::CopiedMove {
        target: target.clone(),
        destination: destination.to_owned(),
        new_uid,
    };
    context
        .store
        .try_run(move |store| copied.replace(store, id))
        .await?;
    finish_copied_move(session, context, step, new_uid).await
}

/// A queued move (operation `id`) being replayed.
struct MoveStep<'a> {
    id: i64,
    target: &'a MessageTarget,
    destination: &'a str,
}

/// The second half of a move by COPY: deletes the original in the source (if still there).
/// If the source's UIDs were renumbered meanwhile, its UID may now be another message: the
/// original is left alone (the source's sync lists it again).
async fn finish_copied_move<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    step: &MoveStep<'_>,
    new_uid: Option<Uid>,
) -> Result<(), Error> {
    let target = step.target;
    let status = session.select(&target.mailbox).await?;
    let renumbered = target
        .uid_validity
        .is_some_and(|known| status.uid_validity != Some(known));
    let expunged = if !renumbered && current_flags(session, target.uid).await?.is_some() {
        mark_deleted(session, target.uid).await?
    } else {
        true
    };
    record_move(context, step, new_uid, expunged).await
}

/// Updates the store after the server moved the message (`expunged`: gone from the source).
/// Without the new UID, the changes of the message queued after the move cannot reach it:
/// they are reported failed rather than sent to where it was.
async fn record_move<C: Connector>(
    context: &ActorContext<C>,
    step: &MoveStep<'_>,
    new_uid: Option<Uid>,
    expunged: bool,
) -> Result<(), Error> {
    let MoveStep {
        id,
        target,
        destination,
    } = *step;
    let account = context.account.id.clone();
    let message = target.message;
    let moved_to = destination.to_owned();
    let unreachable_changes = context
        .store
        .try_run(move |store| {
            let destination_id = mailbox_named(store, &account, &moved_to)?;
            match (new_uid, destination_id) {
                (Some(uid), Some(mailbox)) => {
                    store.relocate_message(message, mailbox, uid)?;
                    return Ok(0);
                }
                // The target's sync downloads it.
                _ if expunged => store.remove_message(message)?,
                // Still in the source as `\\Deleted`: hidden there; the target's sync
                // downloads the copy.
                _ => {
                    store.set_pending_mailbox(message, None)?;
                    store.set_hidden(message, true)?;
                }
            }
            drop_later_changes(store, &account, id, message)
        })
        .await?;
    for _ in 0..unreachable_changes {
        context.emit(EngineEvent::OperationFailed {
            account: context.account.id.to_string(),
            error: Error::MovedOutOfReach(destination.to_owned()).to_string(),
        });
    }
    Ok(())
}

/// Removes the changes of `message` queued after operation `id`; how many there were.
fn drop_later_changes(
    store: &hermod_store::Store,
    account: &AccountId,
    id: i64,
    message: MessageId,
) -> Result<usize, Error> {
    let mut dropped = 0;
    for queued in store.queued_operations(account)? {
        let later_change = queued.id > id
            && Operation::parse(&queued)
                .ok()
                .and_then(|operation| operation.message())
                == Some(message);
        if later_change {
            store.remove_operation(queued.id)?;
            dropped += 1;
        }
    }
    Ok(dropped)
}

/// Deleting without Trash: `\Deleted`, then UID EXPUNGE with UIDPLUS (see [`replay_move`]).
async fn replay_delete<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    target: &MessageTarget,
) -> Result<(), Error> {
    if select_existing(session, context, target).await?.is_none() {
        return Ok(());
    }
    if mark_deleted(session, target.uid).await? {
        let message = target.message;
        context
            .store
            .run(move |store| store.remove_message(message))
            .await?;
    }
    Ok(())
}

/// Sets `\Deleted` and expunges the message if the server has UIDPLUS; true if expunged.
async fn mark_deleted(session: &mut impl ImapSession, uid: Uid) -> Result<bool, Error> {
    let deleted = ["\\Deleted".to_owned()];
    let uids = one(uid)?;
    session
        .store_flags(&uids, FlagAction::Add, &deleted, None)
        .await?;
    if !session.capabilities().supports_uidplus() {
        return Ok(false);
    }
    session.expunge_messages(&uids).await?;
    Ok(true)
}

/// Submits the mail, then turns the queued change into the APPEND to Sent, so a failing
/// APPEND never sends the mail twice. Only the actor's own task sends, one mail at a time.
async fn send<C: Connector>(
    context: &ActorContext<C>,
    id: i64,
    mail: &OutgoingMail,
    original: Option<OriginalMark>,
) -> Result<(), Error> {
    context.connector.send_mail(&context.account, mail).await?;
    // A POP3 account does the APPEND to its local Sent ([`send_outbox`]).
    let next = (!mail.skip_sent_copy).then(|| Operation::AppendToSent { mail: mail.clone() });
    context
        .store
        .try_run(move |store| {
            match next {
                Some(next) => next.replace(store, id)?,
                None => store.remove_operation(id)?,
            }
            original.map_or(Ok(()), |original| original.apply(store))
        })
        .await?;
    context.emit(EngineEvent::MessageSent {
        account: context.account.id.to_string(),
    });
    Ok(())
}

/// Appends the sent bytes unchanged to the Sent mailbox, marked `\Seen`; the next sync of
/// Sent downloads it.
async fn append_to_sent<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    mail: &OutgoingMail,
) -> Result<(), Error> {
    let account = context.account.id.clone();
    let sent = context
        .store
        .try_run(move |store| MailboxRole::Sent.find(store, &account))
        .await?
        .ok_or_else(|| Error::NoSentMailbox(context.account.id.to_string()))?;
    let seen = ["\\Seen".to_owned()];
    session
        .append(&sent.name, &seen, mail.raw.as_bytes())
        .await?;
    Ok(())
}
