//! Commands the UI can invoke. Arguments are camelCase on the JS side; errors are plain
//! messages. The work happens in [`crate::mail`].

#![expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects `State` and deserializes arguments by value; commands cannot take references"
)]

use crate::mail::{self, CommandResult, Page, account_id};
use crate::state::AppState;
use hermod_protocol::{
    AccountSummary, AddedAccount, AddedContactsAccount, AppInfo, ComposeDraft,
    ContactsAccountSummary, DisplayMessage, FailedMail, FoundKey, MailboxSummary, MessageSummary,
    NewAccount, NewContactsAccount, RecipientKeyStatus, RecipientSuggestion, ReplyKind,
    SenderCrypto,
};
use tauri::{AppHandle, Manager, State};

/// Name and version of the app, for the UI header. The version is the workspace version, which
/// is also the bundle version (`tauri.conf.json` has no `version`).
#[tauri::command]
pub(crate) fn app_info() -> AppInfo {
    AppInfo {
        name: "Hermod".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    }
}

#[tauri::command]
pub(crate) fn list_accounts(state: State<'_, AppState>) -> Vec<AccountSummary> {
    state.engine.accounts()
}

/// Adds the account, then syncs and watches it in the background.
#[tauri::command]
pub(crate) async fn add_account(
    app: AppHandle,
    account: NewAccount,
) -> CommandResult<AddedAccount> {
    let state = app.state::<AppState>();
    let added =
        mail::add_account(&state.engine, &state.config_file, &state.passwords, account).await?;
    watch_later(app.clone(), added.account.id.clone());
    Ok(added)
}

/// The contacts accounts with their synced address books.
#[tauri::command]
pub(crate) async fn list_contacts_accounts(
    state: State<'_, AppState>,
) -> CommandResult<Vec<ContactsAccountSummary>> {
    state
        .engine
        .contacts_accounts()
        .await
        .map_err(|error| error.to_string())
}

/// Adds the contacts account, then syncs and watches it in the background.
#[tauri::command]
pub(crate) async fn add_contacts_account(
    app: AppHandle,
    account: NewContactsAccount,
) -> CommandResult<AddedContactsAccount> {
    let state = app.state::<AppState>();
    let added = crate::contacts::add_contacts_account(
        &state.engine,
        &state.config_file,
        &state.passwords,
        account,
    )
    .await?;
    watch_later(app.clone(), added.account.id.clone());
    Ok(added)
}

/// Recipients for what was typed into To, Cc or Bcc.
#[tauri::command]
pub(crate) async fn suggest_recipients(
    state: State<'_, AppState>,
    query: String,
) -> CommandResult<Vec<RecipientSuggestion>> {
    crate::contacts::suggest_recipients(&state.engine, &query).await
}

