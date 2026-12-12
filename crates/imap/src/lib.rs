//! IMAP access for Hermod's sync engine.
//!
//! The engine talks to the narrow [`ImapSession`] trait; [`AsyncImapSession`] implements it
//! on top of async-imap (tokio), [`connect`] opens one over TLS or STARTTLS.

mod activity;
mod capabilities;
mod commands;
mod connect;
mod error;
mod mailbox_name;
mod responses;
mod session;
mod tls;
mod types;
mod uid_set;

pub use activity::MAX_MESSAGE_BYTES;
pub use capabilities::{AuthMethod, ChangeDetection, ServerCapabilities};
pub use commands::is_valid_flag;
pub use connect::{CONNECT_TIMEOUT, Security, ServerAddress, TlsImapSession, connect};
pub use error::{ImapError, Result};
pub use mailbox_name::{display_mailbox_name, encode_mailbox_name};
pub use session::{AsyncImapSession, Credentials, Greeting, ImapSession, Transport};
pub use types::{
    FlagAction, FlagFetch, Flags, IdleOutcome, KnownMailboxState, MailboxInfo, MailboxStatus,
    MessageFlags, MessageSize, ModSeq, RawMessage, SearchKey, SpecialUse, StoreOutcome, Uid,
    UidValidity,
};
pub use uid_set::UidSet;
