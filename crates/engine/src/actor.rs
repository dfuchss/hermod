//! The per-account actor: one tokio task owning the account's worker connection.
//!
//! It runs syncs and re-fetches on request. A sync is a [`SyncJob`] done one step at a time
//! (the start, each mailbox's changes, each download batch): commands that arrive meanwhile
//! (a replay of the user's changes, a re-fetch of the open message) run between two steps,
//! so even an initial sync of a large account never holds them up for more than one step. Once told to watch, it also polls every mailbox
//! on an interval and runs a second task that keeps an IDLE connection on INBOX and asks the
//! actor to sync INBOX whenever the server reports a change. A POP3 account has no worker
//! connection and no IDLE: each sync is one POP3 session ([`crate::pop`]), and watching only
//! polls.

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::EngineSettings;
use crate::error::Error;
use crate::operations::now_millis;
use crate::outbox;
use crate::pop;
use crate::replay;
use crate::store_handle::StoreHandle;
use crate::sync;
use hermod_core::{MailboxId, MessageId};
use hermod_imap::MailboxInfo;
use hermod_imap::{IdleOutcome, ImapSession, SearchKey};
use hermod_protocol::{ConnectionState, DownloadOptions, EngineEvent};
use hermod_store::MessageLocation;
use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

/// Requests to an account actor.
pub(crate) enum Command {
    /// Sync every mailbox and report the outcome.
    Sync {
        reply: oneshot::Sender<Result<(), Error>>,
    },
    /// The IDLE connection saw a change in INBOX.
    SyncInbox,
    /// A local change was queued: replay the queue now if the server is reachable (else the
    /// next sync does).
    Replay,
    /// Start IDLE and interval polling.
    Watch,
    /// Download a stored message again whose blob is missing.
    Refetch {
        message: MessageId,
        location: MessageLocation,
        reply: oneshot::Sender<Result<Vec<u8>, Error>>,
    },
    /// Download the body of a message stored by its header only (it is being read).
    FetchBody {
        message: MessageId,
        location: MessageLocation,
        reply: oneshot::Sender<Result<Vec<u8>, Error>>,
    },
    /// Download a message of a POP3 account by hand (one too large to download by itself),
    /// in the actor so that no poll holds the maildrop meanwhile.
    DownloadByHand {
        message: MessageId,
        control: crate::import::TransferControl,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    /// Sync one mailbox by its name, also one the download options leave out.
    SyncMailbox {
        name: String,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    /// Search the mailboxes (id and name) on the server; reply with the stored messages found.
    ServerSearch {
        mailboxes: Vec<(MailboxId, String)>,
        keys: Vec<SearchKey>,
        reply: oneshot::Sender<Result<Vec<MessageId>, Error>>,
    },
}

/// The engine's end of a running actor. Dropping it ends the actor after its current work.
pub(crate) struct ActorHandle {
    pub(crate) commands: mpsc::Sender<Command>,
    /// The last connection state the actor reported ([`ActorContext::connection`]).
    pub(crate) connection: Arc<std::sync::Mutex<Option<ConnectionState>>>,
    pub(crate) task: JoinHandle<()>,
}

/// What an actor shares with the engine.
pub(crate) struct ActorContext<C: Connector> {
    pub(crate) account: AccountConfig,
    pub(crate) connector: Arc<C>,
    pub(crate) store: StoreHandle,
    pub(crate) events: broadcast::Sender<EngineEvent>,
    pub(crate) settings: EngineSettings,
    /// The last connection state reported, shared with the IDLE task.
    pub(crate) connection: Arc<std::sync::Mutex<Option<ConnectionState>>>,
    /// Ends the IDLE task's pause before reconnecting: the user asked to sync now.
    pub(crate) retry_now: Arc<tokio::sync::Notify>,
    /// The mail rules, run on new mail before it is announced.
    pub(crate) rules: Arc<crate::rules::RuleBook>,
    /// The download options, read when a sync starts.
    pub(crate) downloads: Arc<crate::download::DownloadBook>,
}

impl<C: Connector> Clone for ActorContext<C> {
    fn clone(&self) -> Self {
        Self {
            account: self.account.clone(),
            connector: Arc::clone(&self.connector),
            store: self.store.clone(),
            events: self.events.clone(),
            settings: self.settings,
            connection: Arc::clone(&self.connection),
            retry_now: Arc::clone(&self.retry_now),
            rules: Arc::clone(&self.rules),
            downloads: Arc::clone(&self.downloads),
        }
    }
}

impl<C: Connector> ActorContext<C> {
    pub(crate) fn emit(&self, event: EngineEvent) {
        // No subscriber is fine: nobody is listening.
        let _ = self.events.send(event);
    }

    /// Reports a mailbox sync: `MailboxSynced`, then `NewMail` if there is news.
    fn announce(&self, mailbox: &str, synced: sync::Synced) {
        let account = self.account_name();
        self.emit(EngineEvent::MailboxSynced {
            account: account.clone(),
            mailbox: mailbox.to_owned(),
            counts: synced.counts,
        });
        if !synced.news.is_empty() {
            self.emit(EngineEvent::NewMail {
                account,
                mailbox: mailbox.to_owned(),
                messages: synced.news,
            });
        }
    }

    /// Handles the new mail of a mailbox sync: the rules run on it, the sync is recorded (the
    /// mail is no longer new), then it is announced; see [`sync::Synced`]. True if the rules
    /// queued changes.
    async fn conclude(&self, mailbox: &str, synced: sync::Synced) -> Result<bool, Error> {
        let (synced, queued) = crate::rules::on_arrival(self, synced).await;
        synced.record(&self.store, &self.account.id).await?;
        self.announce(mailbox, synced);
        Ok(queued)
    }

    fn account_name(&self) -> String {
        self.account.id.to_string()
    }

    /// Reports the connection state if it changed (or a retry is announced).
    pub(crate) fn set_connection(&self, state: ConnectionState, retry: Option<Duration>) {
        let changed = {
            let mut current = self
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = *current != Some(state);
            *current = Some(state);
            changed
        };
        if changed || retry.is_some() {
            self.emit(EngineEvent::ConnectionChanged {
                account: self.account_name(),
                state,
                retry_seconds: retry.map(|retry| retry.as_secs()),
            });
        }
    }

    /// The state a failed connection leaves the account in.
    fn failed_state(error: &Error) -> ConnectionState {
        if error.is_authentication_failure() {
            ConnectionState::AuthFailed
        } else {
            ConnectionState::Offline
        }
    }
}

/// The pause before reconnecting after `failures` failures in a row: the first delay doubled
/// each time up to the maximum, then a random part of up to half of it taken off (so accounts
/// and clients do not retry in lockstep).
pub(crate) fn backoff(settings: &EngineSettings, failures: u32) -> Duration {
    let factor = 1_u32.checked_shl(failures).unwrap_or(u32::MAX);
    let full = settings
        .reconnect_delay
        .saturating_mul(factor)
        .min(settings.max_reconnect_delay);
    let random = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), failures);
    let fraction = f64::from(u16::try_from(random % 1_000).unwrap_or(0)) / 1_000.0;
    full.saturating_sub((full / 2).mul_f64(fraction))
}

