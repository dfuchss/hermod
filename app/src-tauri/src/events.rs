//! Every event the backend sends to the UI goes through here. The event names are constants in
//! `hermod-protocol`, shared with the UI.
//!
//! Events go to the main window only ([`MAIN_WINDOW`]): compose windows may not read mail, so
//! they never hear of new mail, its senders or subjects; compose and message windows hear what
//! is meant for them through the channel their page handed over.
//!
//! The backend never depends on delivery, so emit errors are ignored. A UI that fell behind
//! (lagged broadcast receiver) is told to reload through `resync`.

use hermod_engine::AccountId;
use hermod_protocol::{EngineEvent, event};
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast::{self, error::RecvError};

/// The label of the main window, the one window that shows mail.
pub(crate) const MAIN_WINDOW: &str = "main";

/// `app-ready`: the backend finished starting up.
pub(crate) fn app_ready(app: &AppHandle) {
    let _ = app.emit_to(MAIN_WINDOW, event::APP_READY, ());
}

/// `password-needed`: the account has no password in the keyring or this session.
pub(crate) fn password_needed(app: &AppHandle, account: &AccountId) {
    let _ = app.emit_to(MAIN_WINDOW, event::PASSWORD_NEEDED, account.to_string());
}

/// `resync`: engine events were lost, so the UI must reload its visible state.
fn resync(app: &AppHandle) {
    let _ = app.emit_to(MAIN_WINDOW, event::RESYNC, ());
}

/// Forwards every engine event as `engine` until the engine is gone.
pub(crate) async fn forward_engine_events(
    app: AppHandle,
    mut events: broadcast::Receiver<EngineEvent>,
) {
    loop {
        match events.recv().await {
            Ok(engine_event) => {
                if let EngineEvent::DavRedirected { account, to, .. } = &engine_event {
                    crate::dav::redirect_reported(account, to);
                }
                // A sync may have moved, deleted or flagged a message open in a window.
                let mail_changed = matches!(
                    engine_event,
                    EngineEvent::MailboxSynced { .. }
                        | EngineEvent::OperationFailed { .. }
                        | EngineEvent::SyncFinished { .. }
                );
                let _ = app.emit_to(MAIN_WINDOW, event::ENGINE, engine_event);
                if mail_changed {
                    crate::message_window::refresh_later(&app);
                }
            }
            // Events were dropped: the UI cannot know what changed and reloads what it shows.
            // A new redirect report may be among them: nothing stays declined.
            Err(RecvError::Lagged(_)) => {
                crate::dav::forget_declined(None);
                crate::message_window::refresh_later(&app);
                resync(&app);
            }
            Err(RecvError::Closed) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    /// No backend code broadcasts an event to every window: a compose window may only hear
    /// what is addressed to it ([`super::MAIN_WINDOW`] or its own label).
    #[test]
    fn events_are_addressed_to_a_window() {
        let broadcast = concat!(".em", "it(");
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in std::fs::read_dir(source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension() != Some("rs".as_ref()) {
                continue;
            }
            let code = std::fs::read_to_string(&path).unwrap();
            for (number, line) in code.lines().enumerate() {
                assert!(
                    !line.contains(broadcast),
                    "{}:{}: {line}",
                    path.display(),
                    number + 1
                );
            }
        }
    }
}
