//! Declares the app commands so that capabilities, not the mere existence of a handler, decide
//! which window may call them. Keep this list equal to `generate_handler!` in `src/lib.rs`
//! (the `command_manifest` test checks it) and grant a new command in `capabilities/`
//! as `allow-<name with dashes>`.

/// Every command of the app. Windows other than `main` get their own capability file.
const COMMANDS: &[&str] = &[
    "app_info",
    "list_accounts",
    "add_account",
    "list_dav_accounts",
    "add_dav_account",
    "list_calendars",
    "agenda",
    "get_invitation",
    "respond_to_invitation",
    "apply_cancellation",
    "apply_reply",
    "suggest_recipients",
    "list_mailboxes",
    "list_messages",
    "get_message",
    "decrypt_message",
    "check_message_authentication",
    "search",
    "set_flags",
    "move_messages",
    "delete_messages",
    "delete_plan",
    "archive_messages",
    "junk_messages",
    "undo_action",
    "undo_send",
    "undo_seconds",
    "list_message_ids",
    "pending_changes",
    "reply_draft",
    "send_message",
    "failed_mail",
    "sender_crypto",
    "recipient_keys",
    "autocrypt_advice",
    "scheme_choice",
    "pin_recipient_key",
    "locate_recipient_key",
    "import_recipient_key",
    "retry_failed_mail",
    "discard_failed_mail",
    "failed_mail_draft",
    "open_url",
    "open_attachment",
    "save_attachment",
    "save_all_attachments",
    "html_preference",
    "set_html_preference",
    "sync_now",
    "password_requests",
    "provide_password",
    "demo_view",
    "open_compose",
    "compose_start",
    "save_draft",
    "send_compose",
    "discard_draft",
    "list_drafts",
    "compose_title",
    "close_compose",
    "update_account",
    "remove_account",
    "update_dav_account",
];

fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("failed to run tauri-build");
}
