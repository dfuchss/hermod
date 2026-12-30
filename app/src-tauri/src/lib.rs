//! Tauri backend of Hermod: opens the mail engine at startup, watches every account and
//! forwards the engine's events to the UI.

// Demo mode runs on fake servers with a mock keyring: never in a release build.
#[cfg(all(feature = "demo", not(debug_assertions)))]
compile_error!("the demo mode (feature demo) is for debug builds only");

mod attachments;
mod badge;
mod commands;
mod compose;
mod data_location;
mod dav;
mod dav_edit;
#[cfg(feature = "demo")]
mod demo;
#[cfg(feature = "demo")]
mod demo_dav;
#[cfg(feature = "demo")]
mod demo_discovery;
#[cfg(feature = "demo")]
mod demo_pgp;
mod discovery;
mod error;
mod events;
mod links;
mod mail;
mod mailto;
mod message_window;
mod notify;
mod own_keys;
mod passwords;
mod printing;
mod regional;
mod reminders;
mod remote_images;
mod rules;
mod self_install;
mod settings;
mod state;
mod storage;
mod transfer;
mod triage;
#[cfg(feature = "ui-bridge")]
mod ui_bridge;
mod updates;
mod window;

use state::AppState;
use std::time::Duration;
use tauri::{Manager, RunEvent};
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

/// The app's id on Linux and Windows: the `identifier` of `tauri.conf.json`. Windows matches
/// the windows to the Start menu shortcut by it. On Linux GTK takes the windows' Wayland
/// `app_id` and X11 `WM_CLASS` from the program name set to it, which the desktop matches to the
/// entry `org.fuchss.hermod.desktop` (the one Settings installs) or to an entry with
/// `StartupWMClass=org.fuchss.hermod` (the bundles' `Hermod.desktop`). `KWin` takes the title
/// bar's icon only from the entry named after the app id; GTK cannot hand it an icon on Wayland.
/// Without it, GTK takes the binary's name, `hermod`.
const APP_ID: &str = "org.fuchss.hermod";

/// The app's name in menus and settings and, on Linux, as `GLib` reports it to people.
const APP_NAME: &str = "Hermod";

