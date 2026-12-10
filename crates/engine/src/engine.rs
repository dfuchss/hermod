//! The engine façade the app and the CLI use.

use crate::actor::{self, ActorContext, ActorHandle, Command};
use crate::config::{AccountConfig, DavAccountConfig};
use crate::connector::Connector;
use crate::crypto::Protection;
use crate::dav_actor::DavHandle;
use crate::dto;
use crate::error::Error;
use crate::operations::{self, FAILED_SEND, Operation, OriginalMark, OutgoingMail};
use crate::store_handle::StoreHandle;
use hermod_core::{AccountId, MessageId};
use hermod_gpg::{GpgBackend, GpgsmBackend, PassphrasePrompt};
use hermod_mime::{Draft, Mailbox, ReplyKind};
use hermod_protocol::{
    AccountSummary, DisplayMessage, EncryptionSummary, EngineEvent, FailedMail, MailboxSummary,
    MessageSummary,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};

/// How a draft is sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SendOptions {
    /// The message it answers or forwards: marked `\\Answered` or `$Forwarded` once sent.
    pub original: Option<(MessageId, ReplyKind)>,
    pub protection: Protection,
}

/// Refused mail as a draft to edit and send it again.
pub struct FailedDraft {
    pub account: AccountId,
    pub draft: Draft,
    /// How it was sent (encrypted mail cannot be edited, so never encrypted).
    pub options: SendOptions,
}

/// Timing of the background sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineSettings {
    /// How often a watched account polls every mailbox.
    pub poll_interval: Duration,
    /// How long one IDLE lasts before it is renewed (RFC 2177: below 29 minutes).
    pub idle_timeout: Duration,
    /// Pause before the IDLE connection is opened again after a failure.
    pub reconnect_delay: Duration,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_mins(5),
            idle_timeout: Duration::from_mins(25),
            reconnect_delay: Duration::from_secs(60),
        }
    }
}

/// How many events a slow subscriber may fall behind before it misses some.
const EVENT_CAPACITY: usize = 256;

/// The headless mail engine: offline store plus one sync actor per account.
pub struct Engine<C: Connector> {
    /// Grows with [`Engine::add_account`]; the lock is never held across an `.await`.
    accounts: RwLock<Vec<AccountConfig>>,
    /// Grows with [`Engine::add_dav_account`]; same locking rule.
    pub(crate) dav_accounts: RwLock<Vec<DavAccountConfig>>,
    pub(crate) connector: Arc<C>,
    pub(crate) store: StoreHandle,
    pub(crate) events: broadcast::Sender<EngineEvent>,
    pub(crate) settings: EngineSettings,
    actors: Mutex<HashMap<AccountId, ActorHandle>>,
    pub(crate) dav_actors: Mutex<HashMap<AccountId, DavHandle>>,
    /// gpg for `OpenPGP` signing, encryption and their checks; `None` if it is not installed.
    pub(crate) openpgp: Option<GpgBackend>,
    /// gpgsm for S/MIME; `None` if it is not installed.
    pub(crate) smime: Option<GpgsmBackend>,
    /// Keys found on the network for the user to confirm.
    pub(crate) located_keys: std::sync::Mutex<crate::located::LocatedKeys>,
}

impl<C: Connector> Engine<C> {
    /// Opens (or creates) the store in `data_dir` for the configured accounts.
    pub fn open(
        data_dir: &Path,
        accounts: Vec<AccountConfig>,
        connector: C,
        settings: EngineSettings,
    ) -> Result<Self, Error> {
        let store = StoreHandle::open(data_dir, &accounts)?;
        Ok(Self {
            accounts: RwLock::new(accounts),
            dav_accounts: RwLock::new(Vec::new()),
            connector: Arc::new(connector),
            store,
            events: broadcast::channel(EVENT_CAPACITY).0,
            settings,
            actors: Mutex::new(HashMap::new()),
            dav_actors: Mutex::new(HashMap::new()),
            openpgp: None,
            smime: None,
            located_keys: std::sync::Mutex::default(),
        })
    }

    /// Uses `backend` (gpg) for `OpenPGP`; without it, mail is neither signed nor encrypted,
    /// and signatures and encrypted mail are not checked.
    #[must_use]
    pub fn with_crypto(mut self, backend: GpgBackend) -> Self {
        self.openpgp = Some(backend);
        self
    }

