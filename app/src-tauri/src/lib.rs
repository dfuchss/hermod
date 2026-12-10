//! Tauri backend of Hermod: opens the mail engine at startup, watches every account and
//! forwards the engine's events to the UI.

mod attachments;
mod badge;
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
mod mailto;
mod notify;
mod passwords;
mod state;
mod triage;
mod window;

use state::AppState;
use std::time::Duration;
use tauri::{Manager, RunEvent};
use tauri_plugin_deep_link::DeepLinkExt;

/// How long quitting waits for the IMAP connections to log out before giving up.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Builds and runs the Tauri application.
#[expect(clippy::too_many_lines, reason = "one line per command of the app")]
pub fn run() {
    with_plugins(tauri::Builder::default())
        .setup(setup)
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::list_accounts,
            commands::add_account,
            commands::update_account,
            commands::remove_account,
            commands::list_dav_accounts,
            commands::add_dav_account,
            commands::update_dav_account,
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
            commands::check_message_authentication,
            commands::decrypt_message,
            commands::search,
            commands::set_flags,
            commands::move_messages,
            commands::delete_messages,
            commands::archive_messages,
            commands::junk_messages,
            commands::undo_action,
            commands::undo_send,
            commands::undo_seconds,
            commands::list_message_ids,
            commands::pending_changes,
            commands::reply_draft,
            commands::send_message,
            commands::failed_mail,
            commands::sender_crypto,
            commands::recipient_keys,
            commands::autocrypt_advice,
            commands::scheme_choice,
            commands::pin_recipient_key,
            commands::locate_recipient_key,
            commands::import_recipient_key,
            commands::retry_failed_mail,
            commands::discard_failed_mail,
            commands::failed_mail_draft,
            commands::open_url,
            commands::open_attachment,
            commands::save_attachment,
            commands::save_all_attachments,
            commands::html_preference,
            commands::set_html_preference,
            commands::sync_now,
            commands::password_requests,
            commands::provide_password,
            commands::demo_view,
            commands::take_compose_requests,
        ])
        .build(tauri::generate_context!())
        .unwrap_or_else(|error| panic!("error while building Hermod: {error}"))
        .run(|app, event| {
            // A click on the dock icon with no window open.
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen { .. } = event {
                window::focus_main(app);
            }
            if let RunEvent::Exit = event {
                attachments::delete_opened(app);
                shut_down_engine(app);
                #[cfg(feature = "demo")]
                demo_pgp::shut_down();
            }
        });
}

/// Adds the plugins. They are used from Rust only; no capability lets the webview call them.
fn with_plugins(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder
        // First, so a second launch forwards its `mailto:` link (deep-link feature) and exits.
        .plugin(tauri_plugin_single_instance::init(
            |app, _arguments, _directory| {
                window::focus_main(app);
            },
        ))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .register_asynchronous_uri_scheme_protocol(
            links::LINK_SCHEME,
            |context, request, responder| links::protocol(&context, &request, responder),
        )
}

/// Opens the engine, forwards its events to the UI and starts syncing.
fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    links::start(app.handle());
    attachments::delete_opened(app.handle());
    window::create_main(app)?;
    let state = AppState::open(app.handle())?;
    let engine_events = state.engine.subscribe();
    let notify_events = state.engine.subscribe();
    let badge_events = state.engine.subscribe();
    app.manage(state);
    app.manage(mailto::Pending::default());
    tauri::async_runtime::spawn(events::forward_engine_events(
        app.handle().clone(),
        engine_events,
    ));
    tauri::async_runtime::spawn(notify::run(app.handle().clone(), notify_events));
    tauri::async_runtime::spawn(badge::run(app.handle().clone(), badge_events));
    open_mailto_links(app);
    commands::watch_all(app.handle());
    events::app_ready(app.handle());
    Ok(())
}

/// Opens compose for the `mailto:` links Hermod is started with or sent later (macOS hands
/// them over by event, a second launch on Windows and Linux through the single-instance plugin).
fn open_mailto_links(app: &tauri::App) {
    let handle = app.handle().clone();
    app.deep_link().on_open_url(move |event| {
        mailto::open(&handle, event.urls());
    });
    if let Ok(Some(urls)) = app.deep_link().get_current() {
        mailto::open(app.handle(), urls);
    }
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

#[cfg(test)]
mod tests {
    /// `build.rs` declares the commands for the capabilities; a handler missing there could
    /// not be granted (and one only there would be dead). Both lists must match.
    #[test]
    fn command_manifest_matches_the_handler() {
        let names = |text: &str, marker: &str, end: char| -> Vec<String> {
            let mut names: Vec<String> = text
                .lines()
                .filter_map(|line| line.trim().strip_prefix(marker))
                .map(|rest| rest.trim_end_matches([end, ',']).to_owned())
                .collect();
            names.sort();
            names
        };
        let identifiers = |names: Vec<String>| -> Vec<String> {
            names
                .into_iter()
                .filter(|name| name.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
                .collect()
        };
        let handler = identifiers(names(include_str!("lib.rs"), "commands::", ','));
        let manifest = identifiers(names(include_str!("../build.rs"), "\"", '"'));
        assert!(handler.len() > 10);
        assert_eq!(handler, manifest);
        let capability = include_str!("../capabilities/main.json");
        for command in &handler {
            let permission = format!("\"allow-{}\"", command.replace('_', "-"));
            assert!(capability.contains(&permission), "{permission} not granted");
        }
    }
}
