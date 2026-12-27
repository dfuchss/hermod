//! The engine façade the app and the CLI use.

use crate::actor::{self, ActorContext, ActorHandle, Command};
use crate::config::{AccountConfig, DavAccountConfig};
use crate::connector::Connector;
use crate::crypto::Protection;
use crate::dav_actor::DavHandle;
use crate::dto;
use crate::error::Error;
use crate::operations::{self, Queueing, now_millis};
use crate::remote_images::{RemoteContext, RemoteRequest};
use crate::store_handle::StoreHandle;
use hermod_core::{AccountId, MailboxId, MessageId};
use hermod_gpg::{GpgBackend, GpgsmBackend, PassphrasePrompt};
use hermod_mime::{Draft, Mailbox, ReplyKind};
use hermod_protocol::{
    AccountSummary, ConnectionState, DisplayMessage, EncryptionSummary, EngineEvent,
    MailboxSummary, MessageFilter, MessageSort, MessageSummary,
};
use hermod_store::{Batch, MessageState};
use std::collections::{BTreeMap, HashMap};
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
    /// The saved draft it was written in ([`Engine::save_draft`]): removed (here and on the
    /// server) once the mail is sent, so it stays while the mail is held, undone or refused.
    pub draft: Option<i64>,
    /// The user turned encryption off for this message themselves: only then does mail of an
    /// account that encrypts by default (in [`Protection::scheme`]) go out unencrypted.
    pub unencrypted_chosen: bool,
    /// Which signature block of the text is the user's own: kept with a saved draft, so the
    /// compose window tells it from a forwarded copy when the draft is opened again. Sending
    /// ignores it.
    pub signature: hermod_protocol::DraftSigned,
}

/// One user action (a bulk move, a sent message): its changes are replayed together and can
/// be undone together while [`EngineSettings::undo_window`] holds them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ActionId(pub i64);

/// Where a message is listed and its flags ([`Engine::message_place`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePlace {
    pub account: AccountId,
    /// The mailbox it is listed in (where a pending move puts it).
    pub mailbox: MailboxId,
    /// IMAP flags such as `\\Seen`.
    pub flags: Vec<String>,
}

/// Mail taken back from the outbox ([`Engine::undo_send`]).
pub enum UndoneSend {
    /// Its fields: of unencrypted mail as it was sent (signed or not); of mail encrypted
    /// without an own key as it was written, with the protection it was sent with.
    Fields(Box<FailedDraft>),
    /// Encrypted mail: what was written is in this saved draft, sealed, with the protection it
    /// was sent with; opening it ([`Engine::draft`]) decrypts it.
    Sealed(i64),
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
    /// The first pause before a failed connection is tried again; it doubles (with jitter)
    /// up to [`EngineSettings::max_reconnect_delay`].
    pub reconnect_delay: Duration,
    pub max_reconnect_delay: Duration,
    /// How long moves, deletes and sent mail wait before they go to the server, so they can
    /// be undone ([`Engine::undo`], [`Engine::undo_send`]); zero sends them at once.
    pub undo_window: Duration,
    /// How large mail may be to be downloaded by itself.
    pub download_limits: DownloadLimits,
}

/// How large mail may be to be downloaded by itself: larger mail is stored (IMAP) or listed in
/// the Inbox (POP3) by its header, and only the user downloads it ([`Engine::download_message`],
/// up to [`crate::MAX_BY_HAND`]). Lower limits than the defaults are for tests and the demo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadLimits {
    /// Bytes by `RFC822.SIZE`; at most (and by default) [`hermod_imap::MAX_MESSAGE_BYTES`].
    pub imap: u64,
    /// Bytes by the size `LIST` gives; at most (and by default) [`hermod_pop::MAX_MESSAGE`].
    pub pop: u64,
}

impl Default for DownloadLimits {
    fn default() -> Self {
        Self {
            imap: hermod_imap::MAX_MESSAGE_BYTES,
            pop: hermod_pop::MAX_MESSAGE as u64,
        }
    }
}

impl DownloadLimits {
    /// The IMAP limit in force: never above what a session downloads at all.
    pub(crate) fn imap(self) -> u64 {
        self.imap.min(hermod_imap::MAX_MESSAGE_BYTES)
    }