pub(crate) fn spawn<C: Connector>(context: ActorContext<C>) -> ActorHandle {
    let (commands, receiver) = mpsc::channel(16);
    let connection = Arc::clone(&context.connection);
    let actor = AccountActor {
        context,
        session: None,
        watching: false,
        wake_at: None,
        idle_task: None,
        commands: commands.downgrade(),
        job: None,
        next_job: None,
    };
    ActorHandle {
        commands,
        connection,
        task: tokio::spawn(actor.run(receiver)),
    }
}

struct AccountActor<C: Connector> {
    context: ActorContext<C>,
    /// The worker connection, opened on first use and dropped after an IMAP error.
    session: Option<C::Session>,
    /// Polling on the interval (set by [`Command::Watch`]).
    watching: bool,
    /// When held changes or outgoing mail become due: the queue is replayed then.
    wake_at: Option<tokio::time::Instant>,
    /// Set once watching an IMAP account.
    idle_task: Option<JoinHandle<()>>,
    /// Handed to the IDLE task; weak, so the actor ends when the engine drops its handle.
    commands: mpsc::WeakSender<Command>,
    /// The sync in progress, advanced one step whenever no command waits.
    job: Option<SyncJob>,
    /// A sync asked for while one was running: it starts when that one ends.
    next_job: Option<SyncJob>,
}

