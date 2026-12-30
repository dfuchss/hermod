//! Wire types shared by the backend and the UI. Must compile for wasm: serde only (and
//! [`unix_now`] for the backend).

use serde::{Deserialize, Serialize};

mod authentication;
mod calendar;
mod contacts;
mod crypto;
mod dav;
mod discovery;
mod download;
mod mail;
mod own_keys;
mod reader;
mod rules;
mod search;
mod settings;
mod signature;
mod transfer;
mod views;

pub use authentication::{
    DkimOutcome, DkimSignatureResult, DmarcOutcome, DmarcPolicy, DmarcSummary, DomainCheck,
    DomainVerification, MessageAuthentication, ServerAuthentication,
};
pub use calendar::{
    AccountCalendar, AgendaItem, AgendaQuery, AnswerSender, Attendee, CalendarSummary,
    CancelAction, EventDetails, EventDraft, EventReminder, EventStatus, EventTime, Frequency,
    Invitation, InvitationMethod, InvitationPlan, InvitationResponse, OccurrenceRef, Participation,
    Person, Recurrence, Repeat, RepeatEnd, StoredCopy,
};
pub use contacts::{
    AddressBookSummary, ContactCard, ContactDetails, ContactListEntry, LOCAL_ACCOUNT,
    LOCAL_ADDRESS_BOOK, LabeledValue, PostalAddress, RecipientSuggestion, SuggestionSource,
};
pub use crypto::{
    AutocryptAdvice, AutocryptRecommendation, CertificateChain, CertificateStatus,
    EncryptionSummary, FoundKey, FromMismatch, HeaderProtectionSummary, KeySource, MessageSecurity,
    ProtectionScheme, RecipientKey, RecipientKeyState, RecipientKeyStatus, RevocationStatus,
    SchemeChoice, SenderCrypto, SignatureLevel, SignatureSummary,
};
pub use dav::{
    AddedDavAccount, CalendarOverride, CalendarOverrideChange, ConflictChoice, DavAccountSummary,
    DavCollection, DavCollectionDefault, DavCollectionKind, DavCollectionSync, DavConflict,
    DavItemKind, DavProblem, InvitationsBy, ItemCounts, NewDavAccount, WAITING_CHANGES,
};
pub use discovery::{
    Attempt, Discovery, DiscoveryProgress, DiscoveryStep, FoundDav, FoundServer, FoundSettings,
    MailProtocol, SettingsSource, SignIn, StepOutcome,
};
pub use download::{
    AccountStorage, BodyDownload, DataDirMoveMode, DataDirMoveProgress, DataDirMoved,
    DataDirTarget, DataLocation, DatabaseCompaction, DownloadOptions, DownloadPolicy,
    FolderDownload, FreeSpace, FreeSpaceRequest, ServerSearchRequest, ServerSearchResult,
};
pub use mail::{
    AccountSummary, AddedAccount, AttachmentSummary, ComposeDraft, ComposeOpen, ComposeRequest,
    ConnectionState, DisplayMessage, DraftAttachment, DraftOrigin, DraftSaved, DraftSigned,
    DraftSummary, EncryptionChoice, EngineEvent, FailedMail, HeaderMailbox, LoginFailure,
    LoginServer, MailboxSummary, MessageFilter, MessageSort, MessageSummary, MessageWindowNotice,
    MessageWindowStart, MoveDirection, NewAccount, NewMailItem, OBSCURED_SUBJECT, PopOptions,
    ReplyKind, SortKey, SyncCounts, WindowAction, WindowContact, is_obscured_subject,
};
pub use own_keys::{
    EXPIRY_WARNING_DAYS, ImportedCertificate, KeyExpiryWarning, NewOwnKey, OwnKey, OwnKeyChoice,
    OwnKeys,
};
pub use reader::{
    HtmlPreference, HtmlScope, RemoteImageLoad, RemoteImageRule, RemoteImageScope,
    RemoteImageSettings, RemoteImageState, RemoteImages,
};
pub use rules::{
    HeaderCondition, MailRule, RuleAction, RuleCondition, RuleMatch, RuleRun, TextCondition,
    TextTest,
};
pub use search::{
    AgeUnit, DatePrecision, FOLDER_ROLES, ParsedQuery, SEARCH_KEYS, SearchAge, SearchDate,
    SearchFilter, SearchKey, SearchKeyValues, SearchPage, SearchRequest, SearchScope, SearchSort,
    typed_value,
};
pub use settings::{
    AccountSecurity, AutocryptMode, CalendarView, Density, GeneralSettings, Identity, IntroState,
    MailLayout, PinnedKey, RevocationChoice, SchemeDefaults, SignaturePosition,
};
pub use signature::{
    Signature, carries_signature, delimiter_number, delimiter_start, insert_signature, is_block_at,
    literal_markdown, plain_text_markdown, replace_signature, signature_block, signature_start,
    swap_signature,
};
pub use transfer::{
    AccountChange, ExportReport, ImportIssue, ImportIssueKind, ImportReport, MessageSource,
    RemovalProgress, RemovalStep, SettingsChange, SettingsImport, SettingsImported,
    SettingsPreview, TransferProgress,
};
pub use views::{LastFolder, LastScreen, LastView, SmartFolders, SmartInbox};

