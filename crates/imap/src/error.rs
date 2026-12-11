//! Errors of the IMAP layer.

/// Everything that can go wrong talking IMAP.
#[derive(Debug, thiserror::Error)]
pub enum ImapError {
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    /// TLS could not be set up: no trusted certificate, or not TLS at all. Not transient.
    #[error("TLS failed: {0}")]
    Tls(String),
    #[error("invalid server name {0:?}")]
    InvalidServerName(String),
    /// A plain connection without TLS to a host that is not this computer. Not transient.
    #[error(transparent)]
    NotLoopback(#[from] hermod_core::loopback::LoopbackError),
    #[error("the server offers no usable login method (LOGINDISABLED without AUTH=PLAIN)")]
    NoUsableAuthMethod,
    /// The server refused the credentials (a NO without a code saying it was not about them).
    #[error("login failed: {0}")]
    Login(async_imap::error::Error),
    /// The server refused the login for a reason other than the credentials (RFC 5530
    /// `UNAVAILABLE`, `INUSE`, `LIMIT`); trying again later may succeed.
    #[error("the server cannot log in now: {0}")]
    LoginUnavailable(String),
    #[error("the server refused {command}: {reason}")]
    CommandFailed { command: String, reason: String },
    #[error("unexpected server response: {0}")]
    UnexpectedResponse(String),
    #[error("connecting to the server timed out after {0:?}")]
    ConnectTimeout(std::time::Duration),
    #[error("the server did not answer within {0:?}; the connection is dropped")]
    ResponseTimeout(std::time::Duration),
    /// The server sent more for one command than Hermod reads (the bytes allowed).
    #[error("the server's answer is larger than {0} bytes; the connection is dropped")]
    AnswerTooLarge(u64),
    /// The server sent more mailboxes than Hermod lists (the number allowed).
    #[error("the server lists more than {0} mailboxes; the connection is dropped")]
    TooManyMailboxes(usize),
    #[error("the connection closed unexpectedly")]
    ConnectionClosed,
    #[error("mailbox name contains a line break")]
    InvalidMailboxName,
    #[error("{0:?} is not a valid IMAP flag")]
    InvalidFlag(String),
    /// Only printable ASCII is searched for (no CHARSET needed).
    #[error("{0:?} cannot be searched for")]
    InvalidSearchText(String),
    #[error(transparent)]
    Protocol(#[from] async_imap::error::Error),
}

pub type Result<T, E = ImapError> = std::result::Result<T, E>;