/// How long quitting waits for the IMAP connections to log out before giving up.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Builds and runs the Tauri application.
#[expect(clippy::too_many_lines, reason = "one line per command of the app")]
pub fn run() {
    // The process may be the swap helper of an update: it has no window and must run first,
    // before the single-instance plugin would hand it over to the running app.
    if let Some(exit_code) =
        tauri_plugin_self_update::helper::run_if_requested(&updates::identity())
    {
        std::process::exit(exit_code);
    }
    // Before GTK starts, which reads the names once.
    tauri_plugin_self_install::set_app_id(APP_ID);
    #[cfg(target_os = "linux")]
    glib::set_application_name(APP_NAME);
    with_menu(with_plugins(tauri::Builder::default()))
        .setup(setup)
        .invoke_handler(message_window::guarded(tauri::generate_handler![
            commands::app_info,
            commands::list_accounts,
            commands::add_account,
            commands::check_account_login,
            commands::check_account_edit,
            commands::update_account,
            commands::general_settings,
            commands::set_general_settings,
            commands::smart_inbox,
            commands::set_smart_inbox,
            commands::last_view,
            commands::save_last_view,
            commands::set_mail_layout,
            commands::account_form,
            commands::set_identities,
            commands::signatures,
            commands::set_signatures,
            commands::print_message,
            commands::account_security,
            commands::set_account_security,
            commands::move_account,
            commands::invitation_calendar,
            commands::set_invitation_calendar,
            commands::pinned_keys,
            commands::forget_pinned_key,
            own_keys::own_keys,
            own_keys::create_own_key,
            own_keys::use_own_key,
            own_keys::import_own_key,
            own_keys::export_own_key,
            own_keys::own_key_warnings,
            own_keys::import_smime_certificate,
            transfer::import_mail,
            transfer::export_folder,
            transfer::import_eml_tree,
            transfer::export_eml_tree,
            transfer::transfer_progress,
            transfer::cancel_transfer,
            transfer::save_message_eml,
            transfer::message_source,
            transfer::download_message,
            transfer::export_settings,
            transfer::preview_settings_import,
            transfer::apply_settings_import,
            commands::remove_account,
            commands::removal_progress,
            commands::list_dav_accounts,
            commands::add_dav_account,
            discovery::discover_settings,
            discovery::cancel_discovery,
            commands::update_dav_account,
            commands::set_dav_collection_sync,
            commands::set_default_dav_collection,
            commands::set_calendar_override,
            commands::confirm_dav_redirect,
            commands::list_calendars,
            commands::agenda,
            commands::get_invitation,
            commands::respond_to_invitation,
            commands::apply_cancellation,
            commands::apply_reply,
            commands::suggest_recipients,
            dav_edit::list_contacts,
            dav_edit::local_address_book,
            dav_edit::contact_by_address,
            dav_edit::contact_details,
            dav_edit::contact_photo,
            dav_edit::create_contact,
            dav_edit::update_contact,
            dav_edit::delete_contact,
            dav_edit::move_contact,
            dav_edit::event_details,
            dav_edit::create_event,
            dav_edit::update_event,
            dav_edit::event_invitation_plan,
            dav_edit::delete_event,
            dav_edit::move_event,
            dav_edit::respond_to_event,
            dav_edit::dav_conflicts,
            dav_edit::resolve_dav_conflict,
            commands::list_mailboxes,
            commands::create_mailbox,
            commands::rename_mailbox,
            commands::delete_mailbox,
            commands::list_messages,
            commands::get_message,
            commands::check_message_authentication,
            commands::decrypt_message,
            commands::search,
            commands::set_flags,
            commands::mark_mailbox_read,
            commands::move_messages,
            commands::delete_messages,
            commands::delete_plan,
            commands::archive_messages,
            commands::junk_messages,
            commands::undo_action,
            commands::undo_send,
            commands::undo_seconds,
            commands::list_message_ids,
            commands::list_all_unread,
            commands::list_message_summaries,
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
            remote_images::load_remote_images,
            remote_images::allow_remote_images,
            remote_images::remote_image_rules,
            remote_images::set_remote_image_rule,
            remote_images::remote_image_settings,
            remote_images::set_remote_image_settings,
            rules::list_rules,
            rules::set_rules,
            rules::run_rules,
            storage::download_options,
            storage::set_download_options,
            storage::sync_folder,
            storage::storage_usage,
            storage::free_space_preview,
            storage::free_space,
            storage::database_size,
            storage::compact_database,
            storage::search_on_server,
            data_location::data_location,
            data_location::choose_data_dir,
            data_location::move_data_dir,
            data_location::data_dir_move_progress,
            data_location::reveal_data_dir,
            data_location::remove_old_data_dir,
            commands::sync_now,
            commands::password_requests,
            commands::connection_states,
            commands::provide_password,
            commands::demo_view,
            compose::open_compose,
            compose::compose_start,
            compose::save_draft,
            compose::send_compose,
            compose::discard_draft,
            compose::list_drafts,
            compose::compose_title,
            compose::close_compose,
            message_window::open_message_window,
            message_window::message_window_start,
            message_window::message_window_title,
            message_window::close_message_window,
            message_window::contact_from_window,
        ]))
        .build(tauri::generate_context!())
        .unwrap_or_else(|error| panic!("error while building Hermod: {error}"))
        .run(|app, event| {
            // A click on the dock icon with no window open.
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen { .. } = event {
                bring_back_main(app);
            }
            if let RunEvent::Exit = event {
                attachments::delete_opened(app);
                shut_down_engine(app);
                #[cfg(feature = "demo")]
                demo_pgp::shut_down();
            }
        });
}

/// On macOS, the app menu with a Quit that lets compose windows save first (the other
/// platforms have no app menu; their windows save when they close).
fn with_menu(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    if !cfg!(target_os = "macos") {
        return builder;
    }
    builder.menu(window::app_menu).on_menu_event(|app, event| {
        if event.id() == window::QUIT_MENU_ID {
            compose::quit(app);
        }
    })
}

/// Adds the plugins. They are used from Rust only, except the updater (release builds) and the
/// installer, whose status and commands the main window's capability grants.
fn with_plugins(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    let builder = single_instance(builder);
    #[cfg(feature = "ui-bridge")]
    let builder = ui_bridge::intercept_channels(builder);
    updates::with_updater(builder)
        .plugin(self_install::plugin())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .register_asynchronous_uri_scheme_protocol(
            links::LINK_SCHEME,
            |context, request, responder| links::protocol(&context, &request, responder),
        )
}

/// First of the plugins, so a second launch forwards its `mailto:` link (deep-link feature)
/// and exits. UI test runs (feature `ui-bridge`) run side by side and leave it out.
fn single_instance(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    if cfg!(feature = "ui-bridge") {
        return builder;
    }
    builder.plugin(tauri_plugin_single_instance::init(
        |app, _arguments, _directory| {
            // The callback runs on a thread of its own (D-Bus, socket). On the main thread, where
            // the dock click runs too, two reopens cannot both find no main window and make one.
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || {
                bring_back_main(&handle);
            });
        },
    ))
}