    /// The POP3 limit in force: never above what a session downloads at all.
    pub(crate) fn pop(self) -> u64 {
        self.pop.min(hermod_pop::MAX_MESSAGE as u64)
    }
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_mins(5),
            idle_timeout: Duration::from_mins(25),
            reconnect_delay: Duration::from_secs(5),
            max_reconnect_delay: Duration::from_mins(10),
            undo_window: Duration::ZERO,
            download_limits: DownloadLimits::default(),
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
    pub(crate) actors: Mutex<HashMap<AccountId, ActorHandle>>,
    pub(crate) dav_actors: Mutex<HashMap<AccountId, DavHandle>>,
    /// gpg for `OpenPGP` signing, encryption and their checks; `None` if it is not installed.
    pub(crate) openpgp: Option<GpgBackend>,
    /// gpgsm for S/MIME; `None` if it is not installed.
    pub(crate) smime: Option<GpgsmBackend>,
    /// Keys found on the network for the user to confirm.
    pub(crate) located_keys: std::sync::Mutex<crate::located::LocatedKeys>,
    /// Autocrypt keydata gpg has read already.
    pub(crate) parsed_keys: std::sync::Mutex<crate::autocrypt::ParsedKeys>,
    /// DKIM/DMARC checks of received mail; `None`: not checked.
    pub(crate) authenticator: Option<Arc<crate::authentication::MailAuthenticator>>,
    /// The accounts file the engine keeps in step with its accounts, if it was opened from one
    /// ([`Engine::from_config_file`]).
    pub(crate) config_file: Option<crate::accounts::ConfigFile>,
    /// Accounts (mail and DAV) the caller asked to watch: watched again after an update.
    pub(crate) watched: std::sync::Mutex<std::collections::HashSet<AccountId>>,
    /// The address each DAV account's discovery was last redirected to and the user has not
    /// decided about yet ([`Engine::confirm_dav_redirect`] takes only such an address).
    pub(crate) dav_redirects: crate::dav_actor::Redirects,
    /// Held while an account is added, updated or removed: one change at a time.
    pub(crate) lifecycle: Mutex<()>,
    /// Accounts being updated or removed: no actor starts for them meanwhile (changed under
    /// the lock of `actors` or `dav_actors`, read under it too).
    pub(crate) paused: std::sync::Mutex<std::collections::HashSet<AccountId>>,
    /// Moves of local (POP3) mail that [`Self::undo`] can still take back.
    pub(crate) local_moves: std::sync::Mutex<crate::triage::LocalMoves>,
    /// What was written in encrypted mail held for undo without an own key (memory only).
    pub(crate) held_drafts: std::sync::Mutex<crate::outbox::HeldDrafts>,
    /// Remote images fetched this session (memory only).
    pub(crate) remote_cache: crate::remote_images::ImageCache,
    /// Preferences and identities, as the settings screen changes them.
    pub(crate) user: RwLock<crate::settings::UserSettings>,
    /// The mail rules, shared with the actors (which run them on new mail).
    pub(crate) rules: Arc<crate::rules::RuleBook>,
    /// The download options, shared with the actors (read when a sync starts).
    pub(crate) downloads: Arc<crate::download::DownloadBook>,
    /// Messages being downloaded by hand ([`Self::download_message`]): one download each.
    pub(crate) downloading: std::sync::Mutex<std::collections::HashSet<MessageId>>,
    /// The memory of the reminders shown and the signal of changed calendars.
    pub(crate) reminders: crate::reminders::ReminderState,
    /// The data directory is being moved ([`Self::begin_relocation`]): no actor starts, no
    /// reminder is checked and the rules memory is not written.
    pub(crate) relocating: crate::relocation::Pause,
    /// The view that was open last (`last_view.rs`).
    pub(crate) last_view: crate::last_view::LastViewFile,
}

