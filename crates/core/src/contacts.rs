//! Contacts behind a backend (see [`crate::collections`]): address books of vCards.

use crate::collections::{BackendError, CollectionBackend};
use serde::{Deserialize, Serialize};
use std::future::Future;

/// Store-assigned identifier of an address book of a DAV account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AddressBookId(pub i64);

/// Store-assigned identifier of a stored contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContactId(pub i64);

/// An address book as the backend lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAddressBook {
    /// Opaque id of the address book, stable while it exists.
    pub id: String,
    pub display_name: Option<String>,
    /// The server lets the user read but not change its contacts (e.g. a shared address book).
    pub read_only: bool,
}

/// The address books of an account; their items are vCards.
pub trait ContactsBackend: CollectionBackend {
    /// The address books of the account.
    fn address_books(
        &mut self,
    ) -> impl Future<Output = Result<Vec<RemoteAddressBook>, BackendError>> + Send;
}
