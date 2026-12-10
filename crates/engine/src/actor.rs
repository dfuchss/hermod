//! The per-account actor: one tokio task owning the account's worker connection.
//!
//! It runs syncs and re-fetches on request. Once told to watch, it also polls every mailbox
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
use hermod_core::MessageId;
use hermod_imap::{IdleOutcome, ImapSession};
use hermod_protocol::{ConnectionState, EngineEvent};
use hermod_store::MessageLocation;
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
}

/// The engine's end of a running actor. Dropping it ends the actor after its current work.
pub(crate) struct ActorHandle {
    pub(crate) commands: mpsc::Sender<Command>,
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
    let actor = AccountActor {
        context,
        session: None,
        watching: false,
        wake_at: None,
        idle_task: None,
        commands: commands.downgrade(),
    };
    ActorHandle {
        commands,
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
}

impl<C: Connector> AccountActor<C> {
    async fn run(mut self, mut commands: mpsc::Receiver<Command>) {
        let mut poll = tokio::time::interval(self.context.settings.poll_interval);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => self.handle(command).await,
                    None => break,
                },
                _ = poll.tick(), if self.watching => {
                    // Failures are reported as events; the next tick retries.
                    let _ = self.sync(false).await;
                }
                () = sleep_until(self.wake_at), if self.wake_at.is_some() => {
                    self.wake_at = None;
                    self.replay().await;
                }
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
                let _ = reply.send(self.sync(false).await);
            }
            Command::SyncInbox => {
                let _ = self.sync(true).await;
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
        }
    }

    fn start_watching(&mut self) {
        self.watching = true;
        if self.idle_task.is_none() && self.context.account.pop3().is_none() {
            let task = watch_inbox(self.context.clone(), self.commands.clone());
            self.idle_task = Some(tokio::spawn(task));
        }
    }

    /// Syncs every mailbox (or INBOX only) and reports progress as events.
    async fn sync(&mut self, inbox_only: bool) -> Result<(), Error> {
        let account = self.context.account_name();
        self.context.emit(EngineEvent::SyncStarted {
            account: account.clone(),
        });
        let result = self.sync_mailboxes(inbox_only).await;
        self.schedule_wakeup().await;
        self.context.emit(match &result {
            Ok(()) => EngineEvent::SyncFinished { account },
            Err(error) => EngineEvent::SyncFailed {
                account,
                error: error.to_string(),
            },
        });
        self.forget_broken_session(&result);
        result
    }

    /// Sends the outbox (SMTP needs no IMAP connection) and replays the queued local changes
    /// first. A full sync (not `inbox_only`) also forgets
    /// mailboxes deleted on the server and, if anything left the store, deletes the blobs
    /// nobody references any more.
    async fn sync_mailboxes(&mut self, inbox_only: bool) -> Result<(), Error> {
        let context = &self.context;
        // A transient SMTP failure leaves the mail queued for the next try; IMAP goes on.
        let _ = outbox::send_outbox(context).await;
        if context.account.pop3().is_some() {
            let synced = pop::poll(context).await?;
            context.announce("INBOX", synced);
            return Ok(());
        }
        let session = ensure_session(&mut self.session, context).await?;
        replay::replay_queue(session, context).await?;
        outbox::append_sent_copies(session, context).await?;
        let listed = sync::selectable_mailboxes(session).await?;
        let mut storage_shrunk = false;
        if !inbox_only {
            let removed =
                sync::remove_deleted_mailboxes(&context.store, &context.account.id, &listed)
                    .await?;
            storage_shrunk = removed > 0;
        }
        for mailbox in listed {
            if inbox_only && !mailbox.name.eq_ignore_ascii_case("INBOX") {
                continue;
            }
            let synced =
                sync::sync_mailbox(session, &context.store, &context.account.id, &mailbox).await?;
            storage_shrunk |= synced.counts.removed > 0 || synced.counts.reset;
            context.announce(&mailbox.name, synced);
        }
        if storage_shrunk {
            sync::collect_unreferenced_blobs(&context.store).await?;
        }
        Ok(())
    }

    /// Sends the outbox if SMTP is reachable, then replays the queue if IMAP is connected or
    /// connectable; offline the changes stay queued and failures of single changes are
    /// reported as events, so there is nothing to return.
    async fn replay(&mut self) {
        let context = &self.context;
        let _ = outbox::send_outbox(context).await;
        if context.account.pop3().is_none() {
            let result = match ensure_session(&mut self.session, context).await {
                Ok(session) => match replay::replay_queue(session, context).await {
                    Ok(_) => outbox::append_sent_copies(session, context).await,
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            };
            self.forget_broken_session(&result);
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
        let result = match ensure_session(&mut self.session, context).await {
            Ok(session) => sync::refetch_message(session, &context.store, message, location).await,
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
