//! Domain types the IMAP session hands to the sync engine.
//!
//! The shared mail types (UID, UIDVALIDITY, modseq, flags) come from `hermod-core`.

pub use hermod_core::{Flags, ModSeq, Uid, UidValidity};
use std::ops::RangeInclusive;

/// Special use of a mailbox (RFC 6154, `Important` RFC 8457), as announced by LIST.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpecialUse {
    All,
    Archive,
    Drafts,
    Flagged,
    Important,
    Junk,
    Sent,
    Trash,
}

/// A mailbox as reported by LIST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxInfo {
    /// Name as the server sent it (modified UTF-7); pass it back unchanged to select.
    pub name: String,
    /// The name decoded from modified UTF-7 for display, e.g. `Entwürfe`.
    pub display_name: String,
    pub delimiter: Option<String>,
    /// False for `\Noselect` / `\NonExistent` entries, which only structure the hierarchy.
    pub selectable: bool,
    pub special_use: Option<SpecialUse>,
}

/// What the client remembers about a mailbox from the last sync; enables QRESYNC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownMailboxState {
    pub uid_validity: UidValidity,
    pub highest_modseq: ModSeq,
}

/// Flags (and the modification sequence, if CONDSTORE is active) of one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageFlags {
    pub uid: Uid,
    pub flags: Flags,
    pub modseq: Option<ModSeq>,
}

/// State of a mailbox after EXAMINE, plus the changes QRESYNC reported on the way.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MailboxStatus {
    pub uid_validity: Option<UidValidity>,
    pub uid_next: Option<Uid>,
    /// None if the server does not support CONDSTORE or reported `NOMODSEQ`.
    pub highest_modseq: Option<ModSeq>,
    pub message_count: u32,
    /// UID ranges expunged since the known state (QRESYNC only). The server may include UIDs
    /// the client never saw, so intersect with the known UIDs instead of expanding the ranges.
    pub vanished: Vec<RangeInclusive<Uid>>,
    /// Messages whose flags changed since the known state (QRESYNC only).
    pub changed: Vec<MessageFlags>,
    /// The flags a STORE changes for good (`PERMANENTFLAGS`, may hold `\*` for "any keyword");
    /// None if the server did not say, which means all of them.
    pub permanent_flags: Option<Flags>,
}

impl MailboxStatus {
    /// Whether a STORE of `flag` lasts beyond the session (see [`Self::permanent_flags`]).
    pub fn keeps_flag(&self, flag: &str) -> bool {
        self.permanent_flags.as_ref().is_none_or(|permanent| {
            permanent.contains(flag) || (!flag.starts_with('\\') && permanent.contains("\\*"))
        })
    }
}

/// Result of a flag fetch: the messages, and with QRESYNC the UIDs expunged meanwhile.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FlagFetch {
    pub messages: Vec<MessageFlags>,
    /// See [`MailboxStatus::vanished`].
    pub vanished: Vec<RangeInclusive<Uid>>,
}

/// The complete RFC 822 bytes of one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMessage {
    pub uid: Uid,
    /// IMAP INTERNALDATE (when the server received the message) as Unix seconds.
    pub internal_date: Option<i64>,
    pub bytes: Vec<u8>,
}

/// The size of one message as the server reports it (`RFC822.SIZE`), before downloading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageSize {
    pub uid: Uid,
    /// Bytes of the whole message.
    pub size: u32,
    /// Its INTERNALDATE (arrival) as Unix seconds, if the server sent a valid one.
    pub internal_date: Option<i64>,
}

/// One criterion of a search on the server (`UID SEARCH`); a message must meet all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchKey {
    /// The text in the header or the body.
    Text(String),
    From(String),
    /// The text in To or Cc (the search asks for either).
    To(String),
    Subject(String),
    Unseen,
    Flagged,
    /// Arrived on the day (UTC) of these Unix seconds or later.
    Since(i64),
    /// Arrived before the day (UTC) of these Unix seconds.
    Before(i64),
}

/// Why an IDLE wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleOutcome {
    /// The server reported a change in the selected mailbox.
    Changed,
    /// Nothing happened within the timeout; the caller should re-IDLE (RFC 2177: < 29 min).
    TimedOut,
}

/// Whether a STORE adds flags to a message or removes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagAction {
    Add,
    Remove,
}

/// What the server answered to a STORE.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoreOutcome {
    /// The new flags (and modseq with CONDSTORE) the server reported for the messages.
    pub updated: Vec<MessageFlags>,
    /// The messages whose `UNCHANGEDSINCE` condition failed (RFC 7162 `MODIFIED`): they
    /// changed on the server since that modseq and nothing was stored for them.
    pub modified: Vec<Uid>,
}