/// What a sync is asked to cover.
enum Wanted {
    /// Every mailbox the download options sync.
    All,
    /// One mailbox by its name (INBOX after IDLE news, a folder opened), synced even if the
    /// options leave it out.
    Named(String),
}

/// A sync of the account (or of some mailboxes), and who waits for its outcome.
struct SyncJob {
    /// Every mailbox the download options sync, besides [`SyncJob::named`].
    all: bool,
    named: BTreeSet<String>,
    replies: Vec<oneshot::Sender<Result<(), Error>>>,
    stage: Stage,
    /// Something left the store: unreferenced blobs are collected at the end.
    storage_shrunk: bool,
    /// The download options as the sync started: a change takes effect with the next sync.
    options: DownloadOptions,
}

impl SyncJob {
    fn new() -> Self {
        Self {
            all: false,
            named: BTreeSet::new(),
            replies: Vec::new(),
            stage: Stage::Start,
            storage_shrunk: false,
            options: DownloadOptions::default(),
        }
    }

    /// Takes in a request: a full sync covers the named ones it syncs anyway.
    fn merge(&mut self, wanted: Wanted, reply: Option<oneshot::Sender<Result<(), Error>>>) {
        match wanted {
            Wanted::All => self.all = true,
            Wanted::Named(name) => {
                self.named.insert(name);
            }
        }
        self.replies.extend(reply);
    }

    /// Whether the job syncs `mailbox`.
    fn wants(&self, mailbox: &MailboxInfo) -> bool {
        let is_inbox = mailbox.name.eq_ignore_ascii_case("INBOX");
        (self.all && self.options.syncs(&mailbox.name))
            || self.named.contains(&mailbox.name)
            || (is_inbox
                && self
                    .named
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case("INBOX")))
    }
}

/// Where a [`SyncJob`] stands.
enum Stage {
    /// Send the outbox, replay the queue, list the mailboxes.
    Start,
    /// Open the next mailbox (INBOX first).
    Next(VecDeque<MailboxInfo>),
    /// Download the next batch of the open mailbox.
    Download {
        current: Box<sync::MailboxSync>,
        rest: VecDeque<MailboxInfo>,
    },
}

