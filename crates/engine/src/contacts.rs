//! Contacts of a DAV account: syncing its address books into the store, and saving or deleting
//! contacts on the server, guarded by the stored version. Items that are no readable vCard are
//! stored without fields (not suggested) and counted as skipped. Runs in the account's DAV
//! actor (see `dav_actor.rs`), so it never overlaps with the account's other syncs or changes.

use crate::collection_sync::{Collection, Failures, ends_the_sync, sync_collection};
use crate::connector::Connector;
use crate::dav_actor::DavContext;
use crate::error::Error;
use crate::vcard;
use hermod_core::collections::{BackendError, CollectionBackend, ItemVersion, RemoteItem};
use hermod_core::contacts::{AddressBookId, ContactId, ContactsBackend, RemoteAddressBook};
use hermod_protocol::{EngineEvent, ItemCounts};
use hermod_store::{ContactChanges, NewContact, Store, StoredAddressBook, StoredContact};
use std::collections::HashMap;

/// A contacts backend and the address books it found.
pub(crate) struct DiscoveredBooks<Backend> {
    backend: Backend,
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
    sync_collection(backend, &context.store, AddressBook(id), &book.id).await
}

/// The contacts of a stored address book.
#[derive(Clone)]
struct AddressBook(AddressBookId);

impl Collection for AddressBook {
    fn sync_state(
        &self,
        store: &Store,
    ) -> Result<(Option<String>, HashMap<String, String>), hermod_store::Error> {
        Ok((
            store.address_book(self.0)?.sync_token,
            store.contact_versions(self.0)?,
        ))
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
        store.apply_contact_changes(self.0, &ContactChanges { upserts, removals })?;
        Ok(skipped)
    }

    fn set_sync_token(
        &self,
        store: &Store,
        token: Option<&str>,
    ) -> Result<(), hermod_store::Error> {
        store.set_sync_token(self.0, token)
    }
}

/// Creates (`contact` None) or replaces a contact on the server, then stores it.
pub(crate) async fn save<C: Connector>(
    slot: &mut Option<DiscoveredBooks<C::Contacts>>,
    context: &DavContext<C>,
    book: &StoredAddressBook,
    contact: Option<&StoredContact>,
    vcard: &str,
) -> Result<ContactId, Error> {
    let fields = vcard::fields(vcard)
        .ok_or_else(|| Error::InvalidContact("the contact is no valid vCard".to_owned()))?;
    let backend = &mut discovered(slot, context).await?.backend;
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
    let ids = context
        .store
        .run(move |store| store.apply_contact_changes(book, &changes))
        .await?;
    ids.into_iter()
        .next()
        .ok_or_else(|| Error::StoreTask("the saved contact was not stored".to_owned()))
}

/// Deletes a contact on the server, then here.
pub(crate) async fn delete<C: Connector>(
    slot: &mut Option<DiscoveredBooks<C::Contacts>>,
    context: &DavContext<C>,
    book: &StoredAddressBook,
    contact: &StoredContact,
) -> Result<(), Error> {
    let backend = &mut discovered(slot, context).await?.backend;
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
    context
        .store
        .run(move |store| store.remove_contact(id))
        .await
}

fn new_contact(item: RemoteItem, fields: Option<hermod_store::ContactFields>) -> NewContact {
    NewContact {
        remote_id: item.id,
        version: item.version,
        vcard: item.data,
        fields: fields.unwrap_or_default(),
    }
}