/// Shows the main window, opening it again if it was closed; a new one gets the badge (on
/// Windows it belongs to the window). True if it was opened again.
pub(crate) fn bring_back_main(app: &tauri::AppHandle) -> bool {
    let reopened = window::focus_main(app);
    if reopened && app.try_state::<AppState>().is_some() {
        badge::refresh_later(app);
    }
    reopened
}

/// Opens the engine, forwards its events to the UI and starts syncing.
fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    // UI tests: no dock icon, no focus taken, no notifications (see `ui_bridge`). The dock
    // exists on macOS only; elsewhere the hidden windows are enough.
    #[cfg(all(feature = "ui-bridge", target_os = "macos"))]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    links::start(app.handle());
    attachments::delete_opened(app.handle());
    window::create_main(app)?;
    let state = match AppState::open(app.handle()) {
        Ok(state) => state,
        Err(error) => {
            cannot_start(app.handle(), &error);
            return Ok(());
        }
    };
    let engine_events = state.engine.subscribe();
    let notify_events = state.engine.subscribe();
    let badge_events = state.engine.subscribe();
    let reminder_events = state.engine.subscribe();
    app.manage(state);
    app.manage(compose::ComposeWindows::default());
    app.manage(message_window::MessageWindows::default());
    tauri::async_runtime::spawn(events::forward_engine_events(
        app.handle().clone(),
        engine_events,
    ));
    if !cfg!(feature = "ui-bridge") {
        tauri::async_runtime::spawn(notify::run(app.handle().clone(), notify_events));
        tauri::async_runtime::spawn(reminders::run(app.handle().clone(), reminder_events));
        reminders::schedule(app.handle());
    }
    tauri::async_runtime::spawn(badge::run(app.handle().clone(), badge_events));
    open_mailto_links(app);
    commands::watch_all(app.handle());
    events::app_ready(app.handle());
    #[cfg(feature = "ui-bridge")]
    ui_bridge::start(app.handle());
    Ok(())
}

/// Tells the user in a dialog why Hermod cannot start (a store it must not open, a broken
/// accounts file) and quits once they closed it: an error out of `setup` would end the app
/// without a word.
fn cannot_start(app: &tauri::AppHandle, error: &dyn std::error::Error) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    let quit = app.clone();
    app.dialog()
        .message(startup_failure(error))
        .title("Hermod cannot start")
        .kind(MessageDialogKind::Error)
        .show(move |_| quit.exit(1));
}

/// The text of [`cannot_start`]'s dialog: the error as a sentence.
fn startup_failure(error: &dyn std::error::Error) -> String {
    let text = error.to_string();
    let mut chars = text.chars();
    let mut sentence: String = chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    });
    if !sentence.ends_with('.') {
        sentence.push('.');
    }
    sentence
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
    let _ = block_on_at_most(SHUTDOWN_TIMEOUT, state.engine.shutdown());
}

