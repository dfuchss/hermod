//! Mail data the UI shows and the events of the sync engine.
//!
//! IDs are plain values here (the UI does not link the core crate): account ids are strings,
//! mailbox and message ids are the store's numeric ids.

use serde::{Deserialize, Serialize};

/// The outer subject of a message whose header fields are encrypted (RFC 9788, `hcp_baseline`):
/// the list shows it as a placeholder, the reader the decrypted subject.
pub const OBSCURED_SUBJECT: &str = "[...]";

/// Whether `subject`, the outer one of an encrypted message, only stands for the encrypted one:
/// [`OBSCURED_SUBJECT`] or Thunderbird's `...`. Only for messages known to be encrypted, as
/// others may well have the subject `...`.
#[must_use]
pub fn is_obscured_subject(subject: &str) -> bool {
    matches!(subject.trim(), OBSCURED_SUBJECT | "...")
}

/// A configured account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSummary {
    pub id: String,
    pub username: String,
    pub host: String,
    /// The sender address; None if the account cannot send (no SMTP server or address).
    pub sender: Option<String>,
    /// The sender's display name, if one is set (with `sender`, the From of its mail).
    #[serde(default)]
    pub sender_name: Option<String>,
    /// Mail comes by POP3 into mailboxes that live only on this machine.
    #[serde(default)]
    pub pop3: bool,
    /// A server is reached without TLS, on this computer only (set in the accounts file for
    /// local test servers): the UI marks the account as an insecure local test connection.
    #[serde(default)]
    pub insecure_local_test: bool,
    /// The addresses it sends from (the default first is not implied: see
    /// [`crate::Identity::default`]); empty if it cannot send.
    #[serde(default)]
    pub identities: Vec<crate::Identity>,
    /// The named signatures (the same for every account), for the compose window's picker;
    /// empty if it cannot send.
    #[serde(default)]
    pub signatures: Vec<crate::Signature>,
    /// Where a signature picked in the compose window goes in an answer that has none yet.
    #[serde(default)]
    pub signature_position: crate::SignaturePosition,
}

/// Which way an account moves in the list of mail accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MoveDirection {
    Up,
    Down,
}

/// What happens to the mail on a POP3 server (see the engine's `PopServer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopOptions {
    /// Keep downloaded mail on the server; off deletes it once it is stored here.
    pub leave_on_server: bool,
    /// With `leave_on_server`: delete it from the server this many days after the download.
    pub delete_after_days: Option<u32>,
    /// With `leave_on_server`: delete it from the server once it is deleted here.
    pub delete_when_deleted_locally: bool,
}

impl Default for PopOptions {
    fn default() -> Self {
        Self {
            leave_on_server: true,
            delete_after_days: None,
            delete_when_deleted_locally: false,
        }
    }
}

/// The add-account form of the UI. `Debug` leaves the password out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAccount {
    /// Short name of the account, e.g. `work`.
    pub id: String,
    /// The incoming server: IMAP, or POP3 if `pop3` is set.
    pub host: String,
    pub port: u16,
    /// STARTTLS on a plain connection instead of TLS from the first byte.
    pub starttls: bool,
    /// A POP3 server with these options instead of an IMAP server.
    #[serde(default)]
    pub pop3: Option<PopOptions>,
    pub username: String,
    pub password: String,
    /// Sender address; empty for an account that only reads mail.
    pub email: String,
    /// Sender name shown to recipients; may be empty.
    pub display_name: String,
    /// SMTP submission server; empty for an account that only reads mail. It logs in with
    /// the same user name and password.
    pub smtp_host: String,
    pub smtp_port: u16,
    /// STARTTLS (port 587) instead of TLS from the first byte (port 465).
    pub smtp_starttls: bool,
    /// The SMTP user name if it is not `username`; empty: the same.
    #[serde(default)]
    pub smtp_username: String,
}

impl std::fmt::Debug for NewAccount {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NewAccount")
            .field("id", &self.id)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("starttls", &self.starttls)
            .field("pop3", &self.pop3)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("email", &self.email)
            .field("display_name", &self.display_name)
            .field("smtp_host", &self.smtp_host)
            .field("smtp_port", &self.smtp_port)
            .field("smtp_starttls", &self.smtp_starttls)
            .field("smtp_username", &self.smtp_username)
            .finish()
    }
}

