//! Errors of the POP3 layer.

use std::time::Duration;

/// Everything that can go wrong talking POP3.
///
/// The engine decides what to do from [`PopError::is_authentication_failure`] (the password
/// was refused: stop retrying until a new one is typed) and [`PopError::is_transient`] (try
/// again later).
#[derive(Debug, thiserror::Error)]
pub enum PopError {
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS setup failed: {0}")]
    Tls(String),
    #[error("invalid server name {0:?}")]
    InvalidServerName(String),
    /// A plain connection without TLS to a host that is not this computer.
    #[error(transparent)]
    NotLoopback(#[from] hermod_core::loopback::LoopbackError),
    /// `-ERR` to USER or PASS, or any `-ERR [AUTH]` (RFC 3206).
    #[error("the server refused the login: {0}")]
    AuthenticationFailed(String),
    /// `-ERR [IN-USE]`: another session holds the mailbox lock.
    #[error("the mailbox is in use by another session: {0}")]
    MailboxInUse(String),
    /// `-ERR [SYS/TEMP]` or `[LOGIN-DELAY]`: try again later, the password is not at fault.
    #[error("temporary server problem: {0}")]
    Temporary(String),
    /// Any other `-ERR`.
    #[error("the server refused {command}: {reason}")]
    Refused {
        command: &'static str,
        reason: String,
    },
    #[error("unexpected server response: {0}")]
    UnexpectedResponse(String),
    #[error("the server response exceeds the size limit")]
    ResponseTooLarge,
    /// The server stayed silent for the whole inactivity timeout.
    #[error("the server was silent for {0:?}; the connection is dropped")]
    Timeout(Duration),
    #[error("the connection closed unexpectedly")]
    ConnectionClosed,
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
}

pub type Result<T, E = PopError> = std::result::Result<T, E>;

impl PopError {
    /// The server refused the user name or password.
    pub fn is_authentication_failure(&self) -> bool {
        matches!(self, Self::AuthenticationFailed(_))
    }

    /// Retrying later may succeed and the credentials are not to blame.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Io(_)
                | Self::Timeout(_)
                | Self::ConnectionClosed
                | Self::MailboxInUse(_)
                | Self::Temporary(_)
        )
    }

    /// After this error the connection is unusable (the stream may be out of step).
    pub(crate) fn breaks_connection(&self) -> bool {
        matches!(
            self,
            Self::Io(_)
                | Self::Tls(_)
                | Self::UnexpectedResponse(_)
                | Self::ResponseTooLarge
                | Self::Timeout(_)
                | Self::ConnectionClosed
        )
    }

    /// Replaces the server's text, which could echo the password it was just sent.
    pub(crate) fn withhold_text(self) -> Self {
        const WITHHELD: &str = "(server text withheld)";
        match self {
            Self::AuthenticationFailed(_) => Self::AuthenticationFailed(WITHHELD.to_owned()),
            Self::MailboxInUse(_) => Self::MailboxInUse(WITHHELD.to_owned()),
            Self::Temporary(_) => Self::Temporary(WITHHELD.to_owned()),
            Self::Refused { command, .. } => Self::Refused {
                command,
                reason: WITHHELD.to_owned(),
            },
            Self::UnexpectedResponse(_) => Self::UnexpectedResponse(WITHHELD.to_owned()),
            other => other,
        }
    }

    /// A login refusal without a response code is a refused password, except for the phrases
    /// servers that predate RFC 3206 use for a locked or busy mailbox ("Unable to lock
    /// maildrop", "try again later").
    fn from_codeless_login_refusal(reason: String) -> Self {
        let lower = reason.to_ascii_lowercase();
        if ["lock", "in use", "busy"]
            .iter()
            .any(|word| lower.contains(word))
        {
            Self::MailboxInUse(reason)
        } else if ["try again", "temporar"]
            .iter()
            .any(|word| lower.contains(word))
        {
            Self::Temporary(reason)
        } else {
            Self::AuthenticationFailed(reason)
        }
    }

    /// Maps the text after `-ERR` to an error, honouring RFC 3206 response codes. Without a
    /// code, a refusal in a login step (`auth`) counts as a refused password.
    pub(crate) fn from_err_line(command: &'static str, text: &str, auth: bool) -> Self {
        let code = text
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']'))
            .map(|(code, _)| code.to_ascii_uppercase());
        let reason = text.to_owned();
        match code.as_deref() {
            Some("AUTH") => Self::AuthenticationFailed(reason),
            Some("IN-USE") => Self::MailboxInUse(reason),
            Some("SYS/TEMP" | "LOGIN-DELAY") => Self::Temporary(reason),
            None if auth => Self::from_codeless_login_refusal(reason),
            _ => Self::Refused { command, reason },
        }
    }
}