impl<C: Connector> AccountActor<C> {
    async fn run(mut self, mut commands: mpsc::Receiver<Command>) {
        let mut poll = tokio::time::interval(self.context.settings.poll_interval);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            // Commands first; a sync step only when none waits.
            tokio::select! {
                biased;
                command = commands.recv() => match command {
                    Some(command) => {
                        self.handle(command).await;
                        self.session_used_elsewhere();
                    }
                    None => break,
                },
                () = sleep_until(self.wake_at), if self.wake_at.is_some() => {
                    self.wake_at = None;
                    self.replay().await;
                    self.session_used_elsewhere();
                }
                _ = poll.tick(), if self.watching && self.job.is_none() => {
                    // Failures are reported as events; the next tick retries.
                    self.request_sync(Wanted::All, None);
                }
                () = std::future::ready(()), if self.job.is_some() => self.step().await,
            }
        }
        if let Some(idle_task) = self.idle_task.take() {
            idle_task.abort();
        }
        if let Some(session) = self.session.take() {
            // The connection goes away either way.
            let _ = session.logout().await;
        }
    }

    async fn handle(&mut self, command: Command) {
        match command {
            Command::Sync { reply } => {
                // Asked for by the user: the IDLE connection tries again now, too.
                self.context.retry_now.notify_waiters();
                self.request_sync(Wanted::All, Some(reply));
            }
            Command::SyncInbox => self.request_sync(Wanted::Named("INBOX".to_owned()), None),
            Command::SyncMailbox { name, reply } => {
                self.request_sync(Wanted::Named(name), Some(reply));
            }
            Command::Replay => self.replay().await,
            Command::Watch => self.start_watching(),
            Command::Refetch {
                message,
                location,
                reply,
            } => {
                let result = self.refetch(message, location).await;
                let _ = reply.send(result);
            }
            Command::FetchBody {
                message,
                location,
                reply,
            } => {
                let result = self.fetch_body(message, location).await;
                let _ = reply.send(result);
            }
            Command::ServerSearch {
                mailboxes,
                keys,
                reply,
            } => {
                let result = self.server_search(&mailboxes, &keys).await;
                let _ = reply.send(result);
            }
            Command::DownloadByHand {
                message,
                control,
                reply,
            } => {
                let result = pop::download_by_hand(&self.context, message, &control).await;
                let _ = reply.send(result);
            }
        }
    }

    fn start_watching(&mut self) {
        self.watching = true;
        if self.idle_task.is_none() && self.context.account.pop3().is_none() {
            let task = watch_inbox(self.context.clone(), self.commands.clone());
            self.idle_task = Some(tokio::spawn(task));
        }
    }

    /// Starts a sync of what is `wanted`, or, while one runs, one after it. `reply` gets the
    /// outcome.
    fn request_sync(&mut self, wanted: Wanted, reply: Option<oneshot::Sender<Result<(), Error>>>) {
        if self.job.is_none() {
            let mut job = SyncJob::new();
            job.merge(wanted, reply);
            self.context.emit(EngineEvent::SyncStarted {
                account: self.context.account_name(),
            });
            self.job = Some(job);
        } else {
            self.next_job
                .get_or_insert_with(SyncJob::new)
                .merge(wanted, reply);
        }
    }

    /// A command used the worker connection: the mailbox being downloaded is opened again.
    fn session_used_elsewhere(&mut self) {
        if let Some(SyncJob {
            stage: Stage::Download { current, .. },
            ..
        }) = &mut self.job
        {
            current.session_used_elsewhere();
        }
    }

    /// Advances the running sync by one step; ends it when done or failed.
    async fn step(&mut self) {
        let Some(mut job) = self.job.take() else {
            return;
        };
        match self.advance(&mut job).await {
            Ok(true) => self.job = Some(job),
            Ok(false) => self.end_sync(job, Ok(())).await,
            Err(error) => self.end_sync(job, Err(error)).await,
        }
    }

    /// One step of `job`; false once it is done.
    async fn advance(&mut self, job: &mut SyncJob) -> Result<bool, Error> {
        let context = &self.context;
        match std::mem::replace(&mut job.stage, Stage::Start) {
            Stage::Start => {
                // A transient SMTP failure leaves the mail queued for the next try; IMAP goes on.
                let _ = outbox::send_outbox(context).await;
                if context.account.pop3().is_some() {
                    let synced = pop::poll(context).await?;
                    context.conclude("INBOX", synced).await?;
                    return Ok(false);
                }
                job.stage = Stage::Next(self.start_imap_sync(job).await?);
                Ok(true)
            }
            Stage::Next(mut rest) => {
                let Some(mailbox) = rest.pop_front() else {
                    if job.storage_shrunk {
                        sync::collect_unreferenced_blobs(&context.store).await?;
                    }
                    return Ok(false);
                };
                let session = ensure_session(&mut self.session, context).await?;
                let plan = sync::DownloadPlan {
                    policy: job.options.policy(&mailbox.name),
                    limit: context.settings.download_limits.imap(),
                };
                let current = sync::begin_mailbox(
                    session,
                    &context.store,
                    &context.account.id,
                    &mailbox,
                    plan,
                )
                .await?;
                job.stage = Stage::Download {
                    current: Box::new(current),
                    rest,
                };
                Ok(true)
            }
            Stage::Download { current, rest } => {
                self.download_step(job, current, rest).await?;
                Ok(true)
            }
        }
    }

    /// Downloads the next batch of the mailbox `current`, or concludes it once all are in.
    async fn download_step(
        &mut self,
        job: &mut SyncJob,
        mut current: Box<sync::MailboxSync>,
        rest: VecDeque<MailboxInfo>,
    ) -> Result<(), Error> {
        let context = &self.context;
        if current.is_downloaded() {
            let name = current.name().to_owned();
            let synced = sync::finish_mailbox(&context.store, *current).await?;
            job.storage_shrunk |= synced.counts.removed > 0 || synced.counts.reset;
            let queued = context.conclude(&name, synced).await?;
            if queued && let Some(commands) = self.commands.upgrade() {
                // Between the next steps: the rules' moves reach the server now.
                let _ = commands.try_send(Command::Replay);
            }
            job.stage = Stage::Next(rest);
        } else {
            let session = ensure_session(&mut self.session, context).await?;
            let renamed = sync::download_batch(session, &context.store, &mut current).await?;
            // The stand-ins of the bodies downloaded are left over.
            job.storage_shrunk |= !renamed.is_empty();
            context.rules.carry_over(&renamed);
            job.stage = Stage::Download { current, rest };
        }
        Ok(())
    }

    /// Replays the queued local changes and appends Sent copies, then lists the mailboxes to
    /// sync (INBOX first, so new mail shows up early). A full sync also forgets mailboxes
    /// deleted on the server and stores those the download options leave out (unsynced, but
    /// listed), and takes the download options as they are now.
    async fn start_imap_sync(&mut self, job: &mut SyncJob) -> Result<VecDeque<MailboxInfo>, Error> {
        let context = &self.context;
        job.options = context.downloads.of(&context.account.id);
        let session = live_session(&mut self.session, context).await?;
        replay::replay_queue(session, context).await?;
        outbox::append_sent_copies(session, context).await?;
        let listed = sync::selectable_mailboxes(session).await?;
        let listed =
            crate::folders::without_shadowed(&context.store, &context.account.id, listed).await?;
        if job.all {
            let removed =
                sync::remove_deleted_mailboxes(&context.store, &context.account.id, &listed)
                    .await?;
            job.storage_shrunk = removed > 0;
        }
        let (wanted, skipped): (Vec<_>, Vec<_>) =
            listed.into_iter().partition(|mailbox| job.wants(mailbox));
        if job.all {
            sync::note_mailboxes(&context.store, &context.account.id, &skipped).await?;
        }
        let is_inbox = |mailbox: &MailboxInfo| mailbox.name.eq_ignore_ascii_case("INBOX");
        let (inbox, others): (Vec<_>, Vec<_>) = wanted.into_iter().partition(is_inbox);
        Ok(inbox.into_iter().chain(others).collect())
    }

    /// Reports the outcome of `job` to its waiters and starts the sync asked for meanwhile.
    async fn end_sync(&mut self, job: SyncJob, result: Result<(), Error>) {
        let account = self.context.account_name();
        self.schedule_wakeup().await;
        self.context.emit(match &result {
            Ok(()) => EngineEvent::SyncFinished { account },
            Err(error) => EngineEvent::SyncFailed {
                account,
                error: error.to_string(),
            },
        });
        self.forget_broken_session(&result);
        let failure = result.as_ref().err().map(ToString::to_string);
        let mut replies = job.replies.into_iter();
        if let Some(first) = replies.next() {
            let _ = first.send(result);
        }
        for reply in replies {
            let _ = reply.send(
                failure
                    .clone()
                    .map_or(Ok(()), |error| Err(Error::SyncFailed(error))),
            );
        }
        if let Some(next) = self.next_job.take() {
            self.context.emit(EngineEvent::SyncStarted {
                account: self.context.account_name(),
            });
            self.job = Some(next);
        }
    }

    /// Sends the outbox if SMTP is reachable, then replays the queue if IMAP is connected or
    /// connectable; offline the changes stay queued and failures of single changes are
    /// reported as events, so there is nothing to return.
    /// A Sent copy filed here is downloaded by a sync right after, so the mail shows in Sent
    /// at once rather than at the next scheduled sync.
    async fn replay(&mut self) {
        let context = &self.context;
        let _ = outbox::send_outbox(context).await;
        if context.account.pop3().is_none() {
            let result = match live_session(&mut self.session, context).await {
                Ok(session) => match replay::replay_queue(session, context).await {
                    Ok(_) => outbox::append_sent_copies(session, context).await,
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            };
            self.forget_broken_session(&result);
            if matches!(result, Ok(true)) {
                self.request_sync(Wanted::All, None);
            }
        }
        self.schedule_wakeup().await;
    }

    /// Wakes up when the next held change or outgoing mail becomes due.
    async fn schedule_wakeup(&mut self) {
        let account = self.context.account.id.clone();
        let due = self
            .context
            .store
            .try_run(move |store| outbox::next_wakeup(store, &account))
            .await
            .ok()
            .flatten();
        self.wake_at = due.map(|due| {
            let wait = u64::try_from(due.saturating_sub(now_millis())).unwrap_or(0);
            tokio::time::Instant::now() + std::time::Duration::from_millis(wait)
        });
    }

    async fn refetch(
        &mut self,
        message: MessageId,
        location: MessageLocation,
    ) -> Result<Vec<u8>, Error> {
        let context = &self.context;
        if context.account.pop3().is_some() {
            // Stored durably; a damaged copy cannot be fetched again (the server may have
            // deleted it, and its POP3 number is not stable).
            return Err(Error::LocalMessageDamaged(message));
        }
        let result = match live_session(&mut self.session, context).await {
            Ok(session) => sync::refetch_message(session, &context.store, message, location).await,
            Err(error) => Err(error),
        };
        self.forget_broken_session(&result);
        result
    }

    async fn fetch_body(
        &mut self,
        message: MessageId,
        location: MessageLocation,
    ) -> Result<Vec<u8>, Error> {
        let context = &self.context;
        let result = match live_session(&mut self.session, context).await {
            Ok(session) => crate::bodies::fetch_body(session, context, message, location).await,
            Err(error) => Err(error),
        };
        self.forget_broken_session(&result);
        result
    }

    async fn server_search(
        &mut self,
        mailboxes: &[(MailboxId, String)],
        keys: &[SearchKey],
    ) -> Result<Vec<MessageId>, Error> {
        let context = &self.context;
        let result = match live_session(&mut self.session, context).await {
            Ok(session) => {
                crate::server_search::search_mailboxes(session, &context.store, mailboxes, keys)
                    .await
            }
            Err(error) => Err(error),
        };
        self.forget_broken_session(&result);
        result
    }

    /// After an IMAP error the connection state is unknown; reconnect next time.
    fn forget_broken_session<Value>(&mut self, result: &Result<Value, Error>) {
        if matches!(result, Err(Error::Imap(_))) {
            self.session = None;
        }
    }
}