/// Result of adding an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedAccount {
    pub account: AccountSummary,
    /// Why the password could not be stored in the OS keyring; it is then kept for this
    /// session only and asked for again after a restart.
    pub keyring_error: Option<String>,
}

/// A mail account's server that takes a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoginServer {
    /// IMAP or POP3.
    Incoming,
    /// SMTP.
    Sending,
}

/// Why trying the login of an account that is not added yet failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginFailure {
    pub server: LoginServer,
    /// The server refused the user name or password (else it could not be asked).
    pub refused: bool,
    /// The technical message.
    pub reason: String,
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
    /// RFC 6154 special use, e.g. `\\Trash` or `\\Sent`.
    pub special_use: Option<String>,
    pub message_count: u64,
    /// Messages without `\\Seen`.
    pub unread_count: u64,
    /// The folder is synced; off, the download options leave it out (it is synced when
    /// opened). Its stored mail stays.
    #[serde(default = "synced_by_default")]
    pub synced: bool,
    /// All unread lists its unread mail (it is switched on, and this folder takes part).
    #[serde(default)]
    pub in_all_unread: bool,
}

fn synced_by_default() -> bool {
    true
}

/// One line of a message list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSummary {
    pub id: i64,
    pub subject: Option<String>,
    pub from: Option<String>,
    /// The recipients (`To`), shown instead of the sender in the Sent and Drafts folders.
    #[serde(default)]
    pub to: Option<String>,
    /// `Date` header as Unix seconds, else the server's receive time.
    pub date: i64,
    /// IMAP flags such as `\Seen`.
    pub flags: Vec<String>,
    pub size: u64,
    /// Shown as a paperclip in the list.
    pub has_attachments: bool,
    /// The mailbox it is listed in (where a pending move puts it); the list of search hits
    /// names its folder. None where the sender did not say (older backends, a message window).
    #[serde(default)]
    pub mailbox: Option<i64>,
}

/// What the message list of a mailbox is sorted by.
///
/// The list's correspondent column is saved as [`Self::From`]: in the Sent and Drafts folders
/// it shows the recipients, and the UI asks for [`Self::To`] there, so one saved order fits
/// every folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SortKey {
    /// When the message arrived.
    #[default]
    Date,
    /// The sender's name (else address), ignoring case and accents.
    From,
    /// The first recipient's name (else address), ignoring case and accents.
    To,
    /// The subject without `Re:`, `Fwd:` and the like, ignoring case and accents.
    Subject,
}

impl SortKey {
    /// Every key.
    pub const ALL: [Self; 4] = [Self::Date, Self::From, Self::To, Self::Subject];

    /// The direction a list is first sorted in by this key: newest first; names and subjects
    /// from A to Z.
    #[must_use]
    pub fn descending_first(self) -> bool {
        self == Self::Date
    }
}

/// The order of a mailbox's message list: a key and its direction. Equal keys are ordered by
/// date, newest first, then by id, so the order is the same every time. An order by unread or
/// flagged (saved by earlier versions; filters took their place) reads as the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "StoredSort")]
pub struct MessageSort {
    pub key: SortKey,
    /// Descending: newest first, Z to A.
    pub descending: bool,
}

/// A [`MessageSort`] as saved, also by earlier versions.
#[derive(Deserialize)]
struct StoredSort {
    #[serde(default)]
    key: StoredSortKey,
    #[serde(default = "descending_by_default")]
    descending: bool,
}

/// A [`SortKey`] as saved, with the keys earlier versions offered.
#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredSortKey {
    #[default]
    Date,
    From,
    To,
    Subject,
    Unread,
    Flagged,
}

impl From<StoredSort> for MessageSort {
    fn from(stored: StoredSort) -> Self {
        let key = match stored.key {
            StoredSortKey::Date => SortKey::Date,
            StoredSortKey::From => SortKey::From,
            StoredSortKey::To => SortKey::To,
            StoredSortKey::Subject => SortKey::Subject,
            StoredSortKey::Unread | StoredSortKey::Flagged => return Self::default(),
        };
        Self {
            key,
            descending: stored.descending,
        }
    }
}

fn descending_by_default() -> bool {
    true
}

