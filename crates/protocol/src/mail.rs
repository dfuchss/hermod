//! Mail data the UI shows and the events of the sync engine.
//!
//! IDs are plain values here (the UI does not link the core crate): account ids are strings,
//! mailbox and message ids are the store's numeric ids.

use serde::{Deserialize, Serialize};

/// A configured account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSummary {
    pub id: String,
    pub username: String,
    pub host: String,
}

/// The add-account form of the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAccount {
    /// Short name of the account, e.g. `work`.
    pub id: String,
    pub host: String,
    pub port: u16,
    /// STARTTLS on a plain connection instead of TLS from the first byte.
    pub starttls: bool,
    pub username: String,
    pub password: String,
}

/// Result of adding an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedAccount {
    pub account: AccountSummary,
    /// Why the password could not be stored in the OS keyring; it is then kept for this
    /// session only and asked for again after a restart.
    pub keyring_error: Option<String>,
}

/// A mailbox of an account as stored offline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxSummary {
    pub id: i64,
    pub account: String,
    /// Name as the server knows it (modified UTF-7); use it to address the mailbox.
    pub name: String,
    /// The name decoded for display, e.g. `Entwürfe`.
    pub display_name: String,
    /// Hierarchy delimiter of the name, e.g. `/` in `Archive/2026`; None for a flat name.
    pub delimiter: Option<String>,
    pub message_count: u64,
}

/// One line of a message list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSummary {
    pub id: i64,
    pub subject: Option<String>,
    pub from: Option<String>,
    /// `Date` header as Unix seconds, else the server's receive time.
    pub date: i64,
    /// IMAP flags such as `\Seen`.
    pub flags: Vec<String>,
    pub size: u64,
}

/// An attachment as listed in the reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentSummary {
    pub filename: Option<String>,
    pub mime_type: String,
    pub size: usize,
}

/// A message prepared for the reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayMessage {
    pub id: i64,
    pub subject: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub cc: Option<String>,
    pub date: Option<i64>,
    pub body_text: String,
    /// Sanitised HTML for a sandboxed iframe, if the message has an HTML body.
    pub sanitized_html: Option<String>,
    pub attachments: Vec<AttachmentSummary>,
    /// The body is encrypted and not readable yet.
    pub encrypted: bool,
}

/// What one mailbox sync changed in the offline store.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncCounts {
    pub new_messages: u32,
    pub flag_changes: u32,
    pub removed: u32,
    /// UIDVALIDITY changed: the mailbox was dropped and downloaded again.
    pub reset: bool,
}

/// Progress of the sync engine, broadcast to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EngineEvent {
    SyncStarted {
        account: String,
    },
    MailboxSynced {
        account: String,
        mailbox: String,
        counts: SyncCounts,
    },
    SyncFinished {
        account: String,
    },
    SyncFailed {
        account: String,
        error: String,
    },
    /// The IDLE connection failed; it reconnects after a pause, polling continues meanwhile.
    IdleFailed {
        account: String,
        error: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_events_are_tagged_by_kind() {
        let event = EngineEvent::SyncFinished {
            account: "work".to_owned(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(json, r#"{"kind":"sync-finished","account":"work"}"#);
        assert_eq!(serde_json::from_str::<EngineEvent>(&json).unwrap(), event);
    }
}