/// Names of the events the backend sends to the UI.
pub mod event {
    /// The backend finished starting up.
    pub const APP_READY: &str = "app-ready";
    /// To the main window: a compose window that edited refused mail closed; the refused mail
    /// shows again unless it was sent.
    pub const FAILED_MAIL_CHANGED: &str = "failed-mail-changed";
    /// A draft was saved, discarded or taken over: the Drafts list loads again.
    pub const DRAFTS_CHANGED: &str = "drafts-changed";
    /// An [`EngineEvent`](crate::EngineEvent) of the sync engine.
    pub const ENGINE: &str = "engine";
    /// An account needs its password (payload: the account id): the keyring has none.
    pub const PASSWORD_NEEDED: &str = "password-needed";
    /// A compose window queued a message (payload: its action, for `undo_send`): the main
    /// window offers to undo it.
    pub const MAIL_QUEUED: &str = "mail-queued";
    /// To the main window: a message window changed mail (flags, a move, a delete): the
    /// list and the counts load again.
    pub const MAIL_CHANGED: &str = "mail-changed";
    /// To the main window: a message window moved or deleted its message and closed (payload:
    /// a [`WindowAction`](crate::WindowAction)); the main window confirms it, with Undo.
    pub const WINDOW_ACTION: &str = "window-action";
    /// To the main window: a message window's address menu asked for a contact in the editor
    /// (payload: a [`WindowContact`](crate::WindowContact)); the main window shows Contacts.
    pub const WINDOW_CONTACT: &str = "window-contact";
    /// Engine events were dropped (the UI fell behind): the UI reloads what it shows.
    pub const RESYNC: &str = "resync";
    /// A search for server settings went on to its next step (payload: a
    /// [`DiscoveryProgress`](crate::DiscoveryProgress)).
    pub const DISCOVERY: &str = "discovery";
}

/// Name and version of the running app, shown by the UI, the system's regional format the UI
/// shows dates and times in, and the system's time zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub regional: RegionalFormat,
    /// The IANA name of the system's time zone; None leaves it to the web view.
    #[serde(default)]
    pub time_zone: Option<String>,
}

/// The operating system's regional format for dates and times. A web view's own default locale
/// follows the language of its UI, not the region the user chose for formats.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionalFormat {
    /// A BCP 47 language tag such as `en-DE`; None leaves the choice to the web view.
    pub locale: Option<String>,
    /// The clock the user forced on the system; None follows the locale.
    pub hour_cycle: Option<HourCycle>,
}

/// A 12- or 24-hour clock (`Intl.DateTimeFormat`'s `hourCycle` `h12` or `h23`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HourCycle {
    H12,
    H23,
}

/// Now, as Unix seconds (0 if the clock is before 1970). For the backend crates only: the
/// UI's wasm has no system clock.
#[cfg(not(target_arch = "wasm32"))]
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_info_round_trips_through_json() {
        let info = AppInfo {
            name: "Hermod".to_owned(),
            version: "0.1.0".to_owned(),
            regional: RegionalFormat {
                locale: Some("en-DE".to_owned()),
                hour_cycle: Some(HourCycle::H23),
            },
            time_zone: Some("Europe/Berlin".to_owned()),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert_eq!(
            json,
            r#"{"name":"Hermod","version":"0.1.0","regional":{"locale":"en-DE","hour_cycle":"h23"},"time_zone":"Europe/Berlin"}"#
        );
        assert_eq!(serde_json::from_str::<AppInfo>(&json).unwrap(), info);
    }
}