/// Which messages a mailbox's list shows: every one, or only those with all the marks asked
/// for (unread, flagged, with attachments) and whose sender, recipients or subject hold every
/// word of `text` (the list's quick filter). Not saved: the marks last until the app closes,
/// the text until another folder opens.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageFilter {
    pub unread: bool,
    pub flagged: bool,
    pub attachments: bool,
    /// Words that must each start a word of the sender, the recipients or the subject (in any
    /// case, with or without accents); blank for every message.
    pub text: String,
}

impl MessageFilter {
    /// Whether it lists every message.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.has_marks() && self.text.trim().is_empty()
    }

    /// Whether it asks for a mark (unread, flagged, with attachments).
    #[must_use]
    pub fn has_marks(&self) -> bool {
        self.unread || self.flagged || self.attachments
    }

    /// Whether `summary` has every mark the filter asks for. The text is not checked here: it
    /// does not change with the marks, so a listed message keeps passing it.
    #[must_use]
    pub fn matches(&self, summary: &MessageSummary) -> bool {
        let has = |flag: &str| summary.flags.iter().any(|known| known == flag);
        (!self.unread || !has("\\Seen"))
            && (!self.flagged || has("\\Flagged"))
            && (!self.attachments || summary.has_attachments)
    }
}

impl Default for MessageSort {
    /// Newest first.
    fn default() -> Self {
        Self {
            key: SortKey::Date,
            descending: true,
        }
    }
}

impl MessageSort {
    /// Whether this is the default order, newest first (the accounts file then omits it).
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The order after choosing `key` (a click on its column header): the other direction if
    /// the list is sorted by it already, else its first direction.
    #[must_use]
    pub fn choose(self, key: SortKey) -> Self {
        if key == self.key {
            Self {
                key,
                descending: !self.descending,
            }
        } else {
            Self {
                key,
                descending: key.descending_first(),
            }
        }
    }
}

/// An attachment as listed in the reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentSummary {
    /// The part to fetch it by (`open_attachment`, `save_attachment`).
    pub part: u32,
    pub filename: Option<String>,
    pub mime_type: String,
    pub size: usize,
}

/// One entry of an address header (From, To, Cc) as the message has it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderMailbox {
    /// The display name, if the entry has one.
    pub name: Option<String>,
    /// None for an entry without an address (the name of an empty group).
    pub address: Option<String>,
}

/// A message prepared for the reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayMessage {
    pub id: i64,
    pub account: String,
    /// Server name of the mailbox the message is in.
    pub mailbox: String,
    /// IMAP flags such as `\\Seen`.
    pub flags: Vec<String>,
    pub subject: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub cc: Option<String>,
    /// `from`, `to` and `cc` as entries, split here (groups flattened): the reader acts on the
    /// address an entry shows and never parses the joined text again.
    #[serde(default)]
    pub from_mailboxes: Vec<HeaderMailbox>,
    #[serde(default)]
    pub to_mailboxes: Vec<HeaderMailbox>,
    #[serde(default)]
    pub cc_mailboxes: Vec<HeaderMailbox>,
    pub date: Option<i64>,
    pub body_text: String,
    /// Sanitised HTML for a sandboxed iframe, if the message has an HTML body (or is the
    /// user's own Markdown, see `own_markdown`).
    pub sanitized_html: Option<String>,
    pub attachments: Vec<AttachmentSummary>,
    /// Signature and encryption of the message.
    pub security: crate::MessageSecurity,
    /// Set when subject, sender and recipients above are the protected ones (RFC 9788).
    #[serde(default)]
    pub header_protection: Option<crate::HeaderProtectionSummary>,
    /// DKIM/DMARC of the sending domain, apart from the signature of the person.
    #[serde(default)]
    pub authentication: crate::MessageAuthentication,
    /// The remote images of the HTML and whether they are shown.
    #[serde(default)]
    pub remote_images: crate::RemoteImages,
    /// The sender's address with its domain as the ASCII A-label (`xn--…`), set only when
    /// that domain is not plain ASCII: its letters may imitate another domain (a Cyrillic `а`
    /// in `pаypal.com`). The reader shows this form, with a warning, as links show their host.
    #[serde(default)]
    pub idn_sender: Option<String>,
    /// Set for a message too large to download by itself and not downloaded yet: its size on
    /// the server in bytes. The reader offers to download it instead of showing a body (the
    /// text and the attachments are empty).
    #[serde(default)]
    pub download_size: Option<u64>,
    /// The body is the user's own Markdown, written in Hermod: `sanitized_html` is it rendered
    /// (cleaned like HTML mail), `body_text` its source. The reader shows it formatted.
    #[serde(default)]
    pub own_markdown: bool,
}

