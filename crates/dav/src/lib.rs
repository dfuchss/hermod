//! Contacts and calendars on a DAV server, e.g. Nextcloud, through `libdav`: CardDAV
//! (RFC 6352) and CalDAV (RFC 4791).
//!
//! [`CardDavBackend`] implements the backend-neutral
//! [`ContactsBackend`](hermod_core::contacts::ContactsBackend), [`CalDavBackend`] the
//! [`CalendarBackend`](hermod_core::calendar::CalendarBackend); both are a [`DavBackend`] and
//! share discovery through the well-known URL, the current user's principal and its home set;
//! incremental sync with `sync-collection` (RFC 6578), or by comparing `ETag`s where the server
//! has none; changes guarded by `If-Match` / `If-None-Match`. Only HTTPS with the operating
//! system's certificate verifier, except plain HTTP to this machine for tests.
//!
//! The feature `fake` adds an in-process DAV server for tests ([`fake::FakeDavServer`]).

mod backend;
mod caldav;
mod carddav;
mod client;
mod error;
#[cfg(feature = "fake")]
pub mod fake;
mod href;
mod wellknown;

pub use backend::{CalDav, CalDavBackend, CardDav, CardDavBackend, DavBackend, Kind, Protocol};
pub use caldav::is_google_url;
pub use client::{Credentials, Transport, is_https, normalized_url};
pub use href::collection_key;
