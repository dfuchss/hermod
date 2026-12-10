//! Headless sync engine of Hermod, shared by the Tauri app and the CLI.
//!
//! [`Engine`] is the façade: it keeps the offline store and runs one actor (tokio task) per
//! account. An actor owns a worker connection for syncs and fetches; when watching it also
//! keeps an IDLE connection on INBOX and polls every mailbox on an interval. Progress goes out
//! as [`EngineEvent`]s on a broadcast channel.
//!
//! POP3 accounts download into local mailboxes instead (see `pop.rs`): no IDLE, polling only,
//! and changes of their mail never go to a server.
//!
//! IMAP and POP3 connections come from a [`Connector`]: [`TlsConnector`] for real servers,
//! the fakes in [`fake`] (feature `fake`) for tests.

mod actor;
mod changes;
mod config;
mod connector;
mod crypto;
mod dto;
mod engine;
mod error;
#[cfg(feature = "fake")]
pub mod fake;
#[cfg(feature = "fake")]
mod fake_pop;
mod located;
mod operations;
mod pop;
mod replay;
pub mod secrets;
mod security;
mod store_handle;
mod sync;

pub use config::{
    AccountConfig, Config, ConnectionSecurity, ImapServer, Incoming, OpenPgpSettings, Paths,
    PopServer, Sender, SmtpServer,
};
pub use connector::{Connector, PasswordSource, PopMaildrop, TlsConnector};
pub use crypto::Protection;
pub use engine::{Engine, EngineSettings, FailedDraft, SendOptions};
pub use error::Error;
pub use hermod_core::{AccountId, MessageId};
pub use hermod_gpg::{GpgBackend, PassphrasePrompt};
pub use hermod_protocol::{
    AccountSummary, DisplayMessage, EngineEvent, FailedMail, MailboxSummary, MessageSummary,
    SyncCounts,
};
pub use operations::OutgoingMail;