/// The open session in `slot`, connecting first if there is none.
async fn ensure_session<'slot, C: Connector>(
    slot: &'slot mut Option<C::Session>,
    context: &ActorContext<C>,
) -> Result<&'slot mut C::Session, Error> {
    if let Some(session) = slot.take() {
        return Ok(slot.insert(session));
    }
    context.set_connection(ConnectionState::Connecting, None);
    match context.connector.connect(&context.account).await {
        Ok(session) => {
            context.set_connection(ConnectionState::Online, None);
            Ok(slot.insert(session))
        }
        Err(error) => {
            context.set_connection(ActorContext::<C>::failed_state(&error), None);
            Err(error)
        }
    }
}

/// The open session in `slot` if it still answers, else a new one: a connection that sat
/// unused may have died meanwhile (a network change, a laptop waking up, the server's idle
/// timeout), and a sync or replay must not fail on it once the network is back.
async fn live_session<'slot, C: Connector>(
    slot: &'slot mut Option<C::Session>,
    context: &ActorContext<C>,
) -> Result<&'slot mut C::Session, Error> {
    if let Some(session) = slot.as_mut()
        && !still_answers(session).await
    {
        *slot = None;
    }
    ensure_session(slot, context).await
}

/// How long a reused connection may take to answer NOOP. A half-open one (the peer vanished
/// without a word) would otherwise hold the actor until the response timeout or TCP keepalive
/// gives up, minutes; a live one answers NOOP at once.
const LIVENESS_TIMEOUT: Duration = Duration::from_secs(15);