#[tauri::command]
pub(crate) async fn list_mailboxes(
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<Vec<MailboxSummary>> {
    mail::mailboxes(&state.engine, &account).await
}

/// A page of a mailbox, newest first.
#[tauri::command]
pub(crate) async fn list_messages(
    state: State<'_, AppState>,
    account: String,
    mailbox: String,
    offset: usize,
    limit: usize,
) -> CommandResult<Vec<MessageSummary>> {
    mail::messages(&state.engine, &account, &mailbox, Page { offset, limit }).await
}

#[tauri::command]
pub(crate) async fn get_message(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<DisplayMessage> {
    mail::message(&state.engine, id).await
}

/// Decrypts a message the user asked to decrypt; gpg may ask for the passphrase.
#[tauri::command]
pub(crate) async fn decrypt_message(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<DisplayMessage> {
    mail::decrypt_message(&state.engine, id).await
}

/// Sets (`set`) or clears a flag such as `\\Seen` at once; the server follows when online.
#[tauri::command]
pub(crate) async fn set_flag(
    state: State<'_, AppState>,
    id: i64,
    flag: String,
    set: bool,
) -> CommandResult<()> {
    mail::set_flag(&state.engine, id, &flag, set).await
}

/// Moves a message to another mailbox (server name) of its account.
#[tauri::command]
pub(crate) async fn move_message(
    state: State<'_, AppState>,
    id: i64,
    mailbox: String,
) -> CommandResult<()> {
    mail::move_message(&state.engine, id, &mailbox).await
}

/// Moves a message to Trash (or deletes it there for good).
#[tauri::command]
pub(crate) async fn delete_message(state: State<'_, AppState>, id: i64) -> CommandResult<()> {
    mail::delete_message(&state.engine, id).await
}

/// The compose window's fields for a reply, reply to all or forward.
#[tauri::command]
pub(crate) async fn reply_draft(
    state: State<'_, AppState>,
    id: i64,
    kind: ReplyKind,
) -> CommandResult<ComposeDraft> {
    mail::reply_draft(&state.engine, id, kind).await
}

/// Queues a message for sending; it goes out at once when online, later otherwise.
#[tauri::command]
pub(crate) async fn send_message(
    state: State<'_, AppState>,
    draft: ComposeDraft,
) -> CommandResult<()> {
    mail::send(&state.engine, draft).await
}

/// The sending account's own key and its signing and encryption defaults.
#[tauri::command]
pub(crate) async fn sender_crypto(
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<SenderCrypto> {
    mail::sender_crypto(&state.engine, &account).await
}

/// The encryption key of every recipient in the address lists (To, Cc, Bcc as typed).
#[tauri::command]
pub(crate) async fn recipient_keys(
    state: State<'_, AppState>,
    addresses: Vec<String>,
) -> CommandResult<Vec<RecipientKeyStatus>> {
    mail::recipient_keys(&state.engine, &addresses).await
}

/// Uses this key for the address from now on (the user confirmed or chose it).
#[tauri::command]
pub(crate) async fn pin_recipient_key(
    state: State<'_, AppState>,
    address: String,
    fingerprint: String,
) -> CommandResult<()> {
    mail::pin_recipient_key(&state.engine, &address, &fingerprint).await
}

/// Looks up keys for the address on the network; nothing is imported yet.
#[tauri::command]
pub(crate) async fn locate_recipient_key(
    state: State<'_, AppState>,
    address: String,
) -> CommandResult<Vec<FoundKey>> {
    mail::locate_recipient_key(&state.engine, &address).await
}

/// Imports a key found by `locate_recipient_key` after the user confirmed it, and pins it.
#[tauri::command]
pub(crate) async fn import_recipient_key(
    state: State<'_, AppState>,
    address: String,
    fingerprint: String,
) -> CommandResult<()> {
    mail::import_recipient_key(&state.engine, &address, &fingerprint).await
}

/// Outgoing mail the SMTP server refused, to retry, edit or discard.
#[tauri::command]
pub(crate) async fn failed_mail(state: State<'_, AppState>) -> CommandResult<Vec<FailedMail>> {
    mail::failed_mail(&state.engine).await
}

#[tauri::command]
pub(crate) async fn retry_failed_mail(state: State<'_, AppState>, id: i64) -> CommandResult<()> {
    mail::retry_failed_mail(&state.engine, id).await
}

#[tauri::command]
pub(crate) async fn discard_failed_mail(state: State<'_, AppState>, id: i64) -> CommandResult<()> {
    mail::discard_failed_mail(&state.engine, id).await
}

/// The compose window's fields of refused mail, to edit it.
#[tauri::command]
pub(crate) async fn failed_mail_draft(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<ComposeDraft> {
    mail::failed_mail_draft(&state.engine, id).await
}

/// Opens a web link from a message after the user confirmed it; true if opened.
#[tauri::command]
pub(crate) async fn open_url(app: AppHandle, url: String) -> CommandResult<bool> {
    crate::links::open_url(&app, &url).await
}

/// A page of the full-text search over every account, best matches first.
#[tauri::command]
pub(crate) async fn search(
    state: State<'_, AppState>,
    query: String,
    offset: usize,
    limit: usize,
) -> CommandResult<Vec<MessageSummary>> {
    mail::search(&state.engine, &query, Page { offset, limit }).await
}

/// Syncs every account in the background; progress and errors arrive as engine events.
#[tauri::command]
pub(crate) fn sync_now(app: AppHandle) {
    for account in all_account_ids(&app) {
        sync_later(app.clone(), account);
    }
}

/// The ids of the mail and the contacts accounts.
fn all_account_ids(app: &AppHandle) -> Vec<String> {
    let engine = &app.state::<AppState>().engine;
    engine
        .accounts()
        .into_iter()
        .map(|account| account.id)
        .chain(
            engine
                .contacts_account_ids()
                .into_iter()
                .map(|id| id.to_string()),
        )
        .collect()
}

/// Accounts waiting for a password (also announced by the `password-needed` event).
#[tauri::command]
pub(crate) fn password_requests(state: State<'_, AppState>) -> Vec<String> {
    state.passwords.missing()
}

/// Uses `password` for the account until the app quits, then syncs it.
#[tauri::command]
pub(crate) fn provide_password(
    app: AppHandle,
    account: String,
    password: String,
) -> CommandResult<()> {
    let id = account_id(&account)?;
    app.state::<AppState>().passwords.remember(id, password);
    sync_later(app, account);
    Ok(())
}

/// The view the UI opens first in demo mode (`HERMOD_DEMO_VIEW`); None in the real app.
#[tauri::command]
#[cfg_attr(
    feature = "demo",
    expect(
        clippy::unnecessary_wraps,
        reason = "always Some in a demo build and None in the real app"
    )
)]
pub(crate) fn demo_view() -> Option<String> {
    #[cfg(feature = "demo")]
    return Some(crate::demo::view());
    #[cfg(not(feature = "demo"))]
    None
}

/// Starts watching every configured account; called once at startup.
pub(crate) fn watch_all(app: &AppHandle) {
    for account in all_account_ids(app) {
        watch_later(app.clone(), account);
    }
}

/// Syncs the (mail or contacts) account now and then on the poll interval.
fn watch_later(app: AppHandle, account: String) {
    tauri::async_runtime::spawn(async move {
        let engine = &app.state::<AppState>().engine;
        let Ok(id) = account_id(&account) else {
            return;
        };
        // Only fails for an unknown account; syncs report their own errors as events.
        if engine.is_contacts_account(&id) {
            let _ = engine.sync_contacts(&id).await;
            let _ = engine.watch_contacts(&id).await;
        } else {
            let _ = engine.watch(&id).await;
        }
    });
}

fn sync_later(app: AppHandle, account: String) {
    tauri::async_runtime::spawn(async move {
        let engine = &app.state::<AppState>().engine;
        let Ok(id) = account_id(&account) else {
            return;
        };
        // Failures go out as `sync-failed` and `contacts-sync-failed` events.
        if engine.is_contacts_account(&id) {
            let _ = engine.sync_contacts(&id).await;
        } else {
            let _ = engine.sync(&id).await;
        }
    });
}
