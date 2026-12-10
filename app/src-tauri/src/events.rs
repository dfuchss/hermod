//! Every event the backend sends to the UI goes through here. The event names are constants in
//! `hermod-protocol`, shared with the UI.
//!
//! The backend never depends on delivery, so emit errors are ignored. A UI that fell behind
//! (lagged broadcast receiver) is told to reload through `resync`.

use hermod_engine::AccountId;
use hermod_protocol::{EngineEvent, event};
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast::{self, error::RecvError};

/// `app-ready`: the backend finished starting up.
pub(crate) fn app_ready(app: &AppHandle) {
    let _ = app.emit(event::APP_READY, ());
}

/// `password-needed`: the account has no password in the keyring or this session.
pub(crate) fn password_needed(app: &AppHandle, account: &AccountId) {
    let _ = app.emit(event::PASSWORD_NEEDED, account.to_string());
}

/// `resync`: engine events were lost, so the UI must reload its visible state.
fn resync(app: &AppHandle) {
    let _ = app.emit(event::RESYNC, ());
}

/// Forwards every engine event as `engine` until the engine is gone.
pub(crate) async fn forward_engine_events(
    app: AppHandle,
    mut events: broadcast::Receiver<EngineEvent>,
) {
    loop {
        match events.recv().await {
            Ok(engine_event) => {
                let _ = app.emit(event::ENGINE, engine_event);
            }
            // Events were dropped: the UI cannot know what changed and reloads what it shows.
            Err(RecvError::Lagged(_)) => resync(&app),
            Err(RecvError::Closed) => return,
        }
    }
}