/// What a new draft is based on, and how it refers to that message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReplyKind {
    /// To the sender (or `Reply-To`).
    Reply,
    /// To the sender and every recipient except the user.
    ReplyAll,
    /// The message text below a header block, to new recipients.
    Forward,
}

/// A file attached in the compose window.
#[serde_with::serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftAttachment {
    pub filename: String,
    /// `type/subtype`; `application/octet-stream` if unknown.
    pub mime_type: String,
    /// Crosses the IPC bridge as one base64 string: a third larger than the bytes, where a
    /// JSON array of numbers is about four times larger and slow to parse.
    #[serde_as(as = "serde_with::base64::Base64")]
    pub data: Vec<u8>,
}

/// The compose window's fields. Address fields are lists as typed, e.g.
/// `Ann <ann@example.org>, bob@example.org`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeDraft {
    /// The sending account.
    pub account: String,
    /// The identity ([`crate::Identity::email`]) it is from; None: the account's default.
    #[serde(default)]
    pub from: Option<String>,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    /// Markdown; sent as it is as text/plain.
    pub body_markdown: String,
    /// Also send an HTML alternative rendered from the Markdown.
    pub html_alternative: bool,
    /// Message-ID of the message answered, without angle brackets.
    pub in_reply_to: Option<String>,
    /// Message-IDs of the thread, oldest first.
    pub references: Vec<String>,
    pub attachments: Vec<DraftAttachment>,
    /// The message this draft answers or forwards; it is marked `\\Answered` or `$Forwarded`
    /// once the mail is sent.
    #[serde(default)]
    pub original: Option<DraftOrigin>,
    /// The refused mail ([`FailedMail::id`]) this draft is an edit of: sending the draft
    /// discards it, so it cannot also be retried.
    #[serde(default)]
    pub replaces_failed: Option<i64>,
    /// How `sign` and `encrypt` protect the message: PGP/MIME or S/MIME.
    #[serde(default)]
    pub scheme: crate::ProtectionScheme,
    /// Sign with the account's own key or certificate of `scheme`.
    #[serde(default)]
    pub sign: bool,
    /// Encrypt to every recipient and the sender.
    #[serde(default)]
    pub encrypt: bool,
    /// Whether the user turned encryption off themselves.
    #[serde(default)]
    pub encryption_choice: EncryptionChoice,
    /// The saved draft ([`DraftSummary::draft`]) this continues: saving again updates it,
    /// sending removes it.
    #[serde(default)]
    pub draft: Option<i64>,
    /// Where the signature of the text is known from.
    #[serde(default)]
    pub signed: DraftSigned,
}

/// Where the signature of a draft's text is known from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DraftSigned {
    /// Searched for in the text, which a forwarded copy of it can make ambiguous.
    #[default]
    InText,
    /// A fresh reply or forward: the text carries exactly the reply signature of the identity
    /// it is from, where the settings put it (the backend signed it so).
    AsAnswer,
    /// The user's own signature block starts at this delimiter line (`-- `) of the text,
    /// counted from 0 ([`crate::delimiter_start`]): kept with a saved draft, so opened again
    /// a forwarded or quoted copy of the same signature is never taken for it.
    OwnBlock(u32),
    /// The text carries no signature block of the user's own (none was put in, or the user
    /// removed or edited it).
    Unsigned,
}

impl DraftSigned {
    pub fn is_in_text(&self) -> bool {
        *self == Self::InText
    }
}

/// Whether the user decided against encryption of a message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EncryptionChoice {
    /// The account's default applies: an account that encrypts by default encrypts it.
    #[default]
    Automatic,
    /// The user turned encryption off: only then does an account that encrypts by default
    /// send the message unencrypted.
    Unencrypted,
}

