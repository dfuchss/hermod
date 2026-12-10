//! DAV accounts: one actor per account (like the mail actors), so its syncs and changes never
//! overlap. It syncs the address books and the calendars the account has switched on, and
//! saves or deletes contacts and events on the server.

use crate::config::DavAccountConfig;
use crate::connector::Connector;
use crate::contacts::{self, DiscoveredBooks};
use crate::engine::EngineSettings;
use crate::error::Error;
use crate::store_handle::StoreHandle;
use hermod_core::collections::BackendError;
use hermod_core::contacts::ContactId;
use hermod_protocol::EngineEvent;
use hermod_store::{StoredAddressBook, StoredContact};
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
    /// Create (`contact` None) or update a contact on the server, then store it.
    SaveContact {
        book: StoredAddressBook,
        contact: Option<StoredContact>,
        vcard: String,
        reply: oneshot::Sender<Result<ContactId, Error>>,
    },
    /// Delete a contact on the server, then here.
    DeleteContact {
        book: StoredAddressBook,
        contact: StoredContact,
        reply: oneshot::Sender<Result<(), Error>>,
    },
}

/// The engine's end of a running DAV actor.
pub(crate) struct DavHandle {
    pub(crate) commands: mpsc::Sender<DavCommand>,
    pub(crate) task: JoinHandle<()>,
}

/// What a DAV actor shares with the engine.
pub(crate) struct DavContext<C: Connector> {
    pub(crate) account: DavAccountConfig,
    pub(crate) connector: Arc<C>,
    pub(crate) store: StoreHandle,
    pub(crate) events: broadcast::Sender<EngineEvent>,
    pub(crate) settings: EngineSettings,
}

impl<C: Connector> DavContext<C> {
    pub(crate) fn emit(&self, event: EngineEvent) {
        // No subscriber is fine: nobody is listening.
        let _ = self.events.send(event);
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
            DavCommand::Watch => self.watching = true,
            DavCommand::SaveContact {
                book,
                contact,
                vcard,
                reply,
            } => {
                let result = contacts::save(
                    &mut self.contacts,
                    &self.context,
                    &book,
                    contact.as_ref(),
                    &vcard,
                )
                .await;
                self.forget_backends_after(&result);
                let _ = reply.send(result);
            }
            DavCommand::DeleteContact {
                book,
                contact,
                reply,
            } => {
                let result =
                    contacts::delete(&mut self.contacts, &self.context, &book, &contact).await;
                self.forget_backends_after(&result);
                let _ = reply.send(result);
            }
        }
    }

    /// Syncs what the account has switched on and reports the outcome as events.
    async fn sync(&mut self) -> Result<(), Error> {
        let account = self.context.account_name();
        // Discovery again: collections may have come or gone.
        self.contacts = None;
        let mut result = Ok(());
        if self.context.account.contacts {
            result = contacts::sync_address_books(&mut self.contacts, &self.context).await;
        }
        self.context.emit(match &result {
            Ok(()) => EngineEvent::DavSyncFinished { account },
            Err(error) => EngineEvent::DavSyncFailed {
                account,
                error: error.to_string(),
            },
        });
        self.forget_backends_after(&result);
        result
    }

    /// After a network or server failure the backends' state is unknown; start afresh.
    fn forget_backends_after<Value>(&mut self, result: &Result<Value, Error>) {
        if matches!(result, Err(Error::Backend(error)) if *error != BackendError::Conflict) {
            self.contacts = None;
        }
    }
}
