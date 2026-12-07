//! Commands the UI can invoke.

use hermod_protocol::AppInfo;

/// Name and version of the app, for the UI header. The version is the workspace version, which
/// is also the bundle version (`tauri.conf.json` has no `version`).
#[tauri::command]
pub(crate) fn app_info() -> AppInfo {
    AppInfo {
        name: "Hermod".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    }
}
