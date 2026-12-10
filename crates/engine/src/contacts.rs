//! Contacts accounts: one actor per account (like the mail actors, so its syncs and changes
//! never overlap) that syncs the address books into the store and saves or deletes contacts on
//! the server, guarded by the stored version.
//!
//! A sync asks the backend for the changes since the stored token (or for everything); a
//! token the server no longer accepts starts over without one. Changed items whose stored
//! version differs are fetched in batches, each batch stored in one transaction; the token is
//! stored last, so an interrupted sync repeats its work instead of missing changes. Items that
//! are no readable vCard are stored without fields (not suggested) and counted as skipped.

use crate::config::ContactsAccountConfig;
use crate::connector::Connector;
use crate::engine::EngineSettings;
use crate::error::Error;
use crate::store_handle::StoreHandle;
use crate::vcard;
use hermod_core::collections::{BackendError, Changes, CollectionBackend, ItemVersion, RemoteItem};
use hermod_core::contacts::{AddressBookId, ContactId, ContactsBackend, RemoteAddressBook};
use hermod_protocol::{ContactCounts, EngineEvent};
use hermod_store::{ContactChanges, NewContact, StoredAddressBook, StoredContact};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

/// Items fetched and stored per step.
const FETCH_BATCH: usize = 100;

/// Requests to a contacts actor.
pub(crate) enum ContactsCommand {
    Sync {
        reply: oneshot::Sender<Result<(), Error>>,
    },
    /// Sync on the poll interval from now on.
    Watch,
    /// Create (`contact` None) or update a contact on the server, then store it.
    Save {
        book: StoredAddressBook,
        contact: Option<StoredContact>,
        vcard: String,
        reply: oneshot::Sender<Result<ContactId, Error>>,
    },
    /// Delete a contact on the server, then here.
    Delete {
        book: StoredAddressBook,
        contact: StoredContact,
        reply: oneshot::Sender<Result<(), Error>>,
    },
}

/// The engine's end of a running contacts actor.
pub(crate) struct ContactsHandle {
    pub(crate) commands: mpsc::Sender<ContactsCommand>,
    pub(crate) task: JoinHandle<()>,
}

/// What a contacts actor shares with the engine.
pub(crate) struct ContactsContext<C: Connector> {
    pub(crate) account: ContactsAccountConfig,
    pub(crate) connector: Arc<C>,
    pub(crate) store: StoreHandle,
    pub(crate) events: broadcast::Sender<EngineEvent>,
    pub(crate) settings: EngineSettings,
}

impl<C: Connector> ContactsContext<C> {
    fn emit(&self, event: EngineEvent) {
        // No subscriber is fine: nobody is listening.
        let _ = self.events.send(event);
    }

    fn account_name(&self) -> String {
        self.account.id.to_string()
    }
}

pub(crate) fn spawn<C: Connector>(context: ContactsContext<C>) -> ContactsHandle {
    let (commands, receiver) = mpsc::channel(16);
    let actor = ContactsActor {
        context,
        backend: None,
        watching: false,
    };
    ContactsHandle {
        commands,
        task: tokio::spawn(actor.run(receiver)),
    }
}

struct ContactsActor<C: Connector> {
    context: ContactsContext<C>,
    /// Kept between commands (its HTTP connections and the discovered URL); dropped after an
    /// error.
    backend: Option<Discovered<C::Contacts>>,
    watching: bool,
}

/// A backend and the address books it found.
struct Discovered<Backend> {
    backend: Backend,
    books: Vec<RemoteAddressBook>,
}

