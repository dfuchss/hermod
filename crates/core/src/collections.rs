//! What contacts and calendars have in common behind a backend: collections (address books,
//! calendars) of items, each item an opaque id at a version, changes listed since a sync token,
//! and changes guarded by the version. The engine and the store only see opaque strings for
//! collections, items, versions and tokens, and vCard or iCalendar text as an item's content.
//!
//! DAV (`hermod-dav`) is the first backend: there an id is the resource's href, a version its
//! `ETag` and a token the RFC 6578 sync token. Another backend (e.g. Microsoft Graph with its
//! ids, `changeKey`s and delta links) converts its own format to vCard or iCalendar at its edge
//! and implements the same traits.

use std::fmt;
use std::future::Future;

/// An item and the version it is at; the version changes with every change of the item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemVersion {
    pub id: String,
    pub version: String,
}

/// What [`CollectionBackend::changes`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changes {
    /// Only what changed since the given token: changed or new items, and the ids of
    /// deleted ones.
    Delta {
        changed: Vec<ItemVersion>,
        deleted: Vec<String>,
    },
    /// Every item of the collection: anything not listed is gone.
    Complete(Vec<ItemVersion>),
}

/// The changes and the token to ask for the next ones with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSet {
    pub changes: Changes,
    /// None if the backend has no tokens for this collection: the next call lists
    /// everything again.
    pub token: Option<String>,
}

/// An item with its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteItem {
    pub id: String,
    pub version: String,
    /// The vCard (RFC 6350) or iCalendar (RFC 5545) text.
    pub data: String,
}

/// What can go wrong talking to a contacts or calendar backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// The item changed (or appeared) on the server since the version the change was based on.
    Conflict,
    /// The item or collection does not exist (any more).
    NotFound,
    /// The sync token is no longer valid: list everything again (without a token).
    InvalidSyncToken,
    /// The server refused the credentials.
    Unauthorized,
    /// The TLS connection could not be set up (e.g. an untrusted certificate).
    Tls(String),
    /// The network or the server is down or slow; trying again later may succeed.
    Unavailable(String),
    /// The server failed on this one request; others may work. Trying again later may succeed.
    Failed(String),
    /// The server refused the request or answered something unusable.
    Server(String),
    /// The account's settings cannot work (e.g. a URL without TLS).
    Configuration(String),
    /// The server's discovery leads to another host (`to`, a URL), which the user has to
    /// confirm (by using that address) before the login goes there; `from` is the host
    /// entered.
    Redirected { from: String, to: String },
}

impl BackendError {
    /// Whether retrying later may succeed.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable(_) | Self::Failed(_))
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict => formatter.write_str("it was changed on the server meanwhile"),
            Self::NotFound => formatter.write_str("not found on the server"),
            Self::InvalidSyncToken => {
                formatter.write_str("the server no longer knows the sync state")
            }
            Self::Unauthorized => {
                formatter.write_str("the server refused the user name or password")
            }
            Self::Tls(reason) => write!(formatter, "TLS: {reason}"),
            Self::Unavailable(reason) => write!(formatter, "server not reachable: {reason}"),
            Self::Failed(reason) | Self::Server(reason) => {
                write!(formatter, "server error: {reason}")
            }
            Self::Configuration(reason) => formatter.write_str(reason),
            Self::Redirected { from, to } => write!(
                formatter,
                "{from} sends contacts and calendars to {to}; enter that address to use it"
            ),
        }
    }
}

impl std::error::Error for BackendError {}

/// The items of the collections of one account. Changes are guarded by the item's version, so
/// a change made elsewhere is never overwritten silently.
pub trait CollectionBackend: Send {
    /// What changed in the collection since `token` (from an earlier [`ChangeSet`]); without
    /// a token, everything. Fails with [`BackendError::InvalidSyncToken`] if the server no
    /// longer accepts the token.
    fn changes(
        &mut self,
        collection: &str,
        token: Option<&str>,
    ) -> impl Future<Output = Result<ChangeSet, BackendError>> + Send;

    /// The items with these ids; ids that are gone are left out.
    fn fetch(
        &mut self,
        collection: &str,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<RemoteItem>, BackendError>> + Send;

    /// Creates an item; `name` (e.g. the UID) may become part of its id. Fails with
    /// [`BackendError::Conflict`] if such an item exists already. Returns the item as the
    /// server keeps it.
    fn create(
        &mut self,
        collection: &str,
        name: &str,
        data: &str,
    ) -> impl Future<Output = Result<RemoteItem, BackendError>> + Send;

    /// The id [`Self::create`] gives an item named `name` in the collection, if the backend
    /// knows it beforehand; None if not.
    fn created_id(&self, collection: &str, name: &str) -> Option<String> {
        let _ = (collection, name);
        None
    }

    /// Replaces the item if it is still at `item.version`, else fails with
    /// [`BackendError::Conflict`]. Returns the item as the server keeps it.
    fn update(
        &mut self,
        collection: &str,
        item: &ItemVersion,
        data: &str,
    ) -> impl Future<Output = Result<RemoteItem, BackendError>> + Send;

    /// Deletes the item if it is still at `item.version`, else fails with
    /// [`BackendError::Conflict`].
    fn delete(
        &mut self,
        collection: &str,
        item: &ItemVersion,
    ) -> impl Future<Output = Result<(), BackendError>> + Send;
}
