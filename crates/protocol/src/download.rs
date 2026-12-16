//! What Hermod downloads from an IMAP server (per account, with overrides per folder), what
//! the stored mail takes on disk, and dropping bodies to free space. The options are stored in
//! the accounts file as `[[download]]` entries and edited in Settings.

use crate::SearchScope;
use serde::{Deserialize, Serialize};

/// Whether new mail is downloaded with its body or by its header only (the body is fetched
/// when the message is read).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BodyDownload {
    #[default]
    Full,
    Headers,
}

/// Which bodies are downloaded with the mail. The rest is stored by its header, and its body
/// is downloaded when it is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadPolicy {
    #[serde(default)]
    pub bodies: BodyDownload,
    /// Bodies only of mail younger than this many days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_days: Option<u32>,
    /// Bodies only of mail up to this many KB (1024 bytes) on the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_size_kb: Option<u32>,
}

/// Seconds of a day, for [`DownloadPolicy::max_age_days`].
const DAY: i64 = 86_400;

impl DownloadPolicy {
    /// Everything is downloaded (the default).
    pub fn is_full(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the body of a message of `size` bytes that arrived at `arrived` (Unix seconds;
    /// None: unknown, taken as new) is downloaded with it at `now`.
    pub fn wants_body(&self, size: u64, arrived: Option<i64>, now: i64) -> bool {
        self.bodies == BodyDownload::Full
            && size <= self.max_size()
            && arrived.is_none_or(|arrived| arrived >= self.oldest(now))
    }

    /// The largest message whose body is downloaded, in bytes.
    pub fn max_size(&self) -> u64 {
        self.max_size_kb.map_or(u64::MAX, |kilobytes| {
            u64::from(kilobytes).saturating_mul(1024)
        })
    }

    /// The oldest arrival time (Unix seconds) whose body is downloaded at `now`.
    pub fn oldest(&self, now: i64) -> i64 {
        self.max_age_days.map_or(i64::MIN, |days| {
            now.saturating_sub(i64::from(days).saturating_mul(DAY))
        })
    }
}

/// The options of one folder that differ from its account's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderDownload {
    /// The folder's name as the server knows it ([`crate::MailboxSummary::name`]).
    pub name: String,
    /// The folder is synced; off, it stays in the folder list (greyed) and is only synced when
    /// it is opened. INBOX is always synced.
    #[serde(default = "synced_by_default")]
    pub sync: bool,
    /// Its own policy instead of the account's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<DownloadPolicy>,
}

fn synced_by_default() -> bool {
    true
}

/// The download options of an IMAP account (`[[download]]`). Changes take effect with the
/// next sync; allowing more downloads the missing bodies newest first, a batch at a time (not
/// those Free space dropped: they come back when read). Allowing less keeps what is stored
/// (Free space drops it).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadOptions {
    /// The account's id.
    pub account: String,
    #[serde(default, skip_serializing_if = "DownloadPolicy::is_full")]
    pub policy: DownloadPolicy,
    /// Folders whose options differ from the account's.
    #[serde(default, rename = "folder", skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<FolderDownload>,
}

impl DownloadOptions {
    /// The options of a folder: its own, else the account's.
    pub fn folder(&self, name: &str) -> Option<&FolderDownload> {
        self.folders.iter().find(|folder| folder.name == name)
    }

    /// Whether the folder `name` is synced (INBOX always is).
    pub fn syncs(&self, name: &str) -> bool {
        name.eq_ignore_ascii_case("INBOX") || self.folder(name).is_none_or(|folder| folder.sync)
    }

    /// The policy of the folder `name`.
    pub fn policy(&self, name: &str) -> DownloadPolicy {
        self.folder(name)
            .and_then(|folder| folder.policy)
            .unwrap_or(self.policy)
    }

    /// Nothing differs from the defaults: everything is synced and downloaded.
    pub fn is_default(&self) -> bool {
        self.policy.is_full()
            && self
                .folders
                .iter()
                .all(|folder| folder.sync && folder.policy.is_none_or(|policy| policy.is_full()))
    }
}

/// What the mail of an account takes in the store.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountStorage {
    pub account: String,
    /// The account's share of the database (index, search index), estimated by its part of
    /// all stored messages.
    pub database_bytes: u64,
    /// The stored messages (blobs).
    pub blob_bytes: u64,
    /// Messages stored with their body.
    pub full_messages: u64,
    /// Messages stored by their header only.
    pub headers_only: u64,
    /// POP3 mail exists nowhere else: Free space never drops any.
    pub local: bool,
}

/// Which bodies Free space drops: of mail older than some days or larger than some KB (either
/// is enough; at least one must be given).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreeSpaceRequest {
    pub account: String,
    #[serde(default)]
    pub older_than_days: Option<u32>,
    #[serde(default)]
    pub larger_than_kb: Option<u32>,
}