impl<C: Connector> ContactsActor<C> {
    async fn run(mut self, mut commands: mpsc::Receiver<ContactsCommand>) {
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

    async fn handle(&mut self, command: ContactsCommand) {
        match command {
            ContactsCommand::Sync { reply } => {
                let _ = reply.send(self.sync().await);
            }
            ContactsCommand::Watch => self.watching = true,
            ContactsCommand::Save {
                book,
                contact,
                vcard,
                reply,
            } => {
                let result = self.save(&book, contact.as_ref(), &vcard).await;
                self.forget_backend_after(&result);
                let _ = reply.send(result);
            }
            ContactsCommand::Delete {
                book,
                contact,
                reply,
            } => {
                let result = self.delete(&book, &contact).await;
                self.forget_backend_after(&result);
                let _ = reply.send(result);
            }
        }
    }

    /// Syncs every address book and reports the outcome as events.
    async fn sync(&mut self) -> Result<(), Error> {
        let account = self.context.account_name();
        // Discovery again: address books may have come or gone.
        self.backend = None;
        let result = self.sync_books().await;
        self.context.emit(match &result {
            Ok(()) => EngineEvent::ContactsSyncFinished { account },
            Err(error) => EngineEvent::ContactsSyncFailed {
                account,
                error: error.to_string(),
            },
        });
        self.forget_backend_after(&result);
        result
    }

    async fn sync_books(&mut self) -> Result<(), Error> {
        let context = &self.context;
        let discovered = discovered(&mut self.backend, context).await?;
        let account = context.account.id.clone();
        let listed: Vec<String> = discovered
            .books
            .iter()
            .map(|book| book.id.clone())
            .collect();
        let books = discovered.books.clone();
        context
            .store
            .run(move |store| store.remove_address_books_except(&account, &listed))
            .await?;
        let mut failures = Failures::default();
        for book in books {
            let name = book.display_name.clone().unwrap_or_else(|| book.id.clone());
            match sync_listed_book(&mut discovered.backend, context, &book).await {
                Ok(counts) => context.emit(EngineEvent::ContactsSynced {
                    account: context.account_name(),
                    address_book: name,
                    counts,
                }),
                // The other address books are synced all the same; this one is tried again
                // next time.
                Err(error) if !ends_the_sync(&error) => {
                    context.emit(EngineEvent::CollectionSyncFailed {
                        account: context.account_name(),
                        collection: name.clone(),
                        error: error.to_string(),
                    });
                    failures.add(name, error);
                }
                Err(error) => return Err(error),
            }
        }
        failures.into_result()
    }

    async fn save(
        &mut self,
        book: &StoredAddressBook,
        contact: Option<&StoredContact>,
        vcard: &str,
    ) -> Result<ContactId, Error> {
        let fields = vcard::fields(vcard)
            .ok_or_else(|| Error::InvalidContact("the contact is no valid vCard".to_owned()))?;
        let backend = &mut discovered(&mut self.backend, &self.context).await?.backend;
        let saved = if let Some(contact) = contact {
            let item = ItemVersion {
                id: contact.remote_id.clone(),
                version: contact.version.clone(),
            };
            backend.update(&book.remote_id, &item, vcard).await?
        } else {
            let uid = vcard::uid(vcard).ok_or_else(|| {
                Error::InvalidContact("a new contact needs a UID in its vCard".to_owned())
            })?;
            backend.create(&book.remote_id, &uid, vcard).await?
        };
        let changes = ContactChanges {
            upserts: vec![new_contact(saved, Some(fields))],
            removals: Vec::new(),
        };
        let book = book.id;
        let ids = self
            .context
            .store
            .run(move |store| store.apply_contact_changes(book, &changes))
            .await?;
        ids.into_iter()
            .next()
            .ok_or_else(|| Error::StoreTask("the saved contact was not stored".to_owned()))
    }

    async fn delete(
        &mut self,
        book: &StoredAddressBook,
        contact: &StoredContact,
    ) -> Result<(), Error> {
        let backend = &mut discovered(&mut self.backend, &self.context).await?.backend;
        let item = ItemVersion {
            id: contact.remote_id.clone(),
            version: contact.version.clone(),
        };
        match backend.delete(&book.remote_id, &item).await {
            // Gone already: deleted here as well.
            Ok(()) | Err(BackendError::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
        let id = contact.id;
        self.context
            .store
            .run(move |store| store.remove_contact(id))
            .await
    }

    /// After a network or server failure the backend's state is unknown; start afresh.
    fn forget_backend_after<Value>(&mut self, result: &Result<Value, Error>) {
        if matches!(result, Err(Error::Backend(error)) if *error != BackendError::Conflict) {
            self.backend = None;
        }
    }
}

/// The backend in `slot` with its address books, connecting and discovering first if needed.
async fn discovered<'slot, C: Connector>(
    slot: &'slot mut Option<Discovered<C::Contacts>>,
    context: &ContactsContext<C>,
) -> Result<&'slot mut Discovered<C::Contacts>, Error> {
    if let Some(ready) = slot.take() {
        return Ok(slot.insert(ready));
    }
    let mut backend = context.connector.connect_contacts(&context.account).await?;
    let books = backend.address_books().await?;
    Ok(slot.insert(Discovered { backend, books }))
}

/// Stores the listed address book and brings it up to date.
async fn sync_listed_book<C: Connector>(
    backend: &mut C::Contacts,
    context: &ContactsContext<C>,
    book: &RemoteAddressBook,
) -> Result<ContactCounts, Error> {
    let account = context.account.id.clone();
    let remote = book.clone();
    let id = context
        .store
        .run(move |store| {
            store.upsert_address_book(&account, &remote.id, remote.display_name.as_deref())
        })
        .await?;
    sync_book(backend, &context.store, id, &book.id).await
}

/// Whether a failure in one collection ends the whole sync: the server refused the login or
/// the connection, or the store failed; every other collection would fail the same way.
fn ends_the_sync(error: &Error) -> bool {
    match error {
        Error::Backend(error) => matches!(
            error,
            BackendError::Unauthorized | BackendError::Tls(_) | BackendError::Configuration(_)
        ),
        _ => true,
    }
}

/// Collections that failed to sync while the others went on.
#[derive(Default)]
struct Failures {
    names: Vec<String>,
    first: Option<Error>,
}

impl Failures {
    fn add(&mut self, name: String, error: Error) {
        self.names.push(name);
        self.first.get_or_insert(error);
    }

    /// Fails (naming the collections) if any failed.
    fn into_result(self) -> Result<(), Error> {
        match self.first {
            None => Ok(()),
            Some(first) => Err(Error::CollectionsFailed {
                names: self.names.join(", "),
                first: first.to_string(),
            }),
        }
    }
}

/// What to fetch and what to remove to catch up with `changes`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    fetch: Vec<String>,
    removals: Vec<String>,
}