impl EncryptionChoice {
    pub fn is_automatic(&self) -> bool {
        *self == Self::Automatic
    }

    /// `Unencrypted` if the user `chose` to send unencrypted.
    pub fn of(chose: bool) -> Self {
        if chose {
            Self::Unencrypted
        } else {
            Self::Automatic
        }
    }
}

/// What a compose window opens with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum ComposeOpen {
    /// A new message, reply or forward with these fields.
    New(Box<ComposeDraft>),
    /// A draft saved on this computer ([`DraftSummary::draft`]).
    Saved(i64),
    /// A draft another client left in the Drafts mailbox ([`DraftSummary::message`]): it is
    /// taken over as a saved draft.
    OnServer(i64),
}

/// What the backend tells a message window about its message, through the channel the page
/// hands over in `message_window_start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum MessageWindowNotice {
    /// The message is no longer where the window opened it: moved, deleted or expunged.
    Gone,
    /// Its flags changed (in another window, or by a sync).
    Flags(Vec<String>),
    /// It is back where the window opened it (a move or delete was undone), with these flags.
    Back(Vec<String>),
}

/// What a message window shows, from `message_window_start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageWindowStart {
    pub message: i64,
    /// The message is no longer where the window opened it.
    pub gone: bool,
}

/// A move or delete a message window made before it closed, for the main window to confirm
/// (with Undo while the action is held).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowAction {
    /// The confirmation, e.g. "Moved to Trash".
    pub text: String,
    /// The action, for `undo_action`.
    pub action: i64,
    pub ids: Vec<i64>,
    /// Undo can take it back.
    pub undoable: bool,
}

/// A contact a message window's address menu opens in the main window ("Add to contacts…",
/// "Edit contact"): a message window has no contacts view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum WindowContact {
    /// A new contact with the name (if any) and the address, in the editor.
    Add {
        name: Option<String>,
        address: String,
    },
    /// The contact with this id, in the editor.
    Edit(i64),
}

/// The state of a compose window's draft after a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftSaved {
    pub draft: i64,
    /// Unix seconds.
    pub saved_at: i64,
    /// Kept encrypted to the sender's own key, here and on the server; without an own key a
    /// draft is kept in plaintext, even one of mail that is encrypted when sent.
    #[serde(default)]
    pub encrypted: bool,
}

/// One entry of the Drafts mailbox: a draft saved on this computer (`draft`), or a copy on
/// the server that no saved draft owns, e.g. one from another client (`message`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftSummary {
    pub draft: Option<i64>,
    pub message: Option<i64>,
    /// None while it is encrypted: shown once it is opened.
    pub subject: Option<String>,
    /// The To addresses as typed (`Name <address>, ...`); empty if encrypted or unset.
    pub to: String,
    /// When it was last saved, Unix seconds.
    pub date: i64,
    pub encrypted: bool,
    pub has_attachments: bool,
}

/// A request to write a message with some fields filled in, e.g. from a `mailto:` link. Address
/// fields are lists as typed, like those of [`ComposeDraft`]; the sending account is chosen by
/// the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeRequest {
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
    /// Message-ID answered, without angle brackets.
    pub in_reply_to: Option<String>,
}

/// The message a reply or forward is based on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftOrigin {
    pub message: i64,
    pub kind: ReplyKind,
    /// The message is encrypted mail: the draft stays encrypted, and the compose window warns
    /// before the answer is sent unencrypted.
    #[serde(default)]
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

/// One message of an [`EngineEvent::NewMail`]: what a notification may show. Never body text,
/// and never anything decrypted: only the headers the index holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewMailItem {
    /// [`MessageSummary::id`] of the message.
    pub id: i64,
    pub from: String,
    pub subject: String,
}

