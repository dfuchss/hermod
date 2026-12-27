//! Contacts of a DAV account: syncing its address books into the store (changes made here are
//! replayed by `dav_replay.rs`). Items that are no readable vCard are
//! stored without fields (not suggested) and counted as skipped. Runs in the account's DAV
//! actor (see `dav_actor.rs`), so it never overlaps with the account's other syncs or changes.

use crate::collection_sync::{Collection, Failures, SyncState, ends_the_sync, sync_collection};
use crate::connector::Connector;
use crate::dav_actor::DavContext;
use crate::dav_queue::{self, CollectionRef};
use crate::error::Error;
use crate::vcard;
use hermod_core::AccountId;
use hermod_core::collections::{CollectionBackend, RemoteItem};
use hermod_core::contacts::{AddressBookId, ContactsBackend, RemoteAddressBook};
use hermod_protocol::{DavCollectionKind, EngineEvent, ItemCounts};
use hermod_store::{CollectionKind, ContactChanges, ListedCollection, NewContact, Store};
use std::collections::HashSet;

/// A contacts backend and the address books it found.
pub(crate) struct DiscoveredBooks<Backend> {
    pub(crate) backend: Backend,
    books: Vec<RemoteAddressBook>,
}

/// The backend in `slot` with its address books, connecting and discovering first if needed.
pub(crate) async fn discovered<'slot, C: Connector>(
    slot: &'slot mut Option<DiscoveredBooks<C::Contacts>>,
    context: &DavContext<C>,
) -> Result<&'slot mut DiscoveredBooks<C::Contacts>, Error> {
    if let Some(ready) = slot.take() {
        return Ok(slot.insert(ready));
    }
    let mut backend = context.connector.connect_contacts(&context.account).await?;
    let books = backend.address_books().await?;
    Ok(slot.insert(DiscoveredBooks { backend, books }))
}

/// Syncs every address book of the account: one that fails is reported and the others go on,
/// unless the failure ends the sync (see [`ends_the_sync`]).
pub(crate) async fn sync_address_books<C: Connector>(
    slot: &mut Option<DiscoveredBooks<C::Contacts>>,
    context: &DavContext<C>,
) -> Result<(), Error> {
    let discovered = discovered(slot, context).await?;
    let books = switched_on_books(&discovered.books, context).await?;
    let mut failures = Failures::default();
    for book in books {
        let name = book.display_name.clone().unwrap_or_else(|| book.id.clone());
        match sync_listed_book(&mut discovered.backend, context, &book).await {
            Ok(counts) => context.emit(EngineEvent::ContactsSynced {
                account: context.account_name(),
                address_book: name,
                counts,
            }),
            // The other address books are synced all the same; this one is tried again next
            // time.
            Err(error) if !ends_the_sync(&error) => {
                context.collection_failed(&name, &error);
                failures.add(name, &error);
            }
            Err(error) => return Err(error),
        }
    }
    failures.into_result()
}

/// Records the address books the server listed, synced or not, and removes the stored ones it
/// no longer lists or the user switched off (unless changes to them wait: see
/// `dav_queue.rs`); returns those to sync.
async fn switched_on_books<C: Connector>(
    listed: &[RemoteAddressBook],
    context: &DavContext<C>,
) -> Result<Vec<RemoteAddressBook>, Error> {
    let account = context.account.id.clone();
    let listing: Vec<ListedCollection> = listed
        .iter()
        .map(|book| ListedCollection {
            remote_id: book.id.clone(),
            display_name: book.display_name.clone(),
            color: None,
            read_only: book.read_only,
        })
        .collect();
    let books: Vec<RemoteAddressBook> = listed
        .iter()
        .filter(|book| {
            context
                .account
                .collections
                .syncs(DavCollectionKind::AddressBook, &book.id)
        })
        .cloned()
        .collect();
    let synced: Vec<String> = books.iter().map(|book| book.id.clone()).collect();
    context
        .store
        .try_run(move |store| {
            store.set_listed_collections(&account, CollectionKind::AddressBook, &listing)?;
            let (waiting, _) = dav_queue::collections_with_changes(store, &account)?;
            let mut kept = synced;
            for book in store.address_books(&account)? {
                if waiting.contains(&book.id) {
                    kept.push(book.remote_id);
                }
            }
            Ok(store.remove_address_books_except(&account, &kept)?)
        })
        .await?;
    Ok(books)
}

/// Stores the listed address book and brings it up to date.
async fn sync_listed_book<B: CollectionBackend, C: Connector>(
    backend: &mut B,
    context: &DavContext<C>,
    book: &RemoteAddressBook,
) -> Result<ItemCounts, Error> {
    let account = context.account.id.clone();
    let remote = book.clone();
    let id = context
        .store
        .run(move |store| {
            let id =
                store.upsert_address_book(&account, &remote.id, remote.display_name.as_deref())?;
            store.set_address_book_read_only(id, remote.read_only)?;
            Ok(id)
        })
        .await?;
    let book_items = AddressBook {
        id,
        account: context.account.id.clone(),
    };
    sync_collection(backend, &context.store, book_items, &book.id).await
}

/// The contacts of a stored address book.
#[derive(Clone)]
struct AddressBook {
    id: AddressBookId,
    account: AccountId,
}

impl Collection for AddressBook {
    fn sync_state(&self, store: &Store) -> Result<SyncState, Error> {
        Ok(SyncState {
            token: store.address_book(self.id)?.sync_token,
            stored: store.contact_versions(self.id)?,
        })
    }

    fn dirty(&self, store: &Store) -> Result<HashSet<String>, Error> {
        dav_queue::dirty_remote_ids(store, &self.account, CollectionRef::Book(self.id))
    }

    fn store_changes(
        &self,
        store: &mut Store,
        items: Vec<RemoteItem>,
        removals: Vec<String>,
    ) -> Result<u32, hermod_store::Error> {
        let mut skipped = 0;
        let upserts = items
            .into_iter()
            .map(|item| {
                let fields = vcard::fields(&item.data);
                if fields.is_none() {
                    skipped += 1;
                }
                new_contact(item, fields)
            })
            .collect();
        store.apply_contact_changes(self.id, &ContactChanges { upserts, removals })?;
        Ok(skipped)
    }

    fn set_sync_token(
        &self,
        store: &Store,
        token: Option<&str>,
    ) -> Result<(), hermod_store::Error> {
        store.set_sync_token(self.id, token)
    }
}

fn new_contact(item: RemoteItem, fields: Option<hermod_store::ContactFields>) -> NewContact {
    NewContact {
        remote_id: item.id,
        version: item.version,
        vcard: item.data,
        fields: fields.unwrap_or_default(),
    }
}