    /// Uses `backend` (gpgsm) for S/MIME; without it, S/MIME mail is neither sent nor checked.
    #[must_use]
    pub fn with_smime(mut self, backend: GpgsmBackend) -> Self {
        self.smime = Some(backend);
        self
    }

    /// Receives every event from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    pub fn accounts(&self) -> Vec<AccountSummary> {
        self.accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(dto::account_summary)
            .collect()
    }

    /// Adds an account while running; saving it to the accounts file is the caller's job.
    pub async fn add_account(&self, account: AccountConfig) -> Result<(), Error> {
        if self.account(&account.id).is_ok() || self.dav_account(&account.id).is_ok() {
            return Err(Error::DuplicateAccount(account.id.to_string()));
        }
        self.store.add_account(&account).await?;
        let mut accounts = self
            .accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if accounts.iter().any(|known| known.id == account.id) {
            return Err(Error::DuplicateAccount(account.id.to_string()));
        }
        accounts.push(account);
        Ok(())
    }

    /// Syncs every mailbox of the account once; progress also goes out as events.
    pub async fn sync(&self, account: &AccountId) -> Result<(), Error> {
        let (reply, response) = oneshot::channel();
        self.send_command(account, Command::Sync { reply }).await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Keeps the account in sync in the background (IDLE on INBOX, polling for the rest)
    /// until [`Engine::shutdown`] or the engine is dropped.
    pub async fn watch(&self, account: &AccountId) -> Result<(), Error> {
        self.send_command(account, Command::Watch).await
    }

    /// Stops every actor and waits until their connections are logged out.
    pub async fn shutdown(&self) {
        let actors: Vec<ActorHandle> = self.actors.lock().await.drain().map(|(_, a)| a).collect();
        for actor in actors {
            drop(actor.commands);
            // A panicked actor has nothing left to clean up.
            let _ = actor.task.await;
        }
        let dav: Vec<DavHandle> = self
            .dav_actors
            .lock()
            .await
            .drain()
            .map(|(_, actor)| actor)
            .collect();
        for actor in dav {
            drop(actor.commands);
            let _ = actor.task.await;
        }
    }

    /// The stored mailboxes of the account.
    pub async fn mailboxes(&self, account: &AccountId) -> Result<Vec<MailboxSummary>, Error> {
        let account = self.account(account)?.id;
        let stored_account = account.clone();
        let mailboxes = self
            .store
            .run(move |store| store.mailboxes(&stored_account))
            .await?;
        Ok(mailboxes
            .into_iter()
            .map(|mailbox| dto::mailbox_summary(&account, mailbox))
            .collect())
    }

    /// A page of a mailbox (by its server name), newest first.
    pub async fn messages(
        &self,
        account: &AccountId,
        mailbox: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<MessageSummary>, Error> {
        let mailbox_id = self
            .mailboxes(account)
            .await?
            .into_iter()
            .find(|candidate| candidate.name == mailbox)
            .ok_or_else(|| Error::UnknownMailbox {
                account: account.to_string(),
                mailbox: mailbox.to_owned(),
            })?
            .id;
        let messages = self
            .store
            .run(move |store| {
                store.list_messages(hermod_core::MailboxId(mailbox_id), offset, limit)
            })
            .await?;
        Ok(messages.into_iter().map(dto::message_summary).collect())
    }

    /// Full-text search over all accounts, best matches first.
    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<MessageSummary>, Error> {
        let query = query.to_owned();
        let messages = self
            .store
            .run(move |store| {
                store
                    .search(&query, limit)?
                    .into_iter()
                    .map(|id| store.message_summary(id))
                    .collect::<Result<Vec<_>, _>>()
            })
            .await?;
        Ok(messages.into_iter().map(dto::message_summary).collect())
    }

    /// A message prepared for reading; downloads it again if its stored copy is damaged.
    /// Signatures are checked; encrypted mail is only decrypted if gpg-agent has the
    /// passphrase already (no prompt), see [`Self::open_message`].
    pub async fn message(&self, message: MessageId) -> Result<DisplayMessage, Error> {
        self.open_message(message, PassphrasePrompt::Never).await
    }

    /// A message prepared for reading, with its signature checked and, if the whole message is
    /// encrypted (`multipart/encrypted` at the top), decrypted; `prompt` allows gpg to ask for
    /// the passphrase. The plaintext only lives in the returned value: it is never stored.
    pub async fn open_message(
        &self,
        message: MessageId,
        prompt: PassphrasePrompt,
    ) -> Result<DisplayMessage, Error> {
        let raw = self.raw_message(message).await?;
        let state = self
            .store
            .run(move |store| {
                let mut state = store.message_state(message)?;
                // Shown where a pending move lists it.
                if let Some(pending) = state.pending_mailbox {
                    let listed = store
                        .mailboxes(&state.location.account)?
                        .into_iter()
                        .find(|mailbox| mailbox.id == pending);
                    if let Some(listed) = listed {
                        state.location.mailbox = listed.id;
                        state.location.mailbox_name = listed.name;
                    }
                }
                Ok(state)
            })
            .await?;
        let config = self.account(&state.location.account).ok();
        let (security, decrypted) = self.message_security(&raw, prompt, config.as_ref()).await?;
        let mut shown = tokio::task::spawn_blocking(move || hermod_mime::display(&raw))
            .await
            .map_err(|error| Error::StoreTask(error.to_string()))?;
        match decrypted {
            // Only the decrypted entity is shown: nothing around it (EFAIL).
            Some(inner) => {
                shown.body_text = inner.body_text;
                shown.sanitized_html = inner.sanitized_html;
                shown.attachments = inner.attachments;
            }
            None if matches!(security.encryption, EncryptionSummary::Locked { .. }) => {
                shown.body_text.clear();
                shown.sanitized_html = None;
                shown.attachments.clear();
            }
            None => {}
        }
        Ok(dto::display_message(message, state, shown, security))
    }

    /// A draft answering or forwarding the message, from the account it is in.
    pub async fn reply_draft(&self, message: MessageId, kind: ReplyKind) -> Result<Draft, Error> {
        let raw = self.raw_message(message).await?;
        let location = self
            .store
            .run(move |store| store.message_location(message))
            .await?;
        let account = self.account(&location.account)?;
        let own_addresses: Vec<String> = account
            .sender
            .iter()
            .map(|sender| sender.email.clone())
            .chain(std::iter::once(account.username().to_owned()))
            .collect();
        Ok(hermod_mime::reply_draft(&raw, kind, &own_addresses))
    }

    /// The account's own email addresses, lowercase: its sender and a login that is one.
    pub(crate) fn own_addresses(account: &AccountConfig) -> Vec<String> {
        let mut addresses: Vec<String> = account
            .sender
            .iter()
            .map(|sender| sender.email.trim().to_ascii_lowercase())
            .chain(std::iter::once(
                account.username().trim().to_ascii_lowercase(),
            ))
            .filter(|address| address.contains('@'))
            .collect();
        addresses.dedup();
        addresses
    }

    /// Sets (`set`) or clears a flag such as `\Seen` at once in the store; the server follows
    /// when the account is online (an IMAP account; POP3 mail is local).
    pub async fn set_flag(&self, message: MessageId, flag: &str, set: bool) -> Result<(), Error> {
        if !hermod_imap::is_valid_flag(flag) {
            return Err(Error::InvalidFlag(flag.to_owned()));
        }
        let flag = flag.to_owned();
        if self.is_local(message).await? {
            return self
                .store
                .try_run(move |store| crate::pop::set_flag(store, message, &flag, set))
                .await;
        }
        let account = self
            .store
            .try_run(move |store| operations::change_flag(store, message, &flag, set))
            .await?;
        self.replay_soon(&account).await
    }

    /// Moves the message to another mailbox (server name) of its account: it is listed in the
    /// target at once, and stays there once the server did the move.
    pub async fn move_message(&self, message: MessageId, destination: &str) -> Result<(), Error> {
        let destination = destination.to_owned();
        if self.is_local(message).await? {
            return self
                .store
                .try_run(move |store| crate::pop::move_message(store, message, &destination))
                .await;
        }
        let account = self
            .store
            .try_run(move |store| operations::move_message(store, message, &destination))
            .await?;
        self.replay_soon(&account).await
    }

    /// Moves the message to Trash; deletes it for good if there is no Trash or it is in there.
    pub async fn delete_message(&self, message: MessageId) -> Result<(), Error> {
        if self.is_local(message).await? {
            return self
                .store
                .try_run(move |store| crate::pop::delete_message(store, message))
                .await;
        }
        let account = self
            .store
            .try_run(move |store| operations::delete_message(store, message))
            .await?;
        self.replay_soon(&account).await
    }

    /// Composes the draft and queues it (the outbox): it goes out by SMTP when the account is
    /// online, then the same bytes are appended to Sent. The account's sender is the `From`.
    /// `original` is the message the draft answers or forwards: once sent, it gets
    /// `\\Answered` (reply) or `$Forwarded` (forward, if the server keeps that keyword).
    /// With `protection`, the mail is signed and/or encrypted (PGP/MIME) now, gpg may ask for
    /// the passphrase; the queued (and later Sent) bytes are the protected ones.
    pub async fn send(
        &self,
        account: &AccountId,
        draft: Draft,
        options: SendOptions,
    ) -> Result<(), Error> {
        self.queue_mail(account, draft, options, None).await
    }

    /// Like [`Self::send`] for an edit of the refused mail `failed`: queueing it discards the
    /// refused one (if not retried or discarded meanwhile), so it cannot be sent twice.
    pub async fn send_edited_failed_mail(
        &self,
        failed: i64,
        account: &AccountId,
        draft: Draft,
        options: SendOptions,
    ) -> Result<(), Error> {
        self.queue_mail(account, draft, options, Some(failed)).await
    }

    async fn queue_mail(
        &self,
        account: &AccountId,
        mut draft: Draft,
        options: SendOptions,
        replaces_failed: Option<i64>,
    ) -> Result<(), Error> {
        let config = self.account(account)?;
        let (Some(sender), Some(_)) = (&config.sender, &config.smtp) else {
            return Err(Error::NotSendingAccount(account.to_string()));
        };
        draft.from = Some(Mailbox {
            name: sender.name.clone(),
            email: sender.email.clone(),
        });
        // Checked before anything is signed, so gpg is not asked in vain.
        let composed = hermod_mime::compose(&draft)?;
        if !options.protection.is_protected() {
            return self
                .enqueue(account, composed, options.original, replaces_failed)
                .await;
        }
        let copies = self
            .protected_copies(&config, &draft, options.protection)
            .await?;
        let mut messages = Vec::new();
        for copy in copies {
            // Every copy carries the Message-ID of the message.
            let recipients = copy
                .recipients
                .unwrap_or_else(|| composed.recipients.clone());
            let message =
                hermod_mime::compose_copy(&draft, &copy.body, &composed.message_id, recipients)?;
            messages.push((message, !copy.sent_copy));
        }
        self.enqueue_copies(account, messages, options.original, replaces_failed)
            .await
    }

    /// Queues a composed message of the account in the outbox (see [`Self::send`]).
    pub(crate) async fn enqueue(
        &self,
        account: &AccountId,
        composed: hermod_mime::ComposedMessage,
        original: Option<(MessageId, hermod_mime::ReplyKind)>,
        replaces_failed: Option<i64>,
    ) -> Result<(), Error> {
        self.enqueue_copies(account, vec![(composed, false)], original, replaces_failed)
            .await
    }

    /// Queues the copies of one message together (all or none); each with whether it skips
    /// Sent. The original is marked once the first copy is sent.
    async fn enqueue_copies(
        &self,
        account: &AccountId,
        copies: Vec<(hermod_mime::ComposedMessage, bool)>,
        original: Option<(MessageId, hermod_mime::ReplyKind)>,
        replaces_failed: Option<i64>,
    ) -> Result<(), Error> {
        let mut mails = Vec::new();
        for (composed, skip_sent_copy) in copies {
            mails.push(outgoing_mail(composed, skip_sent_copy)?);
        }
        let mut original = match original {
            Some((message, kind)) => Some(OriginalMark::new(
                message,
                kind,
                self.is_local_original(message).await?,
            )),
            None => None,
        };
        let operations: Vec<Operation> = mails
            .into_iter()
            .map(|mail| Operation::Send {
                mail,
                original: original.take(),
            })
            .collect();
        let queue_account = account.clone();
        self.store
            .try_run(move |store| {
                store.atomically(|store| {
                    for operation in &operations {
                        operation.enqueue(store, &queue_account)?;
                    }
                    if let Some(failed) = replaces_failed {
                        store.remove_operation_of_kind(failed, FAILED_SEND)?;
                    }
                    Ok::<_, Error>(())
                })
            })
            .await?;
        self.replay_soon(account).await
    }

    /// Outgoing mail of every account the SMTP server refused, oldest first.
    pub async fn failed_mail(&self) -> Result<Vec<FailedMail>, Error> {
        let accounts: Vec<AccountId> = self
            .accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|account| account.id.clone())
            .collect();
        let queued = self
            .store
            .run(move |store| {
                accounts
                    .into_iter()
                    .map(|account| Ok((store.queued_operations(&account)?, account)))
                    .collect::<Result<Vec<_>, hermod_store::Error>>()
            })
            .await?;
        Ok(queued
            .into_iter()
            .flat_map(|(operations, account)| {
                operations.into_iter().filter_map(move |queued| {
                    let Ok(Operation::FailedSend { mail, error, .. }) = Operation::parse(&queued)
                    else {
                        return None;
                    };
                    Some(FailedMail {
                        id: queued.id,
                        account: account.to_string(),
                        subject: hermod_mime::index_fields(mail.raw.as_bytes())
                            .envelope
                            .subject,
                        recipients: mail.recipients,
                        error,
                    })
                })
            })
            .collect())
    }

    /// Queues refused mail for sending again, unchanged.
    pub async fn retry_failed_mail(&self, id: i64) -> Result<(), Error> {
        let (account, mail, original) = self.failed(id).await?;
        let retry = Operation::Send { mail, original };
        // Checked again while replacing: it may have been discarded (or retried) meanwhile.
        let replaced = self
            .store
            .try_run(move |store| retry.replace_failed_send(store, id))
            .await?;
        if !replaced {
            return Err(Error::UnknownFailedMail(id));
        }
        self.replay_soon(&account).await
    }

    /// Drops refused mail for good (after the user edited and sent it again, or gave up).
    pub async fn discard_failed_mail(&self, id: i64) -> Result<(), Error> {
        let removed = self
            .store
            .run(move |store| store.remove_operation_of_kind(id, FAILED_SEND))
            .await?;
        if removed {
            Ok(())
        } else {
            Err(Error::UnknownFailedMail(id))
        }
    }

    /// The draft refused mail was built from, to edit and send it again: its account, the
    /// draft and the message it answers or forwards.
    /// Encrypted mail cannot be edited (its text is only in the ciphertext); retry or discard it.
    pub async fn failed_mail_draft(&self, id: i64) -> Result<FailedDraft, Error> {
        let (account, mail, original) = self.failed(id).await?;
        let structure = hermod_mime::security_structure(mail.raw.as_bytes());
        if structure.wrapped.is_some() {
            return Err(Error::EncryptedFailedMail);
        }
        let draft = hermod_mime::draft_of_sent(mail.raw.as_bytes(), &mail.recipients);
        let original = original.map(|original| (original.message, original.kind()));
        Ok(FailedDraft {
            account,
            draft,
            options: SendOptions {
                original,
                protection: Protection {
                    scheme: structure
                        .signed
                        .as_ref()
                        .map_or(hermod_protocol::ProtectionScheme::OpenPgp, |signed| {
                            signed.scheme
                        }),
                    sign: structure.signed.is_some(),
                    encrypt: false,
                },
            },
        })
    }

    /// The account, mail and original of the failed mail `id`.
    async fn failed(
        &self,
        id: i64,
    ) -> Result<(AccountId, OutgoingMail, Option<OriginalMark>), Error> {
        let failed = self.failed_mail().await?;
        let account = failed
            .iter()
            .find(|mail| mail.id == id)
            .map(|mail| mail.account.clone())
            .ok_or(Error::UnknownFailedMail(id))?;
        let account = AccountId::new(account).map_err(|_| Error::UnknownFailedMail(id))?;
        let queue_account = account.clone();
        let queued = self
            .store
            .run(move |store| store.queued_operations(&queue_account))
            .await?
            .into_iter()
            .find(|queued| queued.id == id)
            .ok_or(Error::UnknownFailedMail(id))?;
        match Operation::parse(&queued)? {
            Operation::FailedSend { mail, original, .. } => Ok((account, mail, original)),
            _ => Err(Error::UnknownFailedMail(id)),
        }
    }

    /// How many local changes and outgoing messages of the account wait for the server.
    pub async fn pending_operations(&self, account: &AccountId) -> Result<usize, Error> {
        let account = account.clone();
        self.store
            .run(move |store| store.count_operations(&account))
            .await
    }

    /// Asks the account's actor to replay the queue; returns at once. A full channel means the
    /// actor is busy (e.g. connecting while offline) and replays before its next sync anyway.
    async fn replay_soon(&self, account: &AccountId) -> Result<(), Error> {
        match self
            .actor_commands(account)
            .await?
            .try_send(Command::Replay)
        {
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(Error::ActorStopped(account.to_string()))
            }
            _ => Ok(()),
        }
    }

    /// Whether the message is local mail of a POP3 account, which no server hears of.
    async fn is_local(&self, message: MessageId) -> Result<bool, Error> {
        let location = self
            .store
            .run(move |store| store.message_location(message))
            .await?;
        Ok(self.account(&location.account)?.pop3().is_some())
    }

    /// Whether the message a sent mail answers or forwards is local mail; false if it is gone
    /// (it is not marked then).
    async fn is_local_original(&self, message: MessageId) -> Result<bool, Error> {
        match self.is_local(message).await {
            Err(Error::Store(hermod_store::Error::UnknownMessage(_))) => Ok(false),
            other => other,
        }
    }

    pub(crate) async fn raw_message(&self, message: MessageId) -> Result<Vec<u8>, Error> {
        match self
            .store
            .run(move |store| store.raw_message(message))
            .await
        {
            Err(Error::Store(hermod_store::Error::MissingBlob(_))) => self.refetch(message).await,
            other => other,
        }
    }

    async fn refetch(&self, message: MessageId) -> Result<Vec<u8>, Error> {
        let location = self
            .store
            .run(move |store| store.message_location(message))
            .await?;
        let account = location.account.clone();
        let (reply, response) = oneshot::channel();
        let command = Command::Refetch {
            message,
            location,
            reply,
        };
        self.send_command(&account, command).await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    pub(crate) fn account(&self, id: &AccountId) -> Result<AccountConfig, Error> {
        self.accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|account| &account.id == id)
            .cloned()
            .ok_or_else(|| Error::UnknownAccount(id.to_string()))
    }

    /// Sends a command to the account's actor, starting the actor first if needed.
    async fn send_command(&self, account: &AccountId, command: Command) -> Result<(), Error> {
        self.actor_commands(account)
            .await?
            .send(command)
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))
    }

    /// The command channel of the account's actor, starting the actor first if needed.
    async fn actor_commands(&self, account: &AccountId) -> Result<mpsc::Sender<Command>, Error> {
        let account_config = self.account(account)?;
        let mut actors = self.actors.lock().await;
        let actor = actors.entry(account.clone()).or_insert_with(|| {
            actor::spawn(ActorContext {
                account: account_config,
                connector: Arc::clone(&self.connector),
                store: self.store.clone(),
                events: self.events.clone(),
                settings: self.settings,
            })
        });
        Ok(actor.commands.clone())
    }
}

/// `composed` as queued mail, after checking its addresses: one the SMTP server could never
/// take is refused here, before it is queued.
fn outgoing_mail(
    composed: hermod_mime::ComposedMessage,
    skip_sent_copy: bool,
) -> Result<OutgoingMail, Error> {
    hermod_smtp::envelope(&composed.envelope_from, &composed.recipients)
        .map_err(|error| Error::InvalidAddress(error.to_string()))?;
    let raw = String::from_utf8(composed.bytes).map_err(|_| Error::Smtp {
        reason: "the composed message is not 7-bit".to_owned(),
        permanent: true,
    })?;
    Ok(OutgoingMail {
        envelope_from: composed.envelope_from,
        recipients: composed.recipients,
        raw,
        skip_sent_copy,
    })
}
