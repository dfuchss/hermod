//! Errors of the IMAP layer.

/// Everything that can go wrong talking IMAP.
#[derive(Debug, thiserror::Error)]
pub enum ImapError {
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS setup failed: {0}")]
    Tls(String),
    #[error("invalid server name {0:?}")]
    InvalidServerName(String),
    #[error("the server offers no usable login method (LOGINDISABLED without AUTH=PLAIN)")]
    NoUsableAuthMethod,
    #[error("login failed: {0}")]
    Login(async_imap::error::Error),
    #[error("the server refused {command}: {reason}")]
    CommandFailed { command: String, reason: String },
    #[error("unexpected server response: {0}")]
    UnexpectedResponse(String),
    #[error("connecting to the server timed out after {0:?}")]
    ConnectTimeout(std::time::Duration),
    #[error("the server did not answer within {0:?}; the connection is dropped")]
    ResponseTimeout(std::time::Duration),
    #[error("the connection closed unexpectedly")]
    ConnectionClosed,
    #[error("mailbox name contains a line break")]
    InvalidMailboxName,
    #[error("{0:?} is not a valid IMAP flag")]
    InvalidFlag(String),
    #[error(transparent)]
    Protocol(#[from] async_imap::error::Error),
}

pub type Result<T, E = ImapError> = std::result::Result<T, E>;
