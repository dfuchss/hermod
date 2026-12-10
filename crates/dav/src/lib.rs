//! Contacts on a CardDAV server (RFC 6352), e.g. Nextcloud, through `libdav`.
//!
//! [`CardDavBackend`] implements the backend-neutral
//! [`ContactsBackend`](hermod_core::contacts::ContactsBackend): discovery through
//! `/.well-known/carddav`, the current user's principal and its address book home set;
//! incremental sync with `sync-collection` (RFC 6578), or by comparing `ETag`s where the server
//! has none; changes guarded by `If-Match` / `If-None-Match`. Only HTTPS with the operating
//! system's certificate verifier, except plain HTTP to this machine for tests.
//!
//! The feature `fake` adds an in-process CardDAV server for tests ([`fake::FakeDavServer`]).

mod backend;
mod client;
mod error;
#[cfg(feature = "fake")]
pub mod fake;

pub use backend::CardDavBackend;
pub use client::{Credentials, Transport};
