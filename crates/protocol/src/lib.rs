//! Wire types shared by the backend and the UI. Must compile for wasm: serde only.

use serde::{Deserialize, Serialize};

mod mail;

pub use mail::{
    AccountSummary, AttachmentSummary, DisplayMessage, EngineEvent, MailboxSummary, MessageSummary,
    SyncCounts,
};

/// Names of the events the backend sends to the UI.
pub mod event {
    /// The backend finished starting up.
    pub const APP_READY: &str = "app-ready";
    /// An [`EngineEvent`](crate::EngineEvent) of the sync engine.
    pub const ENGINE: &str = "engine";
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
