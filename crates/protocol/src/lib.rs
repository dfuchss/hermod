//! Wire types shared by the backend and the UI. Must compile for wasm: serde only.

use serde::{Deserialize, Serialize};

mod authentication;
mod calendar;
mod contacts;
mod crypto;
mod dav;
mod mail;
mod reader;

pub use authentication::{
    DkimOutcome, DkimSignatureResult, DmarcOutcome, DmarcPolicy, DmarcSummary, DomainCheck,
    DomainVerification, MessageAuthentication, ServerAuthentication,
};
pub use calendar::{
    AgendaItem, AgendaQuery, CalendarSummary, CancelAction, EventStatus, EventTime, Invitation,
    InvitationMethod, InvitationResponse, Participation, Person, Recurrence, StoredCopy,
};
pub use contacts::{AddressBookSummary, RecipientSuggestion, SuggestionSource};
pub use crypto::{
    AutocryptAdvice, AutocryptRecommendation, CertificateChain, CertificateStatus,
    EncryptionSummary, FoundKey, FromMismatch, HeaderProtectionSummary, KeySource, MessageSecurity,
    ProtectionScheme, RecipientKey, RecipientKeyState, RecipientKeyStatus, SchemeChoice,
    SenderCrypto, SignatureLevel, SignatureSummary,
};
pub use dav::{AddedDavAccount, DavAccountSummary, ItemCounts, NewDavAccount};

pub use mail::{
    AccountSummary, AddedAccount, AttachmentSummary, ComposeDraft, ComposeOpen, ComposeRequest,
    ConnectionState, DisplayMessage, DraftAttachment, DraftOrigin, DraftSaved, DraftSummary,
    EngineEvent, FailedMail, MailboxSummary, MessageSummary, NewAccount, NewMailItem,
    OBSCURED_SUBJECT, PopOptions, ReplyKind, SyncCounts,
};
pub use reader::{HtmlPreference, HtmlScope};

/// Names of the events the backend sends to the UI.
pub mod event {
    /// The backend finished starting up.
    pub const APP_READY: &str = "app-ready";
    /// A `mailto:` link was opened: the UI fetches the queued requests (`take_compose_requests`).
    pub const COMPOSE_REQUEST: &str = "compose-request";
    /// An [`EngineEvent`](crate::EngineEvent) of the sync engine.
    pub const ENGINE: &str = "engine";
    /// An account needs its password (payload: the account id): the keyring has none.
    pub const PASSWORD_NEEDED: &str = "password-needed";
    /// Engine events were dropped (the UI fell behind): the UI reloads what it shows.
    pub const RESYNC: &str = "resync";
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
