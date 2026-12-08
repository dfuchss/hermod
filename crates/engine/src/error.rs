//! Errors of the engine.

use hermod_core::MessageId;
use hermod_imap::ImapError;
use std::path::PathBuf;

/// Everything that can go wrong in the engine.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Imap(#[from] ImapError),
    #[error(transparent)]
    Store(#[from] hermod_store::Error),
    #[error("keyring: {0}")]
    Keyring(#[from] keyring_core::Error),
    #[error("{path}: {reason}")]
    Config { path: PathBuf, reason: String },
    #[error("this platform has no standard config or data directory")]
    NoPlatformDirectories,
    #[error("account {0} is not configured")]
    UnknownAccount(String),
    #[error("account {0} is already configured")]
    DuplicateAccount(String),
    #[error("account {account} has no mailbox {mailbox}")]
    UnknownMailbox { account: String, mailbox: String },
    #[error("no password for account {account}: {reason}")]
    Password { account: String, reason: String },
    #[error("the server reported no UIDVALIDITY for mailbox {0}")]
    MissingUidValidity(String),
    #[error("message {0} was deleted on the server")]
    MessageGone(MessageId),
    #[error("mailbox {0} changed its UIDVALIDITY; sync it first")]
    MailboxRenumbered(String),
    #[error("the sync task of account {0} stopped")]
    ActorStopped(String),
    #[error("a store task failed: {0}")]
    StoreTask(String),
}
