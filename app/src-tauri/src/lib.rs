//! Tauri backend of Hermod: opens the mail engine at startup, watches every account and
//! forwards the engine's events to the UI.

mod commands;
mod dav;
#[cfg(feature = "demo")]
mod demo;
#[cfg(feature = "demo")]
mod demo_dav;
#[cfg(feature = "demo")]
mod demo_pgp;
mod events;
mod links;
mod mail;
mod passwords;
mod state;

use state::AppState;
use std::time::Duration;
use tauri::{Manager, RunEvent};

/// How long quitting waits for the IMAP connections to log out before giving up.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Builds and runs the Tauri application.
pub fn run() {
    // The plugins are used from Rust only; no capability lets the webview call them.
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(setup)
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::list_accounts,
            commands::add_account,
            commands::list_dav_accounts,
            commands::add_dav_account,
            commands::list_calendars,
            commands::agenda,
            commands::get_invitation,
            commands::respond_to_invitation,
            commands::apply_cancellation,
            commands::apply_reply,
            commands::suggest_recipients,
            commands::list_mailboxes,
            commands::list_messages,
            commands::get_message,
            commands::decrypt_message,
            commands::search,
            commands::set_flag,
            commands::move_message,
            commands::delete_message,
            commands::reply_draft,
            commands::send_message,
            commands::failed_mail,
            commands::sender_crypto,
            commands::recipient_keys,
            commands::scheme_choice,
            commands::pin_recipient_key,
            commands::locate_recipient_key,
            commands::import_recipient_key,
            commands::retry_failed_mail,
            commands::discard_failed_mail,
            commands::failed_mail_draft,
            commands::open_url,
            commands::sync_now,
            commands::password_requests,
            commands::provide_password,
            commands::demo_view,
        ])
        .build(tauri::generate_context!())
        .unwrap_or_else(|error| panic!("error while building Hermod: {error}"))
        .run(|app, event| {
            if let RunEvent::Exit = event {
                shut_down_engine(app);
                #[cfg(feature = "demo")]
                demo_pgp::shut_down();
            }
        });
}

/// Opens the engine, forwards its events to the UI and starts syncing.
fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let state = AppState::open(app.handle())?;
    let engine_events = state.engine.subscribe();
    app.manage(state);
    tauri::async_runtime::spawn(events::forward_engine_events(
        app.handle().clone(),
        engine_events,
    ));
    commands::watch_all(app.handle());
    events::app_ready(app.handle());
    Ok(())
}

/// Logs the IMAP connections out; a slow or unreachable server must not keep the app open.
fn shut_down_engine(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    // A timeout only means the connections are dropped without LOGOUT.
    let _ = tauri::async_runtime::block_on(tokio::time::timeout(
        SHUTDOWN_TIMEOUT,
        state.engine.shutdown(),
    ));
}
