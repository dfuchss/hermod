//! Mail domain types shared by the IMAP client, the store and the engine.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

/// Store-assigned identifier of a mailbox (a folder of one account).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MailboxId(pub i64);

/// Store-assigned identifier of a stored message. Not the `Message-ID` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageId(pub i64);

/// IMAP UID of a message, unique within a mailbox for one [`UidValidity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Uid(pub u32);

/// IMAP UIDVALIDITY of a mailbox; when it changes, all known UIDs are void.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UidValidity(pub u32);

/// IMAP CONDSTORE mod-sequence (RFC 7162, at most 2^63 - 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModSeq(pub u64);

/// IMAP flags and keywords of a message, e.g. `\Seen` or `$Forwarded`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Flags(BTreeSet<String>);

impl Flags {
    pub fn contains(&self, flag: &str) -> bool {
        self.0.contains(flag)
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// Sets (`set`) or clears a flag.
    pub fn set(&mut self, flag: &str, set: bool) {
        if set {
            self.0.insert(flag.to_owned());
        } else {
            self.0.remove(flag);
        }
    }
}

impl<Flag: Into<String>> FromIterator<Flag> for Flags {
    fn from_iter<Iter: IntoIterator<Item = Flag>>(flags: Iter) -> Self {
        Self(flags.into_iter().map(Into::into).collect())
    }
}

impl fmt::Display for MailboxId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl fmt::Display for MessageId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl fmt::Display for Uid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_are_a_deduplicated_set() {
        let flags: Flags = ["\\Seen", "\\Flagged", "\\Seen"].into_iter().collect();
        assert!(flags.contains("\\Seen"));
        assert_eq!(flags.iter().collect::<Vec<_>>(), ["\\Flagged", "\\Seen"]);
    }

    #[test]
    fn flags_are_set_and_cleared() {
        let mut flags = Flags::default();
        flags.set("\\Seen", true);
        flags.set("\\Flagged", true);
        flags.set("\\Seen", false);
        assert_eq!(flags.iter().collect::<Vec<_>>(), ["\\Flagged"]);
    }

    #[test]
    fn uid_serializes_as_plain_number() {
        assert_eq!(serde_json::to_string(&Uid(42)).unwrap(), "42");
    }
}