/// Whether `session` answers NOOP within [`LIVENESS_TIMEOUT`].
async fn still_answers(session: &mut impl ImapSession) -> bool {
    matches!(
        tokio::time::timeout(LIVENESS_TIMEOUT, session.noop()).await,
        Ok(Ok(()))
    )
}

/// Keeps an IDLE connection on INBOX until the actor is gone; reconnects after failures.
/// The pause grows with each failure in a row (see [`backoff`]); refused credentials wait the
/// longest pause. A sync the user asks for ends the pause and starts the pauses over.
async fn watch_inbox<C: Connector>(context: ActorContext<C>, commands: mpsc::WeakSender<Command>) {
    let mut failures = 0;
    loop {
        let error = match idle_on_inbox(&context, &commands, &mut failures).await {
            Ok(()) => return,
            Err(error) => error,
        };
        context.emit(EngineEvent::IdleFailed {
            account: context.account_name(),
            error: error.to_string(),
        });
        let state = ActorContext::<C>::failed_state(&error);
        let delay = if state == ConnectionState::AuthFailed {
            context.settings.max_reconnect_delay
        } else {
            backoff(&context.settings, failures)
        };
        failures = failures.saturating_add(1);
        context.set_connection(state, Some(delay));
        if pause(delay, &context.retry_now).await {
            failures = 0;
        }
    }
}

