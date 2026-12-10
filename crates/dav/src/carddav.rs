//! Address books of a [`CardDavBackend`].

use crate::backend::{CardDavBackend, display_name, is_read_only, timed};
use crate::error::from_webdav;
use hermod_core::collections::BackendError;
use hermod_core::contacts::{ContactsBackend, RemoteAddressBook};
use libdav::carddav::FindAddressBooks;

impl ContactsBackend for CardDavBackend {
    async fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, BackendError> {
        let mut books: Vec<RemoteAddressBook> = Vec::new();
        for home in self.home_sets().await? {
            let found = timed(self.client.request(FindAddressBooks::new(home.path())))
                .await?
                .map_err(from_webdav)?
                .addressbooks;
            let read_only = self.read_only_collections(home.path()).await?;
            for collection in found {
                if books.iter().any(|book| book.id == collection.href) {
                    continue;
                }
                self.sync_support
                    .insert(collection.href.clone(), collection.supports_sync);
                books.push(RemoteAddressBook {
                    display_name: display_name(&collection.properties),
                    read_only: is_read_only(&read_only, &collection.href),
                    id: collection.href,
                });
            }
        }
        Ok(books)
    }
}
