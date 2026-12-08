//! Tauri backend of Hermod: opens the mail engine at startup, watches every account and
//! forwards the engine's events to the UI.

mod commands;
mod events;
mod mail;
mod passwords;
mod state;

use state::AppState;
use tauri::Manager;

/// Builds and runs the Tauri application.
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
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
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::list_accounts,
            commands::add_account,
            commands::list_mailboxes,
            commands::list_messages,
            commands::get_message,
            commands::search,
            commands::sync_now,
            commands::password_requests,
            commands::provide_password,
        ])
        .run(tauri::generate_context!())
        .unwrap_or_else(|error| panic!("error while running Hermod: {error}"));
}
