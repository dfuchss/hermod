//! Errors of the engine.

use hermod_core::MessageId;
use hermod_imap::ImapError;
use std::path::PathBuf;

/// Everything that can go wrong in the engine.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Imap(#[from] ImapError),
    #[error("POP3: {0}")]
    Pop(#[from] hermod_pop::PopError),
    #[error(
        "the POP3 server does not list unique message ids (UIDL), so Hermod cannot tell which \
         mail it already has; use IMAP or another server"
    )]
    PopWithoutUidl,
    #[error("account {0} is not an IMAP account")]
    NotImapAccount(String),
    #[error("account {0} is not a POP3 account")]
    NotPopAccount(String),
    #[error("the stored copy of message {0} is damaged, and it is kept on no server")]
    LocalMessageDamaged(MessageId),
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
    /// Fetched again (its body, or a damaged copy), the server's message under the stored UID
    /// has another Message-ID than the stored one: it is not taken.
    #[error("the server sent another message in place of message {0}")]
    OtherMessage(MessageId),
    /// The message is too large to download by itself and is not downloaded yet.
    #[error(
        "message {0} is not downloaded yet (it is too large to download by itself): download it \
         first"
    )]
    NotDownloaded(MessageId),
    /// The message (downloaded by hand) is larger than Hermod reads into memory
    /// ([`hermod_store::MAX_WHOLE_READ`]): the reader shows its start, and saving it as an
    /// `.eml` file streams it; what needs all of it at once refuses it.
    #[error(
        "message {0} is too large to open whole in Hermod; save it as an .eml file to open it \
         in another app"
    )]
    TooLargeToOpen(MessageId),
    /// The user stopped a download.
    #[error("the download was cancelled")]
    DownloadCancelled,
    /// A message to download by hand is no longer on the server.
    #[error("the message is no longer on the server, so it cannot be downloaded")]
    GoneFromServer,
    /// Even downloading by hand stops at [`crate::MAX_BY_HAND`].
    #[error("the message is too large to download ({0} MB); open it in your provider's webmail")]
    TooLargeToDownload(u64),
    /// The IMAP server sent a message whole when asked for a piece of it: it cannot be
    /// downloaded without holding it in memory.
    #[error("the server does not send this message in pieces, so it cannot be downloaded")]
    NoPartialFetch,
    /// A message downloaded by hand was far off the size the server gave for it (IMAP: its
    /// `RFC822.SIZE`; POP3: beyond its `LIST` size): it is discarded.
    #[error(
        "the server sent {received} bytes of a message it gave as {announced} bytes; the \
         download was discarded"
    )]
    WrongSize { announced: u64, received: u64 },
    /// The message is being downloaded by hand already.
    #[error("this message is being downloaded already")]
    AlreadyDownloading,
    #[error("mailbox {0} changed its UIDVALIDITY; sync it first")]
    MailboxRenumbered(String),
    #[error("the sync task of account {0} stopped")]
    ActorStopped(String),
    /// A sync failed that several callers waited for; the first got the error itself.
    #[error("{0}")]
    SyncFailed(String),
    #[error("a store task failed: {0}")]
    StoreTask(String),
    /// An import or export could not go on (a file, or a queued import that cannot be
    /// uploaded).
    #[error("{0}")]
    Transfer(String),
    #[error(
        "account {0} encrypts mail by default: turn Encrypt on, or turn it off yourself to send \
         this message unencrypted"
    )]
    UnencryptedNotChosen(String),
    #[error("sending failed: {reason}")]
    Smtp { reason: String, permanent: bool },
    /// The SMTP server put this one message off (a 4xx answer to its sender, a recipient or the
    /// message itself): it was not taken and is sent again later; other mail may go meanwhile.
    #[error("sending failed: {0}")]
    MailDeferred(String),
    /// The connection broke after the message was handed to the SMTP server: it may have been
    /// sent, so it is never sent again unasked.
    #[error("{0}; send it again only if the recipients did not get it")]
    SendInterrupted(String),
    #[error("account {0} has no SMTP server or sender address")]
    NotSendingAccount(String),
    #[error(transparent)]
    Compose(#[from] hermod_mime::ComposeError),
    #[error("the message was sent, but account {0} has no Sent mailbox to keep a copy in")]
    NoSentMailbox(String),
    #[error("{0}")]
    InvalidAddress(String),
    #[error("finding the server settings failed: {0}")]
    Discovery(String),
    #[error(
        "the message was moved to {0} before this change, and the server did not say where it \
         is now; repeat the change once it shows up there"
    )]
    MovedOutOfReach(String),
    #[error("account {0} has no Drafts mailbox to keep drafts in")]
    NoDraftsMailbox(String),
    #[error("message {0} is not in a Drafts mailbox")]
    NotADraft(MessageId),
    #[error("too late to undo: the change is already on its way to the server")]
    TooLateToUndo,
    #[error("account {account} has no {role} mailbox")]
    NoRoleMailbox { account: String, role: &'static str },
    #[error("no failed outgoing message {0}")]
    UnknownFailedMail(i64),
    #[error("{0:?} is not a flag Hermod can set")]
    InvalidFlag(String),
    #[error("encrypted mail cannot be edited; send it again unchanged or discard it")]
    EncryptedFailedMail,
    #[error("OpenPGP/S/MIME: {0}")]
    Crypto(#[from] hermod_gpg::GpgError),
    #[error("{}", no_crypto(*.0))]
    NoCrypto(hermod_protocol::ProtectionScheme),
    #[error("{0}")]
    OwnKey(String),
    /// The account has no own key or certificate of the scheme at all (none configured, none
    /// with the sender address): it cannot sign, but can encrypt to the recipients only.
    #[error("{0}")]
    NoOwnKey(String),
    #[error("DKIM/DMARC check: {0}")]
    Authentication(String),
    #[error("encryption keys need your attention: {0}")]
    RecipientKeys(String),
    #[error("{fingerprint} is not a usable key for {address}")]
    UnusableKey {
        address: String,
        fingerprint: String,
    },
    #[error("look up the key for {0} again; it is no longer known")]
    UnknownFoundKey(String),
    #[error("a queued change cannot be read: {0}")]
    BadQueueEntry(#[from] serde_json::Error),
    #[error(transparent)]
    Backend(#[from] hermod_core::collections::BackendError),
    #[error("{0}")]
    InvalidContact(String),
    #[error("{0}")]
    InvalidEvent(String),
    /// An invitation cannot be answered or applied, and why.
    #[error("{0}")]
    Invitation(String),
    /// A change to a contact or event cannot be made or settled, and why.
    #[error("{0}")]
    DavChange(String),
    /// Encrypted mail that is not decrypted (yet), and why.
    #[error("the message is still encrypted: {0}")]
    StillEncrypted(String),
    #[error("message {0} has no such attachment")]
    UnknownAttachment(MessageId),

    /// Some address books or calendars failed to sync; the others were synced.
    #[error("{names} could not be synced: {first}")]
    CollectionsFailed { names: String, first: String },
    /// An address book or calendar is not switched off: changes made here have not reached
    /// the server yet, and switching it off would delete them.
    #[error(
        "{name} has changes that have not reached the server yet. Hermod switches it off once \
         they are sent: sync the account when the server can be reached, or settle the \
         changes waiting in {settled_in}, then try again."
    )]
    CollectionHasChanges {
        name: String,
        settled_in: &'static str,
    },
    /// No address book or calendar of the account has that URL.
    #[error("{account} has no {kind} at {href}")]
    UnknownCollection {
        account: String,
        kind: &'static str,
        href: String,
    },
    /// The address book or calendar cannot be the default, and why.
    #[error("{0}")]
    NoDefault(String),
    /// A search request the engine cannot run (a cursor from elsewhere, an unknown scope).
    #[error("invalid search: {0}")]
    InvalidSearch(String),
    /// A folder cannot be created, renamed or deleted, and why.
    #[error("{0}")]
    Folder(String),
    /// Settings the engine cannot take, and why.
    #[error("{0}")]
    InvalidSettings(String),
    /// The data directory is being moved: nothing starts until Hermod restarts on it.
    #[error("Hermod is moving its mail data; it restarts when the move is done")]
    Relocating,
}

impl Error {
    /// Whether retrying later may succeed (the network, the server or the store had a
    /// problem), as opposed to the server refusing this particular change.
    /// The server refused the credentials.
    pub(crate) fn is_authentication_failure(&self) -> bool {
        match self {
            Self::Imap(hermod_imap::ImapError::Login(_)) => true,
            Self::Pop(error) => error.is_authentication_failure(),
            _ => false,
        }
    }

    pub(crate) fn is_transient(&self) -> bool {
        match self {
            Self::Imap(error) => !matches!(
                error,
                hermod_imap::ImapError::CommandFailed { .. }
                    | hermod_imap::ImapError::Tls(_)
                    | hermod_imap::ImapError::NotLoopback(_)
                    | hermod_imap::ImapError::InvalidFlag(_)
                    | hermod_imap::ImapError::InvalidMailboxName
                    | hermod_imap::ImapError::InvalidSearchText(_)
            ),
            Self::Pop(error) => error.is_transient(),
            Self::Backend(error) => error.is_transient(),
            Self::Smtp { permanent, .. } => !permanent,
            Self::MailDeferred(_)
            | Self::Store(_)
            | Self::StoreTask(_)
            | Self::Keyring(_)
            | Self::Password { .. }
            | Self::ActorStopped(_) => true,
            _ => false,
        }
    }
}

fn no_crypto(scheme: hermod_protocol::ProtectionScheme) -> &'static str {
    match scheme {
        hermod_protocol::ProtectionScheme::OpenPgp => {
            "GnuPG (gpg) was not found; install it to sign and encrypt mail with OpenPGP"
        }
        hermod_protocol::ProtectionScheme::Smime => {
            "GnuPG's gpgsm was not found; install it to sign and encrypt mail with S/MIME"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mail that may have reached the server is parked for the user, never queued again.
    #[test]
    fn an_interrupted_send_is_not_retried() {
        assert!(!Error::SendInterrupted("reset".to_owned()).is_transient());
    }

    #[test]
    fn tls_failures_are_not_retried_silently() {
        assert!(!Error::Imap(ImapError::Tls("invalid peer certificate".to_owned())).is_transient());
        let network = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert!(Error::Imap(ImapError::Io(network)).is_transient());
    }
}
