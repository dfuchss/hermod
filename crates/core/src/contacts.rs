//! Contacts behind a backend: the engine and the store only see opaque strings for address
//! books, items, versions and sync tokens, and vCard text as the content of an item.
//!
//! CardDAV (`hermod-dav`) is the first backend: there an id is the resource's href, a version
//! its `ETag` and a token the RFC 6578 sync token. Another backend (e.g. Microsoft Graph with
//! its ids, `changeKey`s and delta links) converts its own format to vCard at its edge and
//! implements the same trait.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::future::Future;

/// Store-assigned identifier of an address book of a contacts account.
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
}

/// An item and the version it is at; the version changes with every change of the item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemVersion {
    pub id: String,
    pub version: String,
}

/// What [`ContactsBackend::changes`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changes {
    /// Only what changed since the given token: changed or new items, and the ids of
    /// deleted ones.
    Delta {
        changed: Vec<ItemVersion>,
        deleted: Vec<String>,
    },
    /// Every item of the address book: anything not listed is gone.
    Complete(Vec<ItemVersion>),
}

/// The changes and the token to ask for the next ones with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSet {
    pub changes: Changes,
    /// None if the backend has no tokens for this address book: the next call lists
    /// everything again.
    pub token: Option<String>,
}

/// An item with its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteItem {
    pub id: String,
    pub version: String,
    /// The vCard (RFC 6350) text.
    pub vcard: String,
}

/// What can go wrong talking to a contacts backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContactsError {
    /// The item changed (or appeared) on the server since the version the change was based on.
    Conflict,
    /// The item or address book does not exist (any more).
    NotFound,
    /// The sync token is no longer valid: list everything again (without a token).
    InvalidSyncToken,
    /// The server refused the credentials.
    Unauthorized,
    /// The TLS connection could not be set up (e.g. an untrusted certificate).
    Tls(String),
    /// The network or the server is down or slow; trying again later may succeed.
    Unavailable(String),
    /// The server refused the request or answered something unusable.
    Server(String),
    /// The account's settings cannot work (e.g. a URL without TLS).
    Configuration(String),
}

impl ContactsError {
    /// Whether retrying later may succeed.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }
}

impl fmt::Display for ContactsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict => {
                formatter.write_str("the contact was changed on the server meanwhile")
            }
            Self::NotFound => formatter.write_str("not found on the server"),
            Self::InvalidSyncToken => {
                formatter.write_str("the server no longer knows the sync state")
            }
            Self::Unauthorized => {
                formatter.write_str("the server refused the user name or password")
            }
            Self::Tls(reason) => write!(formatter, "TLS: {reason}"),
            Self::Unavailable(reason) => write!(formatter, "server not reachable: {reason}"),
            Self::Server(reason) => write!(formatter, "server error: {reason}"),
            Self::Configuration(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for ContactsError {}

/// A contacts server of one account. Changes are guarded by the item's version, so a change
/// made elsewhere is never overwritten silently.
pub trait ContactsBackend: Send {
    /// The address books of the account.
    fn address_books(
        &mut self,
    ) -> impl Future<Output = Result<Vec<RemoteAddressBook>, ContactsError>> + Send;

    /// What changed in the address book since `token` (from an earlier [`ChangeSet`]); without
    /// a token, everything. Fails with [`ContactsError::InvalidSyncToken`] if the server no
    /// longer accepts the token.
    fn changes(
        &mut self,
        book: &str,
        token: Option<&str>,
    ) -> impl Future<Output = Result<ChangeSet, ContactsError>> + Send;

    /// The items with these ids; ids that are gone are left out.
    fn fetch(
        &mut self,
        book: &str,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<RemoteItem>, ContactsError>> + Send;

    /// Creates an item; `name` (e.g. the vCard's UID) may become part of its id. Fails with
    /// [`ContactsError::Conflict`] if such an item exists already. Returns the item as the
    /// server keeps it.
    fn create(
        &mut self,
        book: &str,
        name: &str,
        vcard: &str,
    ) -> impl Future<Output = Result<RemoteItem, ContactsError>> + Send;

    /// Replaces the item if it is still at `item.version`, else fails with
    /// [`ContactsError::Conflict`]. Returns the item as the server keeps it.
    fn update(
        &mut self,
        book: &str,
        item: &ItemVersion,
        vcard: &str,
    ) -> impl Future<Output = Result<RemoteItem, ContactsError>> + Send;

    /// Deletes the item if it is still at `item.version`, else fails with
    /// [`ContactsError::Conflict`].
    fn delete(
        &mut self,
        book: &str,
        item: &ItemVersion,
    ) -> impl Future<Output = Result<(), ContactsError>> + Send;
}