impl<C: Connector> Engine<C> {
    /// Opens (or creates) the store in `data_dir` for the configured accounts.
    pub fn open(
        data_dir: &Path,
        accounts: Vec<AccountConfig>,
        connector: C,
        settings: EngineSettings,
    ) -> Result<Self, Error> {
        for account in &accounts {
            crate::local_contacts::refuse_reserved(&account.id)?;
        }
        let store = StoreHandle::open(data_dir, &accounts)?;
        let relocating = crate::relocation::Pause::default();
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
            parsed_keys: std::sync::Mutex::default(),
            authenticator: None,
            config_file: None,
            watched: std::sync::Mutex::default(),
            dav_redirects: Arc::default(),
            lifecycle: Mutex::new(()),
            paused: std::sync::Mutex::default(),
            local_moves: std::sync::Mutex::default(),
            held_drafts: std::sync::Mutex::default(),
            remote_cache: crate::remote_images::ImageCache::default(),
            user: RwLock::new(crate::settings::UserSettings::new(settings.undo_window)),
            rules: Arc::new(crate::rules::RuleBook::new(
                Some(data_dir.join(crate::rules::APPLIED_FILE)),
                relocating.clone(),
            )),
            downloads: Arc::default(),
            downloading: std::sync::Mutex::default(),
            reminders: crate::reminders::ReminderState::new(Some(
                data_dir.join(crate::reminders::FIRED_FILE),
            )),
            relocating,
            last_view: crate::last_view::LastViewFile::new(data_dir),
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

    /// Checks DKIM and DMARC of received mail with `authenticator` (for accounts that have
    /// it on); without it, only the own server's `Authentication-Results` are shown.
    #[must_use]
    pub fn with_authentication(
        mut self,
        authenticator: crate::authentication::MailAuthenticator,
    ) -> Self {
        self.authenticator = Some(Arc::new(authenticator));
        self
    }

    /// Receives every event from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    /// The last connection state of each mail account that connected or tried to since the
    /// engine started, by account id: what the `ConnectionChanged` events said, for a UI
    /// that starts after them.
    pub async fn connection_states(&self) -> BTreeMap<String, ConnectionState> {
        let actors = self.actors.lock().await;
        actors
            .iter()
            .filter_map(|(account, actor)| {
                let state = *actor
                    .connection
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                state.map(|state| (account.to_string(), state))
            })
            .collect()
    }

    pub fn accounts(&self) -> Vec<AccountSummary> {
        let signatures = self.signatures();
        let position = self.preferences().compose.signature_position;
        self.account_configs()
            .iter()
            .map(|account| {
                let mut summary = dto::account_summary(account);
                if account.smtp.is_some() {
                    summary.identities = self.identities(&account.id).unwrap_or_default();
                    summary.signatures.clone_from(&signatures);
                    summary.signature_position = position;
                }
                summary
            })
            .collect()
    }

    /// Fails if a new account cannot be called `id`, because a mail or DAV account (or the
    /// Local address book) is.
    pub fn check_new_id(&self, id: &AccountId) -> Result<(), Error> {
        if crate::local_contacts::is_local(id)
            || self.account(id).is_ok()
            || self.dav_account(id).is_ok()
        {
            return Err(Error::DuplicateAccount(id.to_string()));
        }
        Ok(())
    }

    /// Adds an account while running, and to the accounts file if the engine has one.
    pub async fn add_account(&self, account: AccountConfig) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        self.check_new_id(&account.id)?;
        self.store.add_account(&account).await?;
        let id = account.id.clone();
        {
            let mut accounts = self
                .accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if accounts.iter().any(|known| known.id == account.id) {
                return Err(Error::DuplicateAccount(account.id.to_string()));
            }
            accounts.push(account);
        }
        if let Err(error) = self.save_config().await {
            self.forget_account(&id);
            return Err(error);
        }
        Ok(())
    }

    /// Swaps the mail accounts at positions `one` and `other` of the running list (which is
    /// the order of the accounts file and of every list of accounts).
    pub(crate) fn swap_accounts(&self, one: usize, other: usize) {
        let mut accounts = self
            .accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if one < accounts.len() && other < accounts.len() {
            accounts.swap(one, other);
        }
    }

    /// Drops the mail account from the running list (not from the store or the file).
    pub(crate) fn forget_account(&self, id: &AccountId) -> Option<AccountConfig> {
        let mut accounts = self
            .accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let index = accounts.iter().position(|account| &account.id == id)?;
        Some(accounts.remove(index))
    }

    /// Puts a forgotten mail account back in the running list.
    pub(crate) fn restore_account(&self, account: AccountConfig) {
        self.accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(account);
    }

    /// Puts `account` in the place of the mail account with its id; returns the old one.
    pub(crate) fn replace_account(&self, account: AccountConfig) -> Option<AccountConfig> {
        let mut accounts = self
            .accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let slot = accounts.iter_mut().find(|known| known.id == account.id)?;
        Some(std::mem::replace(slot, account))
    }