/// What Free space drops (asked before) or dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreeSpace {
    /// Messages that become headers-only.
    pub messages: u64,
    /// Bytes of bodies freed (an estimate before: a blob that another message shares stays).
    pub bytes: u64,
}

/// What compacting the database did: the bytes its files took before and after.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseCompaction {
    pub before_bytes: u64,
    pub after_bytes: u64,
}

/// A search on the IMAP servers themselves (`UID SEARCH`), for mail whose body is not stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSearchRequest {
    /// As typed, see [`crate::ParsedQuery::parse`]; free text searches header and body.
    pub query: String,
    #[serde(default)]
    pub scope: SearchScope,
}

/// What a search on the servers found among the stored mail.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSearchResult {
    /// The stored messages the servers found, newest first.
    pub messages: Vec<crate::MessageSummary>,
    /// Accounts that could not be searched (offline, POP3), with why.
    pub failed: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_policy_downloads_young_and_small_bodies_only() {
        let now = 100 * DAY;
        let full = DownloadPolicy::default();
        assert!(full.is_full() && full.wants_body(u64::MAX, Some(0), now));
        let limited = DownloadPolicy {
            bodies: BodyDownload::Full,
            max_age_days: Some(30),
            max_size_kb: Some(100),
        };
        assert!(limited.wants_body(100 * 1024, Some(now - 30 * DAY), now));
        assert!(!limited.wants_body(100 * 1024 + 1, Some(now), now));
        assert!(!limited.wants_body(10, Some(now - 30 * DAY - 1), now));
        assert!(
            limited.wants_body(10, None, now),
            "unknown arrival counts as new"
        );
        let headers = DownloadPolicy {
            bodies: BodyDownload::Headers,
            ..DownloadPolicy::default()
        };
        assert!(!headers.wants_body(1, Some(now), now));
    }

    #[test]
    fn folders_take_the_account_policy_unless_they_have_their_own() {
        let own = DownloadPolicy {
            bodies: BodyDownload::Headers,
            ..DownloadPolicy::default()
        };
        let options = DownloadOptions {
            account: "work".to_owned(),
            policy: DownloadPolicy {
                max_size_kb: Some(5),
                ..DownloadPolicy::default()
            },
            folders: vec![
                FolderDownload {
                    name: "Archive".to_owned(),
                    sync: false,
                    policy: None,
                },
                FolderDownload {
                    name: "INBOX".to_owned(),
                    sync: false,
                    policy: Some(own),
                },
            ],
        };
        assert!(!options.syncs("Archive"));
        assert!(options.syncs("INBOX"), "INBOX is always synced");
        assert!(options.syncs("Sent"));
        assert_eq!(options.policy("INBOX"), own);
        assert_eq!(options.policy("Archive").max_size_kb, Some(5));
        assert!(!options.is_default());
        assert!(
            DownloadOptions {
                account: "work".to_owned(),
                ..DownloadOptions::default()
            }
            .is_default()
        );
    }
}

/// Where the mail data (index, messages, reminders) lives, shown in Settings > Storage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataLocation {
    /// The folder in use.
    pub path: String,
    /// The platform's folder, used unless another is chosen.
    pub default_path: String,
    /// `HERMOD_DATA_DIR` names the folder: it wins over a chosen one, so moving is off.
    pub overridden: bool,
    /// The folder Hermod uses from its next start, if that is another one (a move whose
    /// restart has not happened).
    pub next: Option<String>,
    /// The copy the last move left behind, until it is removed.
    pub previous: Option<String>,
    /// The words of the action that shows the folder ("Show in Finder").
    pub reveal_label: String,
}

/// A folder chosen to move the mail data to, checked; the move names it by `token`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataDirTarget {
    pub token: u64,
    pub path: String,
    /// It holds Hermod data already: it can be used as it is instead of the data in use.
    pub existing: bool,
    /// What a copy of the mail data takes.
    pub required_bytes: u64,
    /// The free space there.
    pub free_bytes: u64,
    /// When the Hermod data there last changed (Unix seconds), if it holds some.
    pub target_modified: Option<i64>,
    /// When the data in use last changed (Unix seconds).
    pub current_modified: Option<i64>,
}

/// What a move does with the chosen folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DataDirMoveMode {
    /// Copies the data into the empty folder.
    #[default]
    Copy,
    /// Replaces the Hermod data in the folder by a fresh copy (only Hermod's files go).
    Replace,
    /// Uses the Hermod data in the folder as it is; the data in use is left where it is.
    UseExisting,
}

/// How far a move of the mail data has got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataDirMoveProgress {
    pub copied_bytes: u64,
    pub total_bytes: u64,
}

/// A move of the mail data that is done: Hermod restarts on the new folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataDirMoved {
    pub path: String,
    /// False only in the demo, which does not restart.
    pub restarting: bool,
}
