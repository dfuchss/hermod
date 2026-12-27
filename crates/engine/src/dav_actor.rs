//! DAV accounts: one actor per account (like the mail actors), so its syncs and changes never
//! overlap. It replays the waiting changes to contacts and events, syncs the address books
//! and the calendars the account has switched on, and answers invitations.

use crate::calendar::{self, DiscoveredCalendars, Respond};
use crate::collection_sync::ends_the_sync;
use crate::config::{DavAccountConfig, DavCollections};
use crate::connector::Connector;
use crate::contacts::{self, DiscoveredBooks};
use crate::dav_collections::SwitchedOff;
use crate::dav_replay::{self, Backends, Replayed};
use crate::engine::EngineSettings;
use crate::error::Error;
use crate::store_handle::StoreHandle;
use hermod_core::AccountId;
use hermod_core::collections::BackendError;
use hermod_protocol::EngineEvent;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

/// Requests to a DAV actor.
pub(crate) enum DavCommand {
    Sync {
        reply: oneshot::Sender<Result<(), Error>>,
    },
    /// Sync on the poll interval from now on.
    Watch,
    /// Replay the waiting changes to contacts and events; the reply (if asked for) says how
    /// many reached the server.
    Replay {
        reply: Option<oneshot::Sender<Result<u32, Error>>>,
    },
    /// Take the user's choices of address books and calendars from now on. A collection
    /// switched off loses its local data, unless changes to it still wait after a replay.
    Collections {
        choices: DavCollections,
        switched_off: Option<SwitchedOff>,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    /// Answer an invitation through the calendar backend; the reply is the iTIP reply still
    /// to mail, if the backend left that to the caller.
    Respond {
        respond: Box<Respond>,
        reply: oneshot::Sender<Result<Option<String>, Error>>,
    },
}

/// The engine's end of a running DAV actor.
pub(crate) struct DavHandle {
    pub(crate) commands: mpsc::Sender<DavCommand>,
    pub(crate) task: JoinHandle<()>,
}

/// A redirect of discovery the user has not decided about: where the account pointed when it
/// was reported (the URL it synced) and the address it led to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingRedirect {
    pub(crate) synced: String,
    pub(crate) to: String,
}

/// The pending redirects by DAV account, shared by the engine and the actors.
pub(crate) type Redirects =
    Arc<std::sync::Mutex<std::collections::HashMap<AccountId, PendingRedirect>>>;

/// What a DAV actor shares with the engine.
pub(crate) struct DavContext<C: Connector> {
    pub(crate) account: DavAccountConfig,
    pub(crate) connector: Arc<C>,
    pub(crate) store: StoreHandle,
    pub(crate) events: broadcast::Sender<EngineEvent>,
    pub(crate) settings: EngineSettings,
    /// See [`crate::engine::Engine`]'s `dav_redirects`.
    pub(crate) redirects: Redirects,
}

impl<C: Connector> DavContext<C> {
    pub(crate) fn emit(&self, event: EngineEvent) {
        // No subscriber is fine: nobody is listening.
        let _ = self.events.send(event);
    }

    /// Remembers (or, with None, forgets) the address the account's discovery was redirected
    /// to.
    fn set_redirect(&self, to: Option<&str>) {
        let mut redirects = self
            .redirects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match to {
            Some(to) => redirects.insert(
                self.account.id.clone(),
                PendingRedirect {
                    synced: crate::normalized_url(&self.account.url),
                    to: to.to_owned(),
                },
            ),
            None => redirects.remove(&self.account.id),
        };
    }

    pub(crate) fn account_name(&self) -> String {
        self.account.id.to_string()
    }

    /// Reports one address book or calendar that failed while the others go on.
    pub(crate) fn collection_failed(&self, name: &str, error: &Error) {
        self.emit(EngineEvent::CollectionSyncFailed {
            account: self.account_name(),
            collection: name.to_owned(),
            error: error.to_string(),
        });
    }
}

pub(crate) fn spawn<C: Connector>(context: DavContext<C>) -> DavHandle {
    let (commands, receiver) = mpsc::channel(16);
    let actor = DavActor {
        context,
        contacts: None,
        calendars: None,
        watching: false,
    };
    DavHandle {
        commands,
        task: tokio::spawn(actor.run(receiver)),
    }
}

struct DavActor<C: Connector> {
    context: DavContext<C>,
    /// Kept between commands (its HTTP connections and the discovered URL); dropped after an
    /// error.
    contacts: Option<DiscoveredBooks<C::Contacts>>,
    calendars: Option<DiscoveredCalendars<C::Calendars>>,
    watching: bool,
}

