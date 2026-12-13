//! Wire types shared by the backend and the UI. Must compile for wasm: serde only.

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

pub use authentication::{
    DkimOutcome, DkimSignatureResult, DmarcOutcome, DmarcPolicy, DmarcSummary, DomainCheck,
    DomainVerification, MessageAuthentication, ServerAuthentication,
};
pub use calendar::{
    AgendaItem, AgendaQuery, Attendee, CalendarSummary, CancelAction, EventDetails, EventDraft,
    EventStatus, EventTime, Frequency, Invitation, InvitationMethod, InvitationResponse,
    OccurrenceRef, Participation, Person, Recurrence, Repeat, RepeatEnd, StoredCopy,
};
pub use contacts::{
    AddressBookSummary, ContactCard, ContactDetails, ContactListEntry, LabeledValue, PostalAddress,
    RecipientSuggestion, SuggestionSource,
};
pub use crypto::{
    AutocryptAdvice, AutocryptRecommendation, CertificateChain, CertificateStatus,
    EncryptionSummary, FoundKey, FromMismatch, HeaderProtectionSummary, KeySource, MessageSecurity,
    ProtectionScheme, RecipientKey, RecipientKeyState, RecipientKeyStatus, SchemeChoice,
    SenderCrypto, SignatureLevel, SignatureSummary,
};
pub use dav::{
    AddedDavAccount, ConflictChoice, DavAccountSummary, DavCollection, DavCollectionDefault,
    DavCollectionKind, DavCollectionSync, DavConflict, DavItemKind, DavProblem, ItemCounts,
    NewDavAccount,
};
pub use discovery::{
    Attempt, Discovery, DiscoveryProgress, DiscoveryStep, FoundDav, FoundServer, FoundSettings,
    MailProtocol, SettingsSource, SignIn, StepOutcome,
};
pub use download::{
    AccountStorage, BodyDownload, DownloadOptions, DownloadPolicy, FolderDownload, FreeSpace,
    FreeSpaceRequest, ServerSearchRequest, ServerSearchResult,
};
pub use mail::{
    AccountSummary, AddedAccount, AttachmentSummary, ComposeDraft, ComposeOpen, ComposeRequest,
    ConnectionState, DisplayMessage, DraftAttachment, DraftOrigin, DraftSaved, DraftSigned,
    DraftSummary, EncryptionChoice, EngineEvent, FailedMail, MailboxSummary, MessageSummary,
    NewAccount, NewMailItem, OBSCURED_SUBJECT, PopOptions, ReplyKind, SyncCounts,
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
    ParsedQuery, SearchDate, SearchFilter, SearchPage, SearchRequest, SearchScope, SearchSort,
};
pub use settings::{
    AccountSecurity, AutocryptChoice, Density, GeneralSettings, Identity, IntroState, PinnedKey,
    RevocationChoice, SchemeDefaults, SignaturePosition,
};
pub use signature::{
    Signature, carries_signature, delimiter_number, delimiter_start, insert_signature, is_block_at,
    literal_markdown, plain_text_markdown, replace_signature, signature_block, signature_start,
    swap_signature,
};
pub use transfer::{
    AccountChange, ExportReport, ImportIssue, ImportIssueKind, ImportReport, SettingsChange,
    SettingsImport, SettingsImported, SettingsPreview, TransferProgress,
};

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
    /// Engine events were dropped (the UI fell behind): the UI reloads what it shows.
    pub const RESYNC: &str = "resync";
    /// A search for server settings went on to its next step (payload: a
    /// [`DiscoveryProgress`](crate::DiscoveryProgress)).
    pub const DISCOVERY: &str = "discovery";
}

/// Name and version of the running app, shown by the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_info_round_trips_through_json() {
        let info = AppInfo {
            name: "Hermod".to_owned(),
            version: "0.1.0".to_owned(),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert_eq!(json, r#"{"name":"Hermod","version":"0.1.0"}"#);
        assert_eq!(serde_json::from_str::<AppInfo>(&json).unwrap(), info);
    }
}
