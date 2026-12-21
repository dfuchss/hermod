//! Importing and exporting mail (.eml and mbox files) and the settings.

use serde::{Deserialize, Serialize};

/// How far an import or export is, sent while it runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferProgress {
    /// Bytes read (import) or messages written (export) so far.
    pub done: u64,
    /// Of this many: the size of the files, or the messages of the folder.
    pub total: u64,
    /// Messages handled so far.
    pub messages: u32,
}

/// What removing an account is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemovalStep {
    /// Deleting the account's messages from the store, in batches.
    Messages,
    /// Deleting what is left of the account's rows (queued changes, drafts, calendars, ...).
    Records,
    /// Deleting the files of mail nothing refers to any more.
    Blobs,
    /// Deleting the password from the keyring.
    Password,
}

/// How far removing an account is, sent while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovalProgress {
    pub step: RemovalStep,
    /// Messages deleted ([`RemovalStep::Messages`]) or files deleted ([`RemovalStep::Blobs`])
    /// so far; 0 in the other steps.
    pub done: u64,
    /// Of this many (0 in the steps that do not count).
    pub total: u64,
}

/// Why a message of an import was not added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportIssueKind {
    /// The folder has a message with its Message-ID already (or an earlier one of the import).
    Duplicate,
    /// Marked deleted in the file (`X-Status: D`, Thunderbird's expunged mark).
    Skipped,
    /// Too large, not a mail message, or not storable.
    Failed,
}

/// One message an import left out, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportIssue {
    /// The file's name (without its folder).
    pub file: String,
    /// The message's place in the file, from 1.
    pub message: u32,
    pub subject: Option<String>,
    pub kind: ImportIssueKind,
    pub reason: String,
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub imported: u32,
    pub duplicates: u32,
    pub skipped: u32,
    pub failed: u32,
    /// Folders the import created (a folder tree import).
    #[serde(default)]
    pub folders: u32,
    /// The folder tree was a whole mailbox and went into the account's own folders (its
    /// Inbox into the Inbox, its Sent into Sent, ...) instead of a folder of its own.
    #[serde(default)]
    pub merged: bool,
    /// The first issues (at most [`ImportReport::MAX_ISSUES`]), in file order.
    pub issues: Vec<ImportIssue>,
    /// Stopped by the user; what was imported until then stays.
    pub cancelled: bool,
    /// The messages are queued for the IMAP server and go up in the background.
    pub uploading: bool,
    /// Why the import stopped early; what it imported before stays (a folder tree import).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ImportReport {
    /// The most issues a report lists; the counts include them all.
    pub const MAX_ISSUES: usize = 500;
}

/// A message as text for the source view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSource {
    pub text: String,
    /// The text is not the whole message: cut at the size limit.
    pub cut: bool,
    /// Only the start (or a stand-in) of the message is stored here.
    pub partial: bool,
}

/// What an export wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    pub messages: u32,
    /// Messages left out because only their header is stored (too large to download, or kept
    /// so by the download options or Free space).
    pub skipped: u32,
    /// The first of them (at most [`ExportReport::MAX_SKIPPED`]), by subject.
    pub skipped_subjects: Vec<String>,
    /// Stopped by the user: no file was written.
    pub cancelled: bool,
}

impl ExportReport {
    /// The most skipped messages a report names; the count includes them all.
    pub const MAX_SKIPPED: usize = 500;
}

/// What importing a settings file would do with one account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SettingsChange {
    /// A new account.
    Create,
    /// An account with this id exists and gets the file's settings.
    Update,
    /// An account with this id has the same settings.
    Unchanged,
    /// Left out: see [`AccountChange::reason`].
    Refused,
}

/// One account of a settings file, as the preview shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountChange {
    pub id: String,
    /// `IMAP`, `POP3` or `DAV`.
    pub kind: String,
    /// The user and server, e.g. `ada@imap.example.org`, and the sending server if it is
    /// another host.
    pub server: String,
    pub change: SettingsChange,
    /// Why it is refused, or what else matters (its security settings are not taken over).
    pub reason: Option<String>,
    /// Servers of a new account outside its address's domain: it is imported only if the user
    /// chooses it, trusting them with its password (as when adding an account).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreign_hosts: Vec<String>,
}

/// What importing a settings file would do; nothing is changed yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsPreview {
    /// The file to import, read once more when the import is applied. A handle, not a path
    /// the UI chose: the backend keeps the file it read.
    pub token: u64,
    pub accounts: Vec<AccountChange>,
    /// Named signatures in the file that are new here.
    pub new_signatures: Vec<String>,
    /// The file has preferences (appearance, reading, compose, undo, notifications).
    pub has_preferences: bool,
}

/// What the user chose to import from a previewed settings file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsImport {
    pub token: u64,
    /// Ids of the accounts to create or update.
    pub accounts: Vec<String>,
    /// Add the new signatures and the identities of the chosen accounts.
    pub signatures: bool,
    /// Take over the preferences.
    pub preferences: bool,
}

/// What a settings import did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsImported {
    /// New accounts: each needs its password, which the app asks for.
    pub created: Vec<String>,
    pub updated: Vec<String>,
    /// Accounts that could not be imported, with the reason.
    pub failed: Vec<(String, String)>,
}