/// Waits `delay`, or less if `retry_now` is notified meanwhile; true if it was.
async fn pause(delay: Duration, retry_now: &tokio::sync::Notify) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => false,
        () = retry_now.notified() => true,
    }
}

/// IDLEs on INBOX and forwards changes. Ok when IDLE is unsupported (polling covers INBOX
/// then) or the actor is gone; Err when the connection failed.
async fn idle_on_inbox<C: Connector>(
    context: &ActorContext<C>,
    commands: &mpsc::WeakSender<Command>,
    failures: &mut u32,
) -> Result<(), Error> {
    context.set_connection(ConnectionState::Connecting, None);
    let mut session = context.connector.connect(&context.account).await?;
    context.set_connection(ConnectionState::Online, None);
    *failures = 0;
    if !session.capabilities().supports_idle() {
        return Ok(());
    }
    session.examine("INBOX", None).await?;
    loop {
        if session.idle(context.settings.idle_timeout).await? == IdleOutcome::Changed {
            let Some(sender) = commands.upgrade() else {
                return Ok(());
            };
            if sender.send(Command::SyncInbox).await.is_err() {
                return Ok(());
            }
        }
    }
}

/// Sleeps until `deadline` (never returns without one; the select branch is off then).
async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_sync_asked_for_ends_the_pause_before_reconnecting() {
        let retry_now = Arc::new(tokio::sync::Notify::new());
        let waiting = tokio::spawn({
            let retry_now = Arc::clone(&retry_now);
            async move { pause(Duration::from_mins(10), &retry_now).await }
        });
        tokio::task::yield_now().await;
        retry_now.notify_waiters();
        assert!(waiting.await.unwrap(), "cut short");
        // Nobody asked: the whole pause.
        let started = tokio::time::Instant::now();
        assert!(!pause(Duration::from_secs(5), &retry_now).await);
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn a_half_open_connection_counts_as_dead_after_the_liveness_timeout() {
        let server = crate::fake::FakeServer::new(crate::fake::QRESYNC);
        let mut alive = server.session();
        assert!(still_answers(&mut alive).await);

        let mut half_open = server.session();
        server.silence_connections();
        let started = tokio::time::Instant::now();
        assert!(!still_answers(&mut half_open).await);
        assert_eq!(started.elapsed(), LIVENESS_TIMEOUT);
        assert!(still_answers(&mut server.session()).await, "new ones work");
    }

    #[test]
    fn reconnect_pauses_double_with_jitter_up_to_the_maximum() {
        let settings = EngineSettings {
            reconnect_delay: Duration::from_secs(4),
            max_reconnect_delay: Duration::from_secs(60),
            ..EngineSettings::default()
        };
        for (failures, full) in [(0, 4), (1, 8), (2, 16), (3, 32), (4, 60), (40, 60)] {
            let full = Duration::from_secs(full);
            for _ in 0..20 {
                let delay = backoff(&settings, failures);
                assert!(delay <= full && delay >= full / 2, "{failures}: {delay:?}");
            }
        }
        let spread: std::collections::HashSet<Duration> =
            (0..20).map(|_| backoff(&settings, 3)).collect();
        assert!(spread.len() > 1, "jittered");
    }
}