/// How an account's connection to its server is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectionState {
    Online,
    Connecting,
    /// Unreachable; tried again after a pause that grows with each failure.
    Offline,
    /// The server refused the credentials; not tried again until they change.
    AuthFailed,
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
    /// Unread mail arrived in an INBOX since the last sync: by IDLE, polling or a POP3 poll.
    /// Never sent for the first sync of a mailbox, a re-download after UIDVALIDITY changed,
    /// other mailboxes (so not for sent mail or drafts), messages already read or mail that
    /// arrived well before the previous sync (moved into INBOX from another mailbox).
    NewMail {
        account: String,
        mailbox: String,
        messages: Vec<NewMailItem>,
    },
    SyncFinished {
        account: String,
    },
    SyncFailed {
        account: String,
        error: String,
    },
    /// The account's connection changed state. `retry_seconds`: when an offline connection is
    /// tried again.
    ConnectionChanged {
        account: String,
        state: ConnectionState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_seconds: Option<u64>,
    },
    /// The IDLE connection failed; it reconnects after a pause, polling continues meanwhile.
    IdleFailed {
        account: String,
        error: String,
    },
    /// The server refused a queued local change; it was dropped (a moved or deleted message
    /// shows again).
    OperationFailed {
        account: String,
        error: String,
    },
    /// One POP3 message was not downloaded; the others were. Either the server refused to send
    /// it (the next poll tries it again), or it is larger than Hermod takes (it stays on the
    /// server, is reported only once and never deleted there).
    DownloadFailed {
        account: String,
        error: String,
    },
    /// A queued message went out by SMTP.
    MessageSent {
        account: String,
    },
    /// The SMTP server refused a queued message for good; it stays in the outbox as failed
    /// mail ([`FailedMail`]) to retry, edit or discard.
    SendFailed {
        account: String,
        error: String,
    },
    /// An address book of a DAV account was synced.
    ContactsSynced {
        account: String,
        address_book: String,
        counts: crate::ItemCounts,
    },
    /// A calendar of a DAV account was synced.
    CalendarSynced {
        account: String,
        calendar: String,
        counts: crate::ItemCounts,
    },
    /// Every address book and calendar of a DAV account was synced.
    DavSyncFinished {
        account: String,
    },
    /// One address book or calendar of an account failed to sync; the others were synced,
    /// and the next sync tries it again.
    CollectionSyncFailed {
        account: String,
        collection: String,
        error: String,
    },
    /// The sync of a DAV account failed; the next one tries again.
    DavSyncFailed {
        account: String,
        error: String,
    },
    /// The discovery of a DAV account leads to another host (`to`, a URL), which the user has
    /// to confirm before the login goes there ([`Engine::confirm_dav_redirect`]); `from` is the
    /// host entered. The sync did not run.
    DavRedirected {
        account: String,
        from: String,
        to: String,
    },
    /// Waiting changes to contacts or events of a DAV account reached the server.
    DavChangesSaved {
        account: String,
        saved: u32,
    },
    /// A change to a contact or event was not taken by the server (it changed there, or
    /// refused it); it waits for the user's choice.
    DavConflict {
        account: String,
        title: String,
    },
    /// A mail rule was turned off: `reason` says why (its folder was deleted, say).
    RuleDisabled {
        rule: String,
        reason: String,
    },
    /// The rules could not run on new mail of the account; the mail stays where it arrived.
    RulesFailed {
        account: String,
        error: String,
    },
    /// Reminders (alarms) of calendar events came due: one per occurrence, each only once,
    /// also across restarts.
    EventReminders {
        reminders: Vec<crate::EventReminder>,
    },
}

