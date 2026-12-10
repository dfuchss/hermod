//! Remote images of mail: the engine fetches them (never the webview, whose CSP and empty
//! iframe sandbox stay as they are) and hands them over inside the message's HTML as `data:`
//! URLs. The list of senders whose mail loads them on its own is managed here too.

use crate::mail::CommandResult;
use crate::state::AppState;
use hermod_engine::MessageId;
use hermod_protocol::{
    DisplayMessage, RemoteImageLoad, RemoteImageRule, RemoteImageScope, RemoteImageSettings,
};
use tauri::State;

/// The message again with its remote images: once (the user asked for this message), or
/// because the sender is on the list (loaded only if the sender's domain is verified).
#[tauri::command]
pub(crate) async fn load_remote_images(
    state: State<'_, AppState>,
    id: i64,
    load: RemoteImageLoad,
) -> CommandResult<DisplayMessage> {
    state
        .engine
        .load_remote_images(MessageId(id), load)
        .await
        .map(crate::links::route_message)
        .map_err(|error| error.to_string())
}

/// Puts `sender` (an address), or its whole domain, on the list.
#[tauri::command]
pub(crate) async fn allow_remote_images(
    state: State<'_, AppState>,
    sender: String,
    scope: RemoteImageScope,
) -> CommandResult<()> {
    state
        .engine
        .allow_remote_images(&sender, scope)
        .await
        .map_err(|error| error.to_string())
}

/// The senders and domains on the list.
#[tauri::command]
pub(crate) async fn remote_image_rules(
    state: State<'_, AppState>,
) -> CommandResult<Vec<RemoteImageRule>> {
    state
        .engine
        .remote_image_rules()
        .await
        .map_err(|error| error.to_string())
}

/// Adds `rule` to the list (`allow`) or takes it off.
#[tauri::command]
pub(crate) async fn set_remote_image_rule(
    state: State<'_, AppState>,
    rule: RemoteImageRule,
    allow: bool,
) -> CommandResult<()> {
    state
        .engine
        .set_remote_image_rule(&rule, allow)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn remote_image_settings(
    state: State<'_, AppState>,
) -> CommandResult<RemoteImageSettings> {
    state
        .engine
        .remote_image_settings()
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn set_remote_image_settings(
    state: State<'_, AppState>,
    settings: RemoteImageSettings,
) -> CommandResult<()> {
    state
        .engine
        .set_remote_image_settings(settings)
        .await
        .map_err(|error| error.to_string())
}