fn plan(changes: Changes, stored: &HashMap<String, String>) -> Plan {
    let outdated = |item: &ItemVersion| stored.get(&item.id) != Some(&item.version);
    match changes {
        Changes::Delta { changed, deleted } => Plan {
            fetch: changed
                .iter()
                .filter(|item| outdated(item))
                .map(|item| item.id.clone())
                .collect(),
            removals: deleted
                .into_iter()
                .filter(|id| stored.contains_key(id))
                .collect(),
        },
        Changes::Complete(items) => {
            let listed: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
            Plan {
                fetch: items
                    .iter()
                    .filter(|item| outdated(item))
                    .map(|item| item.id.clone())
                    .collect(),
                removals: stored
                    .keys()
                    .filter(|id| !listed.contains(id.as_str()))
                    .cloned()
                    .collect(),
            }
        }
    }
}

/// Brings one address book up to date; returns what changed.
async fn sync_book<B: CollectionBackend>(
    backend: &mut B,
    store: &StoreHandle,
    book: AddressBookId,
    remote: &str,
) -> Result<ContactCounts, Error> {
    let (token, stored) = store
        .run(move |store| {
            Ok((
                store.address_book(book)?.sync_token,
                store.contact_versions(book)?,
            ))
        })
        .await?;
    let (set, reset) = match backend.changes(remote, token.as_deref()).await {
        Err(BackendError::InvalidSyncToken) if token.is_some() => {
            (backend.changes(remote, None).await?, true)
        }
        other => (other?, false),
    };
    let plan = plan(set.changes, &stored);
    let mut counts = ContactCounts {
        reset,
        ..ContactCounts::default()
    };
    let mut removals = plan.removals;
    for batch in plan.fetch.chunks(FETCH_BATCH) {
        let mut items = backend.fetch(remote, batch).await?;
        // Only what was asked for: a backend must not slip other items in.
        items.retain(|item| batch.contains(&item.id));
        // Gone between the listing and the fetch.
        let returned: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
        removals.extend(
            batch
                .iter()
                .filter(|id| !returned.contains(id.as_str()) && stored.contains_key(*id))
                .cloned(),
        );
        let changes = stored_changes(items, std::mem::take(&mut removals), &mut counts);
        store
            .run(move |store| store.apply_contact_changes(book, &changes))
            .await?;
    }
    count(&mut counts.removed, removals.len());
    let token = set.token;
    store
        .run(move |store| {
            store.apply_contact_changes(
                book,
                &ContactChanges {
                    upserts: Vec::new(),
                    removals,
                },
            )?;
            store.set_sync_token(book, token.as_deref())
        })
        .await?;
    Ok(counts)
}

/// The fetched items as contacts to store, with the removals; counts both.
fn stored_changes(
    items: Vec<RemoteItem>,
    removals: Vec<String>,
    counts: &mut ContactCounts,
) -> ContactChanges {
    count(&mut counts.removed, removals.len());
    let upserts: Vec<NewContact> = items
        .into_iter()
        .map(|item| {
            let fields = vcard::fields(&item.data);
            if fields.is_none() {
                counts.skipped += 1;
            }
            new_contact(item, fields)
        })
        .collect();
    count(&mut counts.changed, upserts.len());
    ContactChanges { upserts, removals }
}

fn new_contact(item: RemoteItem, fields: Option<hermod_store::ContactFields>) -> NewContact {
    NewContact {
        remote_id: item.id,
        version: item.version,
        vcard: item.data,
        fields: fields.unwrap_or_default(),
    }
}

fn count(counter: &mut u32, more: usize) {
    *counter = counter.saturating_add(u32::try_from(more).unwrap_or(u32::MAX));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(id: &str, version: &str) -> ItemVersion {
        ItemVersion {
            id: id.to_owned(),
            version: version.to_owned(),
        }
    }

    fn stored() -> HashMap<String, String> {
        [("a", "1"), ("b", "1"), ("c", "1")]
            .into_iter()
            .map(|(id, version)| (id.to_owned(), version.to_owned()))
            .collect()
    }

    #[test]
    fn a_delta_fetches_only_newer_versions_and_removes_only_stored_items() {
        let changes = Changes::Delta {
            changed: vec![version("a", "1"), version("b", "2"), version("d", "1")],
            deleted: vec!["c".to_owned(), "never-seen".to_owned()],
        };
        assert_eq!(
            plan(changes, &stored()),
            Plan {
                fetch: vec!["b".to_owned(), "d".to_owned()],
                removals: vec!["c".to_owned()],
            }
        );
    }

    #[test]
    fn a_complete_listing_removes_whatever_it_does_not_list() {
        let changes = Changes::Complete(vec![version("a", "1"), version("b", "2")]);
        assert_eq!(
            plan(changes, &stored()),
            Plan {
                fetch: vec!["b".to_owned()],
                removals: vec!["c".to_owned()],
            }
        );
    }
}