/// Outgoing mail the SMTP server refused; kept until the user retries or discards it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedMail {
    pub id: i64,
    pub account: String,
    pub subject: Option<String>,
    pub recipients: Vec<String>,
    /// Why the server refused it.
    pub error: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_click_flips_the_sort_and_another_key_starts_in_its_own_direction() {
        let newest = MessageSort::default();
        assert!(newest.is_default());
        assert_eq!(newest.key, SortKey::Date);
        assert!(newest.descending);
        let oldest = newest.choose(SortKey::Date);
        assert!(!oldest.descending);
        assert!(!oldest.is_default());
        let by_subject = oldest.choose(SortKey::Subject);
        assert_eq!(
            by_subject,
            MessageSort {
                key: SortKey::Subject,
                descending: false
            }
        );
        assert!(by_subject.choose(SortKey::Subject).descending);
        assert!(by_subject.choose(SortKey::Date).descending, "newest first");
        assert!(!by_subject.choose(SortKey::From).descending, "A to Z");
        assert!(!by_subject.choose(SortKey::To).descending, "A to Z");
    }

    #[test]
    fn an_order_by_unread_or_flagged_of_old_reads_as_newest_first() {
        for key in ["unread", "flagged"] {
            for descending in [true, false] {
                let old = serde_json::json!({"key": key, "descending": descending});
                assert_eq!(
                    serde_json::from_value::<MessageSort>(old).unwrap(),
                    MessageSort::default(),
                    "{key} {descending}"
                );
            }
        }
        let to = MessageSort {
            key: SortKey::To,
            descending: false,
        };
        let json = serde_json::to_value(to).unwrap();
        assert_eq!(json, serde_json::json!({"key": "to", "descending": false}));
        assert_eq!(serde_json::from_value::<MessageSort>(json).unwrap(), to);
        assert!(serde_json::from_value::<MessageSort>(serde_json::json!({"key": "size"})).is_err());
    }

    fn summary(flags: &[&str], has_attachments: bool) -> MessageSummary {
        MessageSummary {
            id: 1,
            subject: None,
            from: None,
            to: None,
            date: 0,
            flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
            size: 0,
            has_attachments,
            mailbox: None,
        }
    }

    #[test]
    fn a_filter_lists_what_has_every_mark_it_asks_for() {
        let unread = summary(&[], false);
        let read_flagged = summary(&["\\Seen", "\\Flagged"], true);
        let all = MessageFilter::default();
        assert!(all.is_empty());
        assert!(all.matches(&unread) && all.matches(&read_flagged));
        let only_unread = MessageFilter {
            unread: true,
            ..MessageFilter::default()
        };
        assert!(!only_unread.is_empty());
        assert!(only_unread.matches(&unread));
        assert!(!only_unread.matches(&read_flagged));
        let flagged_with_attachments = MessageFilter {
            flagged: true,
            attachments: true,
            ..MessageFilter::default()
        };
        assert!(flagged_with_attachments.matches(&read_flagged));
        assert!(!flagged_with_attachments.matches(&unread));
        assert!(
            !MessageFilter {
                unread: true,
                flagged: true,
                attachments: true,
                ..MessageFilter::default()
            }
            .matches(&read_flagged)
        );
        let blank_text = MessageFilter {
            text: "  ".to_owned(),
            ..MessageFilter::default()
        };
        assert!(blank_text.is_empty());
        let only_text = MessageFilter {
            text: "mara".to_owned(),
            ..MessageFilter::default()
        };
        assert!(!only_text.is_empty() && !only_text.has_marks());
        assert!(flagged_with_attachments.has_marks());
        assert_eq!(
            serde_json::from_value::<MessageFilter>(serde_json::json!({"flagged": true})).unwrap(),
            MessageFilter {
                flagged: true,
                ..MessageFilter::default()
            }
        );
        assert_eq!(
            serde_json::from_value::<MessageFilter>(serde_json::json!({"text": "mara"})).unwrap(),
            only_text
        );
    }

    #[test]
    fn a_sort_reads_with_defaults_for_missing_fields() {
        let json = serde_json::to_value(MessageSort {
            key: SortKey::From,
            descending: false,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({"key": "from", "descending": false})
        );
        assert_eq!(
            serde_json::from_value::<MessageSort>(serde_json::json!({})).unwrap(),
            MessageSort::default()
        );
        assert_eq!(
            serde_json::from_value::<MessageSort>(serde_json::json!({"key": "subject"})).unwrap(),
            MessageSort {
                key: SortKey::Subject,
                descending: true
            }
        );
    }

    #[test]
    fn engine_events_are_tagged_by_kind() {
        let event = EngineEvent::SyncFinished {
            account: "work".to_owned(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(json, r#"{"kind":"sync-finished","account":"work"}"#);
        assert_eq!(serde_json::from_str::<EngineEvent>(&json).unwrap(), event);
    }

    #[test]
    fn attachment_bytes_cross_ipc_as_base64() {
        let attachment = DraftAttachment {
            filename: "a.bin".to_owned(),
            mime_type: "application/octet-stream".to_owned(),
            data: vec![0, 1, 2, 250, 255],
        };
        let json = serde_json::to_string(&attachment).unwrap();
        assert!(json.contains(r#""data":"AAEC+v8=""#), "{json}");
        assert_eq!(
            serde_json::from_str::<DraftAttachment>(&json).unwrap(),
            attachment
        );
    }
}