impl<C: Connector> DavActor<C> {
    async fn run(mut self, mut commands: mpsc::Receiver<DavCommand>) {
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
                    let _ = self.sync().await;
                }
            }
        }
    }

    async fn handle(&mut self, command: DavCommand) {
        match command {
            DavCommand::Sync { reply } => {
                let _ = reply.send(self.sync().await);
            }
            DavCommand::Watch => {
                self.watching = true;
                // Changes made offline go out as soon as the account is watched.
                let _ = self.replay().await;
            }
            DavCommand::Replay { reply } => {
                let result = self.replay().await.and_then(Replayed::into_result);
                if let Some(reply) = reply {
                    let _ = reply.send(result);
                }
            }
            DavCommand::Collections {
                choices,
                switched_off,
                reply,
            } => {
                let _ = reply.send(self.switch_collections(choices, switched_off).await);
            }
            DavCommand::Respond { respond, reply } => {
                let result = calendar::respond(&mut self.calendars, &self.context, *respond).await;
                self.forget_backends_after(&result);
                let _ = reply.send(result);
            }
        }
    }

    /// Replays the waiting changes (see `dav_replay.rs`).
    async fn replay(&mut self) -> Result<Replayed, Error> {
        let result = dav_replay::replay(Backends {
            contacts: &mut self.contacts,
            calendars: &mut self.calendars,
            context: &self.context,
        })
        .await;
        self.forget_backends_after(&result);
        result
    }

    /// Takes the user's choices; a collection switched off goes from the store with its items,
    /// but only once none of its changes waits: the waiting changes are replayed first, and if
    /// some still wait (offline, refused, in conflict), nothing changes.
    async fn switch_collections(
        &mut self,
        choices: DavCollections,
        switched_off: Option<SwitchedOff>,
    ) -> Result<(), Error> {
        if let Some(off) = switched_off {
            // Offline, the check below refuses; a failure is reported by it.
            let _ = self.replay().await;
            let account = self.context.account.id.clone();
            self.context
                .store
                .try_run(move |store| {
                    crate::dav_collections::remove_unless_changed(store, &account, &off)
                })
                .await?;
        }
        self.context.account.collections = choices;
        Ok(())
    }

    /// Syncs what the account has switched on and reports the outcome as events.
    async fn sync(&mut self) -> Result<(), Error> {
        let account = self.context.account_name();
        // Discovery again: collections may have come or gone.
        self.contacts = None;
        self.calendars = None;
        // Changes made here go first, so the sync brings back what the server made of them;
        // offline, the sync would fail the same way. A change the server failed on does not
        // stop the sync, which leaves its item alone; it is reported unless the sync failed.
        let result = match self.replay().await {
            Ok(replayed) => {
                let synced = self.sync_collections().await;
                synced.and_then(|()| replayed.into_result().map(drop))
            }
            Err(error) => Err(error),
        };
        match &result {
            Ok(()) => self.context.set_redirect(None),
            Err(Error::Backend(BackendError::Redirected { to, .. })) => {
                self.context.set_redirect(Some(to));
            }
            Err(_) => {}
        }
        self.context.emit(match &result {
            Ok(()) => EngineEvent::DavSyncFinished { account },
            Err(Error::Backend(BackendError::Redirected { from, to })) => {
                EngineEvent::DavRedirected {
                    account,
                    from: from.clone(),
                    to: to.clone(),
                }
            }
            Err(error) => EngineEvent::DavSyncFailed {
                account,
                error: error.to_string(),
            },
        });
        self.forget_backends_after(&result);
        result
    }

    /// Syncs the address books and calendars the account has switched on.
    async fn sync_collections(&mut self) -> Result<(), Error> {
        let mut result = Ok(());
        if self.context.account.contacts {
            result = contacts::sync_address_books(&mut self.contacts, &self.context).await;
        }
        // The calendars are synced after failed address books too, unless the failure ends the
        // sync (a rejected password, an untrusted certificate).
        if self.context.account.calendars && !result.as_ref().is_err_and(ends_the_sync) {
            let calendars = calendar::sync_calendars(&mut self.calendars, &self.context).await;
            // The first failure is reported.
            result = result.and(calendars);
        }
        result
    }

    /// After a network or server failure the backends' state is unknown; start afresh.
    fn forget_backends_after<Value>(&mut self, result: &Result<Value, Error>) {
        if matches!(result, Err(Error::Backend(error)) if *error != BackendError::Conflict) {
            self.contacts = None;
            self.calendars = None;
        }
    }
}