    /// The mail accounts as configured.
    pub(crate) fn account_configs(&self) -> Vec<AccountConfig> {
        self.accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Syncs the account's mailbox `name` once (also one the download options leave out).
    pub(crate) async fn sync_mailbox_named(
        &self,
        account: &AccountId,
        name: String,
    ) -> Result<(), Error> {
        let (reply, response) = oneshot::channel();
        self.send_command(account, Command::SyncMailbox { name, reply })
            .await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Syncs every mailbox of the account once; progress also goes out as events.
    pub async fn sync(&self, account: &AccountId) -> Result<(), Error> {
        let (reply, response) = oneshot::channel();
        self.send_command(account, Command::Sync { reply }).await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Starts a sync of every mailbox of the account without waiting for it: it uploads the
    /// queue first, then brings what the server made of it (e.g. imported mail) into view.
    pub(crate) async fn sync_soon(&self, account: &AccountId) -> Result<(), Error> {
        let (reply, _) = oneshot::channel();
        self.send_command(account, Command::Sync { reply }).await
    }

    /// Keeps the account in sync in the background (IDLE on INBOX, polling for the rest)
    /// until [`Engine::shutdown`] or the engine is dropped.
    pub async fn watch(&self, account: &AccountId) -> Result<(), Error> {
        self.send_command(account, Command::Watch).await?;
        self.watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account.clone());
        Ok(())
    }

    /// Writes the open view if it waits for that, stops every actor and waits until their
    /// connections are logged out.
    pub async fn shutdown(&self) {
        // First, as logging out may take longer than the app waits. If it fails, the next start
        // opens the view saved before.
        let _ = self.flush_last_view().await;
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

    /// The stored mailboxes of the account (without those a queued delete removes).
    pub async fn mailboxes(&self, account: &AccountId) -> Result<Vec<MailboxSummary>, Error> {
        let config = self.account(account)?;
        let local = config.incoming_is_local();
        let account = config.id;
        let mailboxes = self.visible_mailboxes(&account).await?;
        let options = self.downloads.of(&account);
        let smart_inbox = self.smart_inbox();
        let unread_shown = if smart_inbox.all_unread && smart_inbox.includes(account.as_str()) {
            crate::smart_inbox::members(&mailboxes, smart_inbox.folders)
        } else {
            std::collections::HashSet::new()
        };
        Ok(mailboxes
            .into_iter()
            .map(|mailbox| {
                let synced = local || options.syncs(&mailbox.name);
                // What is read elsewhere shows only in a mailbox that is synced.
                let in_all_unread = synced && unread_shown.contains(&mailbox.id);
                let mut summary = dto::mailbox_summary(&account, mailbox);
                summary.synced = synced;
                summary.in_all_unread = in_all_unread;
                summary
            })
            .collect())
    }

    /// A page of a mailbox, newest first.
    pub async fn messages(
        &self,
        mailbox: MailboxId,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<MessageSummary>, Error> {
        let messages = self
            .store
            .read(move |store| store.list_messages(mailbox, offset, limit))
            .await?;
        Ok(messages.into_iter().map(dto::message_summary).collect())
    }

    /// The ids of the messages listed in `mailbox` that pass `filter` (and of those of `keep`
    /// listed there whatever marks it asks for, if they hold its text), in `sort` order (equal
    /// keys newest first).
    pub async fn message_ids(
        &self,
        mailbox: MailboxId,
        sort: MessageSort,
        filter: MessageFilter,
        keep: Vec<MessageId>,
    ) -> Result<Vec<MessageId>, Error> {
        self.store
            .read(move |store| store.listed_message_ids(mailbox, sort, &filter, &keep))
            .await
    }

    /// The summaries of those of `messages` still stored, in no particular order: the rows of
    /// a list page whose ids [`Self::message_ids`] gave.
    pub async fn message_summaries(
        &self,
        messages: Vec<MessageId>,
    ) -> Result<Vec<MessageSummary>, Error> {
        let summaries = self
            .store
            .read(move |store| store.message_summaries(&messages))
            .await?;
        Ok(summaries.into_iter().map(dto::message_summary).collect())
    }

    /// A page of the account's mailbox named `name` (as the server names it), newest first:
    /// [`Self::messages`] for callers that know a name (the CLI).
    pub async fn messages_named(
        &self,
        account: &AccountId,
        name: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<MessageSummary>, Error> {
        let mailbox = self.mailbox_named(account, name).await?;
        self.messages(mailbox, offset, limit).await
    }

    /// The stored mailbox of the account named `name` (as the server names it).
    pub async fn mailbox_named(&self, account: &AccountId, name: &str) -> Result<MailboxId, Error> {
        self.mailboxes(account)
            .await?
            .into_iter()
            .find(|mailbox| mailbox.name == name)
            .map(|mailbox| MailboxId(mailbox.id))
            .ok_or_else(|| Error::UnknownMailbox {
                account: account.to_string(),
                mailbox: name.to_owned(),
            })
    }

    /// Full-text search over all accounts, best matches first.
    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<MessageSummary>, Error> {
        let query = query.to_owned();
        let messages = self
            .store
            .read(move |store| {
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
    /// Remote images stay out ([`Self::load_remote_images`] loads them).
    pub async fn open_message(
        &self,
        message: MessageId,
        prompt: PassphrasePrompt,
    ) -> Result<DisplayMessage, Error> {
        self.open_message_with(message, prompt, RemoteRequest::Status)
            .await
    }

    /// [`Self::open_message`] with the remote images handled as `remote` asks.
    pub(crate) async fn open_message_with(
        &self,
        message: MessageId,
        prompt: PassphrasePrompt,
        remote: RemoteRequest,
    ) -> Result<DisplayMessage, Error> {
        let raw = self.readable_raw(message).await?;
        let state = self.listed_state(message).await?;
        let config = self.account(&state.location.account).ok();
        let checked = self.message_security(&raw, prompt, config.as_ref()).await?;
        let mut authentication = self
            .known_authentication(message, &raw, config.as_ref())
            .await?;
        let outer_senders = hermod_mime::sender_addresses(&raw);
        let mut shown =
            tokio::task::spawn_blocking(move || hermod_mime::display_with_remote_images(&raw))
                .await
                .map_err(|error| Error::StoreTask(error.to_string()))?;
        show_content(&mut shown, &checked);
        let header_protection =
            crate::incoming::apply_protected_headers(&mut shown, &checked, &outer_senders);
        let own_markdown = self
            .show_own_markdown(
                &mut shown,
                crate::own_markdown::MarkdownOrigin {
                    message,
                    account: config.as_ref(),
                    mailbox: state.location.mailbox,
                    senders: &outer_senders,
                },
            )
            .await?;
        let remote_context = RemoteContext {
            message,
            senders: &outer_senders,
            encrypted: checked.security.encryption != EncryptionSummary::None,
            decrypted: checked.security.encryption == EncryptionSummary::Decrypted,
            authentication: &mut authentication,
        };
        let remote_images = self
            .resolve_remote_images(&mut shown, remote_context, remote)
            .await?;
        let mut display = dto::display_message(
            message,
            state,
            shown,
            dto::Verdicts {
                security: checked.security,
                header_protection,
                authentication,
            },
        );
        display.remote_images = remote_images;
        display.own_markdown = own_markdown;
        display.idn_sender = outer_senders
            .first()
            .and_then(|sender| hermod_mime::ascii_domain_address(sender));
        self.offer_download(&mut display).await?;
        Ok(display)
    }

    /// The state of `message`, located where a pending move lists it.
    /// Where `message` is listed now and its flags; None once it is gone: deleted (also by a
    /// queued delete) or moved away by a sync. A pending move lists it in its target.
    pub async fn message_place(&self, message: MessageId) -> Result<Option<MessagePlace>, Error> {
        self.store
            .read(move |store| {
                let Some((mailbox, flags)) = store.listed_place(message)? else {
                    return Ok(None);
                };
                let account = store.message_location(message)?.account;
                Ok(Some(MessagePlace {
                    account,
                    mailbox,
                    flags: flags.iter().map(str::to_owned).collect(),
                }))
            })
            .await
    }

    async fn listed_state(&self, message: MessageId) -> Result<MessageState, Error> {
        self.store
            .read(move |store| {
                let mut state = store.message_state(message)?;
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
            .await
    }

    /// Shows a message too large to download by itself by its header and size only: the
    /// reader offers to download it ([`Self::download_message`]). One downloaded but too large
    /// to read into memory is shown by its start, without attachments (cut off, and not to be
    /// opened from there): saving it as an `.eml` file gets all of it.
    async fn offer_download(&self, display: &mut DisplayMessage) -> Result<(), Error> {
        let message = MessageId(display.id);
        let (state, size) = self
            .store
            .read(move |store| {
                Ok((
                    store.partial_state(message)?,
                    store.message_summary(message)?.size,
                ))
            })
            .await?;
        if let Some(state) = state.filter(|state| state.manual) {
            display.download_size = Some(state.server_size);
            display.body_text = String::new();
            display.sanitized_html = None;
            display.own_markdown = false;
            display.attachments = Vec::new();
        } else if state.is_none() && size > hermod_store::MAX_WHOLE_READ {
            display.attachments = Vec::new();
            let megabytes = crate::too_large::megabytes(size);
            display
                .body_text
                .push_str("\n\n[Hermod shows only the start of this message (");
            display.body_text.push_str(&megabytes.to_string());
            display
                .body_text
                .push_str(" MB). Save it as an .eml file to open all of it in another app.]");
        }
        Ok(())
    }

    /// A draft answering or forwarding the message, from the account it is in.
    pub async fn reply_draft(&self, message: MessageId, kind: ReplyKind) -> Result<Draft, Error> {
        let raw = self.raw_message(message).await?;
        let location = self
            .store
            .run(move |store| store.message_location(message))
            .await?;
        let account = self.account(&location.account)?;
        let own_addresses: Vec<String> = self
            .identity_addresses(&account)
            .into_iter()
            .chain(account.sender.iter().map(|sender| sender.email.clone()))
            .chain(std::iter::once(account.username().to_owned()))
            .collect();
        let mut draft = hermod_mime::reply_draft(&raw, kind, &own_addresses);
        // A forward of encrypted mail takes its decrypted text and files; the app sends it
        // encrypted, or unencrypted only after asking.
        if kind == ReplyKind::Forward
            && let Ok(Some(content)) = self
                .unwrapped_content(&raw, PassphrasePrompt::Never, Some(&account))
                .await
        {
            draft = hermod_mime::forward_decrypted(&raw, &content);
        }
        // Answered with the real subject, not `[...]`: the answer is encrypted too.
        if let Some(subject) = self.encrypted_subject(&raw, &account).await {
            draft.subject = hermod_mime::reply_subject(kind, &subject);
        }
        self.answer_from_identity(&account, &raw, &mut draft);
        Ok(draft)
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
        self.set_flags(&[message], flag, set).await.map(drop)
    }

    /// Like [`Self::set_flag`] for several messages: one STORE per mailbox. Flag changes are
    /// not held; undo one by setting the flag back.
    pub async fn set_flags(
        &self,
        messages: &[MessageId],
        flag: &str,
        set: bool,
    ) -> Result<ActionId, Error> {
        if !hermod_imap::is_valid_flag(flag) {
            return Err(Error::InvalidFlag(flag.to_owned()));
        }
        let (local_flag, flag) = (flag.to_owned(), flag.to_owned());
        self.mutate(
            messages,
            |_, _| Ok(()),
            move |store, message| crate::pop::set_flag(store, message, &local_flag, set),
            move |store, message, batch| operations::change_flag(store, message, &flag, set, batch),
        )
        .await
    }

    /// Marks every message listed in `mailbox` read, also those no list has loaded: as
    /// [`Self::set_flags`] does, at once here and on the server with one STORE per mailbox,
    /// queued while offline (POP3 mail is local and only changed here). Returns how many
    /// were unread.
    pub async fn mark_mailbox_read(&self, mailbox: MailboxId) -> Result<usize, Error> {
        let unread = self
            .store
            .read(move |store| store.unread_message_ids(mailbox))
            .await?;
        if !unread.is_empty() {
            self.set_flags(&unread, "\\Seen", true).await?;
        }
        Ok(unread.len())
    }

    /// Moves the message to another mailbox of its account: it is listed in the target at
    /// once, and stays there once the server did the move.
    pub async fn move_message(
        &self,
        message: MessageId,
        destination: MailboxId,
    ) -> Result<(), Error> {
        self.move_messages(&[message], destination).await.map(drop)
    }

    /// Moves messages (of the destination's account) to `destination`: one MOVE per source
    /// mailbox, held for the undo window.
    pub async fn move_messages(
        &self,
        messages: &[MessageId],
        destination: MailboxId,
    ) -> Result<ActionId, Error> {
        let hold = self.hold_until();
        self.mutate(
            messages,
            move |store, message| {
                let account = store.message_location(message)?.account;
                operations::check_mailbox_of(store, &account, destination)
            },
            move |store, message| crate::pop::move_message(store, message, destination),
            move |store, message, batch| {
                let queueing = Queueing {
                    batch,
                    not_before: hold,
                };
                operations::move_message(store, message, destination, queueing)
            },
        )
        .await
    }

    /// Moves the message to Trash; deletes it for good if there is no Trash or it is in there.
    pub async fn delete_message(&self, message: MessageId) -> Result<(), Error> {
        self.delete_messages(&[message]).await.map(drop)
    }

    /// Like [`Self::delete_message`] for several messages, held for the undo window.
    pub async fn delete_messages(&self, messages: &[MessageId]) -> Result<ActionId, Error> {
        let hold = self.hold_until();
        self.mutate(
            messages,
            |_, _| Ok(()),
            crate::pop::delete_message,
            move |store, message, batch| {
                let queueing = Queueing {
                    batch,
                    not_before: hold,
                };
                operations::delete_message(store, message, queueing)
            },
        )
        .await
    }

    /// Applies a change to every message: `local` at once to local mail of POP3 accounts
    /// (durably, message by message; a move is remembered for [`Self::undo`] during the undo
    /// window), `remote` to the others in one transaction and one batch (it returns the account
    /// whose queue grew); then asks those accounts to replay. Nothing changes unless every
    /// message exists and passes `check` (a destination in its account, say): local changes
    /// cannot be rolled back, so a stale id must not stop the action half-way.
    pub(crate) async fn mutate(
        &self,
        messages: &[MessageId],
        check: impl Fn(&hermod_store::Store, MessageId) -> Result<(), Error> + Send + 'static,
        local: impl Fn(&mut hermod_store::Store, MessageId) -> Result<(), Error> + Send + 'static,
        remote: impl Fn(&hermod_store::Store, MessageId, Batch) -> Result<AccountId, Error>
        + Send
        + 'static,
    ) -> Result<ActionId, Error> {
        let local_accounts = self.local_accounts();
        let messages = messages.to_vec();
        let (batch, queued, moved) = self
            .store
            .try_run(move |store| {
                for message in &messages {
                    store.message_location(*message)?;
                    check(store, *message)?;
                }
                let mut on_server = Vec::new();
                let mut moved = Vec::new();
                for message in messages {
                    let before = store.message_location(message)?;
                    if local_accounts.contains(&before.account) {
                        local(store, message)?;
                        if let Ok(after) = store.message_location(message)
                            && after.mailbox != before.mailbox
                        {
                            moved.push((message, before.mailbox));
                        }
                    } else {
                        on_server.push(message);
                    }
                }
                store.atomically(|store| {
                    let batch = store.new_batch()?;
                    let mut queued = Vec::new();
                    for message in on_server {
                        let account = remote(store, message, batch)?;
                        if !queued.contains(&account) {
                            queued.push(account);
                        }
                    }
                    Ok::<_, Error>((batch, queued, moved))
                })
            })
            .await?;
        let action = ActionId(batch.0);
        self.remember_local_moves(action, moved);
        for account in queued {
            self.replay_soon(&account).await?;
        }
        Ok(action)
    }

    /// The POP3 accounts, whose mail is local and changed at once.
    pub(crate) fn local_accounts(&self) -> Vec<AccountId> {
        self.accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|account| account.pop3().is_some())
            .map(|account| account.id.clone())
            .collect()
    }

    /// When changes made now are due: after the undo window.
    pub(crate) fn hold_until(&self) -> i64 {
        let undo_window = self.undo_window();
        if undo_window.is_zero() {
            return 0;
        }
        let window = i64::try_from(undo_window.as_millis()).unwrap_or(i64::MAX);
        now_millis().saturating_add(window)
    }

    /// Composes the draft and queues it (the outbox): it goes out by SMTP when the account is
    /// online (after the undo window), then the same bytes are appended to Sent. The account's
    /// sender is the `From`. `original` is the message the draft answers or forwards: once
    /// sent, it gets `\\Answered` (reply) or `$Forwarded` (forward, if the server keeps that
    /// keyword). With `protection`, the mail is signed and/or encrypted now, gpg may ask for
    /// the passphrase; the queued (and later Sent) bytes are the protected ones. Returns the
    /// action for [`Self::undo_send`].
    pub async fn send(
        &self,
        account: &AccountId,
        draft: Draft,
        options: SendOptions,
    ) -> Result<ActionId, Error> {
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
    ) -> Result<ActionId, Error> {
        self.queue_mail(account, draft, options, Some(failed)).await
    }

    async fn queue_mail(
        &self,
        account: &AccountId,
        mut draft: Draft,
        options: SendOptions,
        replaces_failed: Option<i64>,
    ) -> Result<ActionId, Error> {
        let config = self.account(account)?;
        let protection = options.protection;
        if !protection.encrypt
            && !options.unencrypted_chosen
            && crate::crypto::encrypts_by_default(&config, protection.scheme)
        {
            return Err(Error::UnencryptedNotChosen(account.to_string()));
        }
        // From the identity the draft names (an answer from an alias), else the default.
        let chosen = draft.from.as_ref().map(|from| from.email.as_str());
        let (Some(identity), Some(_)) = (self.sending_identity(&config, chosen), &config.smtp)
        else {
            return Err(Error::NotSendingAccount(account.to_string()));
        };
        draft.from = Some(Mailbox {
            name: identity.name,
            email: identity.email,
        });
        // Checked before anything is signed, so gpg is not asked in vain; every copy carries
        // its Message-ID and Date.
        let composed = hermod_mime::compose(&draft)?;
        let messages = self
            .outgoing_messages(&config, &draft, &composed, options.protection)
            .await?;
        let (options, held) = self.keep_for_undo(&config, draft, options).await?;
        let action = self
            .enqueue_copies(account, messages, options, replaces_failed)
            .await?;
        if let Some(held) = held {
            self.held_drafts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remember(action, self.hold_until(), held);
        }
        Ok(action)
    }

    /// Encrypted mail held for undo keeps what was written beside it (the queued bytes are
    /// ciphertext even to the sender's own eyes), so undo opens it again with the protection
    /// it was sent with: as a draft sealed to the own key, which goes once the mail is sent
    /// like any draft the mail was written in. Without an own key such a draft would be
    /// plaintext, here and on the server: what was written is then kept in memory only, while
    /// the mail is held (returned here, for [`crate::outbox::HeldDrafts`]).
    async fn keep_for_undo(
        &self,
        config: &AccountConfig,
        draft: Draft,
        mut options: SendOptions,
    ) -> Result<(SendOptions, Option<FailedDraft>), Error> {
        if !options.protection.encrypt || self.undo_window().is_zero() {
            return Ok((options, None));
        }
        if self
            .own_key_if_any(config, options.protection.scheme)
            .await?
            .is_none()
        {
            let held = FailedDraft {
                account: config.id.clone(),
                draft,
                options,
            };
            return Ok((options, Some(held)));
        }
        let current = self.saved_draft(options.draft).await?;
        options.draft = Some(self.save_draft(&config.id, current, draft, options).await?);
        Ok((options, None))
    }

    /// Queues a composed message of the account in the outbox (see [`Self::send`]).
    pub(crate) async fn enqueue(
        &self,
        account: &AccountId,
        composed: hermod_mime::ComposedMessage,
        original: Option<(MessageId, hermod_mime::ReplyKind)>,
    ) -> Result<(), Error> {
        let options = SendOptions {
            original,
            ..SendOptions::default()
        };
        self.enqueue_copies(account, vec![(composed, false)], options, None)
            .await
            .map(drop)
    }

    /// The draft refused mail was built from, to edit and send it again: its account, the
    /// draft and the message it answers or forwards. Encrypted mail cannot be edited (its text
    /// is only in the ciphertext); retry or discard it.
    pub async fn failed_mail_draft(&self, id: i64) -> Result<FailedDraft, Error> {
        let (account, raw, envelope) = self.failed(id).await?;
        let structure = hermod_mime::security_structure(&raw);
        if structure.wrapped.is_some() {
            return Err(Error::EncryptedFailedMail);
        }
        let draft = hermod_mime::draft_of_sent(&raw, &envelope.recipients);
        let original = envelope
            .original
            .map(|original| (original.message, original.kind()));
        let saved = self.saved_draft(envelope.draft).await?;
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
                draft: saved,
                // It was queued unencrypted, so that was settled.
                unencrypted_chosen: true,
                signature: hermod_protocol::DraftSigned::InText,
            },
        })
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
    pub(crate) async fn replay_soon(&self, account: &AccountId) -> Result<(), Error> {
        let commands = match self.actor_commands(account).await {
            // Each caller queued its change in the store first: it is replayed once the move
            // ends or the app restarts on the moved data.
            Err(Error::Relocating) => return Ok(()),
            other => other?,
        };
        match commands.try_send(Command::Replay) {
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(Error::ActorStopped(account.to_string()))
            }
            _ => Ok(()),
        }
    }

    /// Whether the message is local mail of a POP3 account, which no server hears of.
    pub(crate) async fn is_local(&self, message: MessageId) -> Result<bool, Error> {
        let location = self
            .store
            .run(move |store| store.message_location(message))
            .await?;
        Ok(self.account(&location.account)?.pop3().is_some())
    }

    /// Downloads a stored message again whose blob is missing or damaged.
    pub(crate) async fn refetch(&self, message: MessageId) -> Result<Vec<u8>, Error> {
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
    pub(crate) async fn send_command(
        &self,
        account: &AccountId,
        command: Command,
    ) -> Result<(), Error> {
        self.actor_commands(account)
            .await?
            .send(command)
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))
    }

    /// The command channel of the account's actor, starting the actor first if needed.
    pub(crate) async fn actor_commands(
        &self,
        account: &AccountId,
    ) -> Result<mpsc::Sender<Command>, Error> {
        let mut actors = self.actors.lock().await;
        if self.is_relocating() {
            return Err(Error::Relocating);
        }
        if self.is_paused(account) {
            return Err(Error::ActorStopped(account.to_string()));
        }
        // Read under the lock and after the pause check: one read before could be the settings
        // an update replaced while this waited, and the actor would run with them.
        let account_config = self.account(account)?;
        let actor = actors.entry(account.clone()).or_insert_with(|| {
            actor::spawn(ActorContext {
                account: account_config,
                connector: Arc::clone(&self.connector),
                store: self.store.clone(),
                events: self.events.clone(),
                settings: self.settings,
                connection: Arc::default(),
                retry_now: Arc::default(),
                rules: Arc::clone(&self.rules),
                downloads: Arc::clone(&self.downloads),
            })
        });
        Ok(actor.commands.clone())
    }
}

/// Of encrypted mail only the decrypted entity is shown, nothing around it (EFAIL), and of
/// content without integrity protection only its text; locked mail shows nothing.
fn show_content(shown: &mut hermod_mime::DisplayMessage, checked: &crate::incoming::Checked) {
    match &checked.shown {
        // Content without integrity protection may have been changed on the way (EFAIL): its
        // text only, no HTML, no images and no attachments (a CBC gadget can build a part).
        Some(inner) if checked.security.without_integrity => {
            shown.body_text.clone_from(&inner.body_text);
            shown.sanitized_html = None;
            shown.remote_images.clear();
            shown.attachments.clear();
            shown.markdown = None;
        }
        Some(inner) => {
            shown.body_text.clone_from(&inner.body_text);
            shown.markdown.clone_from(&inner.markdown);
            shown.sanitized_html.clone_from(&inner.sanitized_html);
            shown.remote_images.clone_from(&inner.remote_images);
            shown.attachments.clone_from(&inner.attachments);
        }
        None if matches!(
            checked.security.encryption,
            EncryptionSummary::Locked { .. }
        ) =>
        {
            shown.body_text.clear();
            shown.sanitized_html = None;
            shown.remote_images.clear();
            shown.attachments.clear();
            shown.markdown = None;
        }
        None => {}
    }
}
