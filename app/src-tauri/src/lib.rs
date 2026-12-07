//! Tauri backend of Hermod.

mod commands;
mod events;

/// Builds and runs the Tauri application.
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            events::app_ready(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![commands::app_info])
        .run(tauri::generate_context!())
        .unwrap_or_else(|error| panic!("error while running Hermod: {error}"));
}