/// Runs `future` to its end on the async runtime, from a thread outside it (the exit handler
/// runs on the main thread), giving up after `limit`. The timer is made inside the runtime:
/// one made outside panics for want of a reactor.
fn block_on_at_most<F: std::future::Future>(limit: Duration, future: F) -> Option<F::Output> {
    tauri::async_runtime::block_on(async move { tokio::time::timeout(limit, future).await.ok() })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    /// The exit handler runs outside the async runtime; its shutdown wait must not panic
    /// there (a timer made outside the runtime did, so quitting never logged out).
    #[test]
    fn the_shutdown_wait_runs_outside_the_runtime() {
        let done = super::block_on_at_most(std::time::Duration::from_secs(1), async { 7 });
        assert_eq!(done, Some(7));
        let late = super::block_on_at_most(
            std::time::Duration::from_millis(10),
            std::future::pending::<()>(),
        );
        assert_eq!(late, None);
    }

    #[test]
    fn a_startup_failure_is_told_as_a_sentence() {
        let error = std::io::Error::other(
            "the mail store in /data was made by a development build of Hermod; move that \
             directory away and start Hermod again",
        );
        let text = super::startup_failure(&error);
        assert!(text.starts_with("The mail store in /data"), "{text}");
        assert!(text.ends_with("start Hermod again."), "{text}");
    }

    /// Commands only a compose window calls; the main window is not granted them.
    const COMPOSE_ONLY: &[&str] = &[
        "close_compose",
        "compose_start",
        "compose_title",
        "save_draft",
        "send_compose",
    ];

    /// Commands only a message window calls.
    const MESSAGE_ONLY: &[&str] = &[
        "close_message_window",
        "contact_from_window",
        "message_window_start",
        "message_window_title",
    ];

    /// Every command a message window calls; its capability grants these and nothing else.
    const MESSAGE: &[&str] = &[
        "allow_remote_images",
        "app_info",
        "apply_cancellation",
        "apply_reply",
        "archive_messages",
        "cancel_transfer",
        "check_message_authentication",
        "close_message_window",
        "contact_by_address",
        "contact_from_window",
        "decrypt_message",
        "delete_messages",
        "delete_plan",
        "demo_view",
        "download_message",
        "general_settings",
        "get_invitation",
        "get_message",
        "html_preference",
        "junk_messages",
        "list_accounts",
        "list_calendars",
        "list_dav_accounts",
        "list_mailboxes",
        "local_address_book",
        "load_remote_images",
        "message_source",
        "message_window_start",
        "message_window_title",
        "move_messages",
        "open_attachment",
        "open_compose",
        "open_url",
        "print_message",
        "reply_draft",
        "respond_to_invitation",
        "save_all_attachments",
        "save_attachment",
        "save_message_eml",
        "set_flags",
        "set_html_preference",
        "transfer_progress",
    ];

    /// Every command a compose window calls; its capability grants these and nothing else.
    const COMPOSE: &[&str] = &[
        "app_info",
        "autocrypt_advice",
        "close_compose",
        "compose_start",
        "compose_title",
        "demo_view",
        "discard_draft",
        "import_recipient_key",
        "list_accounts",
        "locate_recipient_key",
        "pin_recipient_key",
        "recipient_keys",
        "save_draft",
        "scheme_choice",
        "send_compose",
        "sender_crypto",
        "suggest_recipients",
    ];

    fn names(text: &str, marker: &str, end: char) -> BTreeSet<String> {
        text.lines()
            .filter_map(|line| line.trim().strip_prefix(marker))
            .map(|rest| rest.trim_end_matches([end, ',']).to_owned())
            .filter(|name| name.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .collect()
    }

    /// The app commands a capability file grants, and its other permissions.
    fn granted(capability: &str) -> (BTreeSet<String>, BTreeSet<String>) {
        let json: serde_json::Value = serde_json::from_str(capability).expect("capability JSON");
        let permissions = json["permissions"].as_array().expect("permissions");
        let mut commands = BTreeSet::new();
        let mut others = BTreeSet::new();
        for permission in permissions {
            let permission = permission.as_str().expect("plain permission");
            match permission.strip_prefix("allow-") {
                Some(command) => commands.insert(command.replace('-', "_")),
                None => others.insert(permission.to_owned()),
            };
        }
        (commands, others)
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// `build.rs` declares the commands for the capabilities; a handler missing there could
    /// not be granted (and one only there would be dead). Both lists must match, and every
    /// command is granted to a window.
    #[test]
    fn command_manifest_matches_the_handler() {
        let source = include_str!("lib.rs");
        let mut handler = names(source, "commands::", ',');
        handler.extend(names(source, "compose::", ','));
        handler.extend(names(source, "message_window::", ','));
        handler.extend(names(source, "remote_images::", ','));
        handler.extend(names(source, "dav_edit::", ','));
        handler.extend(names(source, "discovery::", ','));
        handler.extend(names(source, "own_keys::", ','));
        handler.extend(names(source, "rules::", ','));
        handler.extend(names(source, "transfer::", ','));
        handler.extend(names(source, "storage::", ','));
        handler.extend(names(source, "data_location::", ','));
        let manifest = names(include_str!("../build.rs"), "\"", '"');
        assert!(handler.len() > 10);
        assert_eq!(handler, manifest);
        let (main, _) = granted(include_str!("../capabilities/main.json"));
        let (compose, _) = granted(include_str!("../capabilities/compose.json"));
        let (message, _) = granted(include_str!("../capabilities/message.json"));
        for command in &handler {
            assert!(
                main.contains(command) || compose.contains(command) || message.contains(command),
                "{command} granted to no window"
            );
        }
        assert!(
            main.is_subset(&handler) && compose.is_subset(&handler) && message.is_subset(&handler)
        );
        assert!(
            main.is_disjoint(&set(MESSAGE_ONLY)),
            "main window is no message window"
        );
        let compose_only = set(COMPOSE_ONLY);
        assert!(main.is_disjoint(&compose_only), "main window may compose");
    }

    /// Printing, the signature list and downloading mail by hand are the main window's:
    /// compose windows get nothing new (they read the signatures with the accounts), and no
    /// window gets the webview plugin's print, which the app calls from Rust. The only plugin
    /// permissions are the updater's, for the About dialog, and the installer's, for the
    /// settings and the intro.
    #[test]
    fn printing_and_signatures_belong_to_the_main_window() {
        let main = include_str!("../capabilities/main.json");
        let (commands, others) = granted(main);
        for command in [
            "print_message",
            "signatures",
            "set_signatures",
            "download_message",
        ] {
            assert!(commands.contains(command), "{command}");
            assert!(!COMPOSE.contains(&command), "{command}");
        }
        assert!(
            others.iter().all(|permission| {
                permission.starts_with("core:event:")
                    || ["self-update:default", "self-install:default"]
                        .contains(&permission.as_str())
            }),
            "{others:?}"
        );
    }

    /// The lists over a mailbox's mail and the view of the next start are the main window's:
    /// a compose or message window neither lists the unread nor saves over what was open.
    #[test]
    fn all_unread_and_the_last_view_belong_to_the_main_window() {
        let (commands, _) = granted(include_str!("../capabilities/main.json"));
        for command in [
            "list_all_unread",
            "smart_inbox",
            "set_smart_inbox",
            "last_view",
            "save_last_view",
        ] {
            assert!(commands.contains(command), "{command}");
            assert!(!COMPOSE.contains(&command), "{command}");
            assert!(!MESSAGE.contains(&command), "{command}");
        }
    }

    /// The Linux windows' `app_id` is the identifier, which the bundles' desktop file names in
    /// `StartupWMClass`.
    #[test]
    fn the_linux_app_id_names_the_desktop_file() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("JSON");
        assert_eq!(conf["identifier"], super::APP_ID);
        let template = include_str!("../linux/Hermod.desktop");
        assert!(
            template.contains("StartupWMClass=org.fuchss.hermod\n"),
            "{template}"
        );
        assert!(template.contains("Exec={{exec}} %u"), "{template}");
        // A mail client: listed with the others, and the mailto: handler (the bundler fills in
        // x-scheme-handler/mailto from the deep-link schemes; a list ends with a semicolon).
        assert!(template.contains("Categories=Network;Email;"), "{template}");
        assert!(template.contains("MimeType={{mime_type}};"), "{template}");
        assert_eq!(
            conf["plugins"]["deep-link"]["desktop"]["schemes"][0],
            "mailto"
        );
        for package in ["deb", "rpm"] {
            assert_eq!(
                conf["bundle"]["linux"][package]["desktopTemplate"],
                "linux/Hermod.desktop"
            );
        }
    }

    /// A compose window gets exactly the commands it calls (no reading mail, no mailbox
    /// changes) and nothing else: no event permission, as a page listening to any target
    /// hears the events sent to every window (close requests come through a channel), and no
    /// updater or installer permission.
    #[test]
    fn the_compose_capability_grants_only_what_compose_needs() {
        let capability = include_str!("../capabilities/compose.json");
        let (commands, others) = granted(capability);
        assert_eq!(commands, set(COMPOSE));
        assert_eq!(others, BTreeSet::new());
        assert!(!capability.contains("core:event"), "{capability}");
        // Nor the updater's status and commands: updates belong to the main window's About.
        assert!(!capability.contains("self-update"), "{capability}");
        assert!(!capability.contains("self-install"), "{capability}");
        let json: serde_json::Value = serde_json::from_str(capability).expect("JSON");
        assert_eq!(json["windows"], serde_json::json!(["compose-*"]));
        let main: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/main.json")).expect("JSON");
        assert_eq!(main["windows"], serde_json::json!(["main"]));
    }

    /// A message window gets exactly what reading and acting on its message needs: no list
    /// of a mailbox's mail, no search, no settings, no event permission (changes come through
    /// a channel) and no plugin permission; it opens no other message window.
    #[test]
    fn the_message_capability_grants_only_what_reading_one_message_needs() {
        let capability = include_str!("../capabilities/message.json");
        let (commands, others) = granted(capability);
        assert_eq!(commands, set(MESSAGE));
        assert_eq!(others, BTreeSet::new());
        for command in [
            "list_messages",
            "search",
            "open_message_window",
            "set_general_settings",
        ] {
            assert!(!commands.contains(command), "{command}");
        }
        let json: serde_json::Value = serde_json::from_str(capability).expect("JSON");
        assert_eq!(json["windows"], serde_json::json!(["message-*"]));
        assert_eq!(
            format!("{}*", super::message_window::LABEL_PREFIX),
            "message-*"
        );
    }
}
