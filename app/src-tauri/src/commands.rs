//! Commands the UI can invoke. Arguments are camelCase on the JS side; errors are plain
//! messages ([`CommandError`](crate::error::CommandError)). They call the engine, or
//! [`crate::mail`] where there is more to do.

#![expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects `State` and deserializes arguments by value; commands cannot take references"
)]

use crate::error::CommandResult;
use crate::mail::{self, account_id};
use crate::settings;
use crate::state::AppState;
use crate::triage;
use hermod_engine::{CalendarId, MailboxId, MessageId, PassphrasePrompt};
use hermod_protocol::{
    AccountSecurity, AccountSummary, AddedAccount, AddedDavAccount, AgendaItem, AgendaQuery,
    AppInfo, AutocryptAdvice, CalendarOverrideChange, CalendarSummary, CancelAction, ComposeDraft,
    ComposeOpen, DavAccountSummary, DavCollectionDefault, DavCollectionSync, DisplayMessage,
    FailedMail, FoundKey, GeneralSettings, HtmlPreference, HtmlScope, Identity, Invitation,
    InvitationResponse, LastView, LoginFailure, MailLayout, MailboxSummary, MessageAuthentication,
    MessageFilter, MessageSort, MessageSummary, NewAccount, NewDavAccount, PinnedKey,
    ProtectionScheme, RecipientKeyStatus, RecipientSuggestion, ReplyKind, SchemeChoice, SearchPage,
    SearchRequest, SenderCrypto, Signature, SmartInbox,
};
use tauri::{AppHandle, Manager, State};

/// Name and version of the app, for the UI header, the system's regional format for its dates,
/// and the system's time zone for new events. The version is the workspace version, which is also the bundle version
/// (`tauri.conf.json` has no `version`).
#[tauri::command]
pub(crate) fn app_info() -> AppInfo {
    AppInfo {
        name: "Hermod".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        regional: crate::regional::regional_format(),
        time_zone: crate::regional::time_zone(),
    }
}

#[tauri::command]
pub(crate) fn list_accounts(state: State<'_, AppState>) -> Vec<AccountSummary> {
    state.engine.accounts()
}

/// Tries the logins to the servers of an account that is not added yet; nothing is saved.
/// Returns what failed, if anything did.
#[tauri::command]
pub(crate) async fn check_account_login(
    state: State<'_, AppState>,
    account: NewAccount,
) -> CommandResult<Option<LoginFailure>> {
    Box::pin(mail::check_account_login(&state.engine, &account)).await
}

/// Adds the account, then syncs and watches it in the background.
#[tauri::command]
pub(crate) async fn add_account(
    app: AppHandle,
    account: NewAccount,
) -> CommandResult<AddedAccount> {
    let state = app.state::<AppState>();
    let added = mail::add_account(&state.engine, &state.passwords, account).await?;
    watch_later(app.clone(), added.account.id.clone());
    Ok(added)
}

/// Tries the logins of a mail account as edited; nothing is saved. Returns what failed, if
/// anything did.
#[tauri::command]
pub(crate) async fn check_account_edit(
    state: State<'_, AppState>,
    account: NewAccount,
) -> CommandResult<Option<LoginFailure>> {
    Box::pin(mail::check_account_edit(
        &state.engine,
        &state.passwords,
        &account,
    ))
    .await
}

/// Changes the settings of a mail account (its id stays); it reconnects with them.
#[tauri::command]
pub(crate) async fn update_account(
    state: State<'_, AppState>,
    account: NewAccount,
) -> CommandResult<AddedAccount> {
    mail::update_account(&state.engine, &state.passwords, account).await
}

/// Removes a mail or DAV account with its stored mail, contacts and calendars and its password.
#[tauri::command]
pub(crate) async fn remove_account(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> CommandResult<()> {
    let result = mail::remove_account(&state.engine, &state.passwords, &id).await;
    crate::dav::forget_declined(Some(id.trim()));
    crate::badge::refresh_later(&app);
    crate::message_window::refresh_later(&app);
    result
}

/// How far removing the account `id` is; None if it is not being removed (yet or any more).
#[tauri::command]
pub(crate) fn removal_progress(id: &str) -> Option<hermod_protocol::RemovalProgress> {
    mail::removal_progress(id)
}

/// The DAV accounts with their synced address books and calendars.
#[tauri::command]
pub(crate) async fn list_dav_accounts(
    state: State<'_, AppState>,
) -> CommandResult<Vec<DavAccountSummary>> {
    Ok(state.engine.dav_accounts().await?)
}

/// Adds the DAV account, then syncs and watches it in the background.
#[tauri::command]
pub(crate) async fn add_dav_account(
    app: AppHandle,
    account: NewDavAccount,
) -> CommandResult<AddedDavAccount> {
    let state = app.state::<AppState>();
    let added = crate::dav::add_dav_account(&state.engine, &state.passwords, account).await?;
    watch_later(app.clone(), added.account.id.clone());
    Ok(added)
}

/// Changes the settings of a DAV account (its id stays). With `discard_waiting`, changes
/// still waiting for the server of the contacts or events it switches off are discarded.
#[tauri::command]
pub(crate) async fn update_dav_account(
    state: State<'_, AppState>,
    account: NewDavAccount,
    discard_waiting: Option<bool>,
) -> CommandResult<AddedDavAccount> {
    let discard = discard_waiting.unwrap_or(false);
    crate::dav::update_dav_account_as(&state.engine, &state.passwords, account, discard).await
}

/// Switches the sync of an address book or calendar on or off. Off, its contacts or events
/// are deleted here, unless changes to them have not reached the server (then it stays on and
/// the error says why); on, it is synced afresh in the background.
#[tauri::command]
pub(crate) async fn set_dav_collection_sync(
    state: State<'_, AppState>,
    change: DavCollectionSync,
) -> CommandResult<()> {
    let account = account_id(&change.account)?;
    Ok(state
        .engine
        .set_collection_sync(&account, change.kind, &change.href, change.synced)
        .await?)
}

/// Chooses the address book or calendar new contacts or events go to (or none).
#[tauri::command]
pub(crate) async fn set_default_dav_collection(
    state: State<'_, AppState>,
    change: DavCollectionDefault,
) -> CommandResult<()> {
    let account = account_id(&change.account)?;
    Ok(state
        .engine
        .set_default_collection(&account, change.kind, change.href.as_deref())
        .await?)
}

/// Sets the user's own settings of a calendar (read-only in Hermod, colour, name), kept in the
/// accounts file only and never sent to the server.
#[tauri::command]
pub(crate) async fn set_calendar_override(
    state: State<'_, AppState>,
    change: CalendarOverrideChange,
) -> CommandResult<()> {
    let account = account_id(&change.account)?;
    Ok(state
        .engine
        .set_calendar_override(&account, &change.href, change.settings)
        .await?)
}

/// Uses the address a DAV account's discovery was last redirected to as its URL, if it is
/// `target`, the one the user was shown, and syncs the account again. A new server needs the
/// password typed again, and a native window (not the page) asks the user, naming the address.
#[tauri::command]
pub(crate) async fn confirm_dav_redirect(
    app: AppHandle,
    state: State<'_, AppState>,
    account: String,
    target: String,
    password: String,
) -> CommandResult<()> {
    let ask = |question: String| async {
        let (answer, answered) = tokio::sync::oneshot::channel();
        crate::window::message_dialog(&app, question)
            .title("Use this address?")
            .kind(tauri_plugin_dialog::MessageDialogKind::Warning)
            .buttons(tauri_plugin_dialog::MessageDialogButtons::OkCancelCustom(
                "Use it".to_owned(),
                "Cancel".to_owned(),
            ))
            .show(move |agreed| {
                let _ = answer.send(agreed);
            });
        answered.await.unwrap_or(false)
    };
    crate::dav::confirm_dav_redirect(
        &state.engine,
        &state.passwords,
        (&account, &target),
        password,
        ask,
    )
    .await?;
    watch_later(app.clone(), account);
    Ok(())
}

/// The synced calendars of every DAV account.
#[tauri::command]
pub(crate) async fn list_calendars(
    state: State<'_, AppState>,
) -> CommandResult<Vec<CalendarSummary>> {
    Ok(state.engine.calendars().await?)
}

/// The event occurrences in the query's range, by start.
#[tauri::command]
pub(crate) async fn agenda(
    state: State<'_, AppState>,
    query: AgendaQuery,
) -> CommandResult<Vec<AgendaItem>> {
    Ok(state.engine.agenda(query).await?)
}

/// The invitation, cancellation or reply in a message, if it has one.
#[tauri::command]
pub(crate) async fn get_invitation(
    state: State<'_, AppState>,
    id: i64,
    utc_offset: i32,
) -> CommandResult<Option<Invitation>> {
    Ok(state.engine.invitation(MessageId(id), utc_offset).await?)
}

/// Answers the invitation in a message (only on the user's click).
#[tauri::command]
pub(crate) async fn respond_to_invitation(
    state: State<'_, AppState>,
    id: i64,
    response: InvitationResponse,
    calendar: Option<i64>,
    allow_unverified: bool,
) -> CommandResult<()> {
    Ok(state
        .engine
        .respond_to_invitation(
            MessageId(id),
            response,
            calendar.map(CalendarId),
            allow_unverified,
        )
        .await?)
}

/// Applies the cancellation in a message to the user's calendar (only on the user's click).
#[tauri::command]
pub(crate) async fn apply_cancellation(
    state: State<'_, AppState>,
    id: i64,
    action: CancelAction,
    allow_unverified: bool,
) -> CommandResult<()> {
    Ok(state
        .engine
        .apply_cancellation(MessageId(id), action, allow_unverified)
        .await?)
}

/// Applies an attendee's reply in a message to the user's event (only on the user's click).
#[tauri::command]
pub(crate) async fn apply_reply(
    state: State<'_, AppState>,
    id: i64,
    allow_unverified: bool,
) -> CommandResult<()> {
    Ok(state
        .engine
        .apply_reply(MessageId(id), allow_unverified)
        .await?)
}

/// Recipients for what was typed into To, Cc or Bcc.
#[tauri::command]
pub(crate) async fn suggest_recipients(
    state: State<'_, AppState>,
    query: String,
) -> CommandResult<Vec<RecipientSuggestion>> {
    crate::dav::suggest_recipients(&state.engine, &query).await
}

#[tauri::command]
pub(crate) async fn list_mailboxes(
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<Vec<MailboxSummary>> {
    Ok(state.engine.mailboxes(&account_id(&account)?).await?)
}

/// Creates a folder in `parent` (or at the top); its id.
#[tauri::command]
pub(crate) async fn create_mailbox(
    state: State<'_, AppState>,
    account: String,
    parent: Option<i64>,
    name: String,
) -> CommandResult<i64> {
    let parent = parent.map(MailboxId);
    let created = state
        .engine
        .create_mailbox(&account_id(&account)?, parent, &name)
        .await?;
    Ok(created.0)
}

/// Renames a folder and puts it into `parent` (or at the top); folders inside it move along.
#[tauri::command]
pub(crate) async fn rename_mailbox(
    state: State<'_, AppState>,
    mailbox: i64,
    parent: Option<i64>,
    name: String,
) -> CommandResult<()> {
    let parent = parent.map(MailboxId);
    Ok(state
        .engine
        .rename_mailbox(MailboxId(mailbox), parent, &name)
        .await?)
}

/// Deletes a folder after moving its messages to Trash.
#[tauri::command]
pub(crate) async fn delete_mailbox(state: State<'_, AppState>, mailbox: i64) -> CommandResult<()> {
    Ok(state.engine.delete_mailbox(MailboxId(mailbox)).await?)
}

/// A page of a mailbox, newest first.
#[tauri::command]
pub(crate) async fn list_messages(
    state: State<'_, AppState>,
    mailbox: i64,
    offset: usize,
    limit: usize,
) -> CommandResult<Vec<MessageSummary>> {
    Ok(state
        .engine
        .messages(MailboxId(mailbox), offset, limit)
        .await?)
}

/// The message for the reader. Selecting a message never makes gpg ask for a passphrase
/// (stepping through the list, or mail sent to provoke it, would raise one prompt after the
/// other): encrypted mail whose key is locked comes back locked, to be decrypted on request
/// with [`decrypt_message`].
#[tauri::command]
pub(crate) async fn get_message(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<DisplayMessage> {
    let message = state
        .engine
        .open_message(MessageId(id), PassphrasePrompt::Never)
        .await?;
    Ok(crate::links::route_message(message))
}

/// Checks the DKIM signatures and DMARC of a message's sending domain with DNS (the reader
/// asks after showing it; the result is kept).
#[tauri::command]
pub(crate) async fn check_message_authentication(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<MessageAuthentication> {
    Ok(state.engine.verify_domain(MessageId(id)).await?)
}

/// Decrypts a message the user asked to decrypt; gpg may ask for the passphrase.
#[tauri::command]
pub(crate) async fn decrypt_message(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<DisplayMessage> {
    let message = state
        .engine
        .open_message(MessageId(id), PassphrasePrompt::Allow)
        .await?;
    Ok(crate::links::route_message(message))
}

/// Sets (`set`) or clears a flag such as `\\Seen` on the messages at once; the server
/// follows when online. Returns the action (a flag change is undone by setting it back).
#[tauri::command]
pub(crate) async fn set_flags(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    ids: Vec<i64>,
    flag: String,
    set: bool,
) -> CommandResult<i64> {
    let result = triage::set_flags(&state.engine, &ids, &flag, set).await;
    crate::badge::refresh_later(window.app_handle());
    crate::message_window::changed(window.app_handle(), window.label());
    result
}

/// Marks every message of a mailbox read (also those no list loaded); returns how many were
/// unread.
#[tauri::command]
pub(crate) async fn mark_mailbox_read(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    mailbox: i64,
) -> CommandResult<usize> {
    let result = state.engine.mark_mailbox_read(MailboxId(mailbox)).await;
    crate::badge::refresh_later(window.app_handle());
    crate::message_window::changed(window.app_handle(), window.label());
    Ok(result?)
}

/// Moves messages to another mailbox of their account as one action, held for the undo window.
#[tauri::command]
pub(crate) async fn move_messages(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    ids: Vec<i64>,
    mailbox: i64,
) -> CommandResult<i64> {
    let result = triage::move_messages(&state.engine, &ids, mailbox).await;
    crate::badge::refresh_later(window.app_handle());
    crate::message_window::changed(window.app_handle(), window.label());
    result
}

/// Moves messages to Trash (or deletes those in there for good) as one action, held for the
/// undo window.
#[tauri::command]
pub(crate) async fn delete_messages(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> CommandResult<i64> {
    let result = triage::delete_messages(&state.engine, &ids).await;
    crate::badge::refresh_later(window.app_handle());
    crate::message_window::changed(window.app_handle(), window.label());
    result
}

/// What deleting the messages would do: (deleted for good, of those beyond undo).
#[tauri::command]
pub(crate) async fn delete_plan(
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> CommandResult<(usize, usize)> {
    triage::delete_plan(&state.engine, &ids).await
}

/// Moves messages to the Archive mailbox of their account as one action.
#[tauri::command]
pub(crate) async fn archive_messages(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> CommandResult<i64> {
    let result = triage::archive_messages(&state.engine, &ids).await;
    crate::badge::refresh_later(window.app_handle());
    crate::message_window::changed(window.app_handle(), window.label());
    result
}

/// Moves messages to the Junk mailbox of their account as one action.
#[tauri::command]
pub(crate) async fn junk_messages(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> CommandResult<i64> {
    let result = triage::junk_messages(&state.engine, &ids).await;
    crate::badge::refresh_later(window.app_handle());
    crate::message_window::changed(window.app_handle(), window.label());
    result
}

/// Takes back a move, delete, archive or junk action while the undo window holds it.
#[tauri::command]
pub(crate) async fn undo_action(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    action: i64,
) -> CommandResult<()> {
    let result = triage::undo(&state.engine, action).await;
    crate::badge::refresh_later(window.app_handle());
    crate::message_window::changed(window.app_handle(), window.label());
    result
}

/// Takes sent mail back while the undo window holds it; returns what the compose window opens.
#[tauri::command]
pub(crate) async fn undo_send(
    state: State<'_, AppState>,
    action: i64,
) -> CommandResult<ComposeOpen> {
    triage::undo_send(&state.engine, action).await
}

/// How long changes and sent mail can be undone, in seconds (0: not at all).
#[tauri::command]
pub(crate) fn undo_seconds(state: State<'_, AppState>) -> u64 {
    state.engine.preferences().undo.seconds
}

/// The message ids of a mailbox in the list's order (newest first without `sort`): those that
/// pass `filter` (every one without it), and those of `keep` listed there whatever the filter.
#[tauri::command]
pub(crate) async fn list_message_ids(
    state: State<'_, AppState>,
    mailbox: i64,
    sort: Option<MessageSort>,
    filter: Option<MessageFilter>,
    keep: Option<Vec<i64>>,
) -> CommandResult<Vec<i64>> {
    let listing = triage::Listing {
        sort: sort.unwrap_or_default(),
        filter: filter.unwrap_or_default(),
        keep: keep.unwrap_or_default(),
    };
    triage::message_ids(&state.engine, mailbox, listing).await
}

/// The message ids of All unread in the list's order: the unread mail of its folders that
/// passes `filter`, and those of `keep` still there though they are read by now (those of
/// `selected` whatever marks the filter asks for).
#[tauri::command]
pub(crate) async fn list_all_unread(
    state: State<'_, AppState>,
    sort: MessageSort,
    filter: MessageFilter,
    keep: Vec<i64>,
    selected: Vec<i64>,
) -> CommandResult<Vec<i64>> {
    let listing = triage::Listing { sort, filter, keep };
    triage::all_unread_ids(&state.engine, listing, &selected).await
}

/// The rows of a list page, by their message ids (in no particular order).
#[tauri::command]
pub(crate) async fn list_message_summaries(
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> CommandResult<Vec<MessageSummary>> {
    triage::message_summaries(&state.engine, &ids).await
}

/// Local changes and outgoing mail waiting for the server, by account.
#[tauri::command]
pub(crate) async fn pending_changes(
    state: State<'_, AppState>,
) -> CommandResult<std::collections::BTreeMap<String, usize>> {
    triage::pending_changes(&state.engine).await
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

/// Queues a message for sending; it goes out when online, after the undo window. Returns the
/// action for `undo_send`.
#[tauri::command]
pub(crate) async fn send_message(
    state: State<'_, AppState>,
    draft: ComposeDraft,
) -> CommandResult<i64> {
    mail::send(&state.engine, draft).await
}

/// The sending account's own key (`OpenPGP`) or certificate (S/MIME) and its signing and
/// encryption defaults.
#[tauri::command]
pub(crate) async fn sender_crypto(
    state: State<'_, AppState>,
    account: String,
    scheme: ProtectionScheme,
) -> CommandResult<SenderCrypto> {
    Ok(state
        .engine
        .sender_crypto(&account_id(&account)?, scheme)
        .await?)
}

/// The encryption key or certificate in `scheme` of every recipient in the address lists
/// (To, Cc, Bcc as typed) of a message from `account`.
#[tauri::command]
pub(crate) async fn recipient_keys(
    state: State<'_, AppState>,
    account: String,
    scheme: ProtectionScheme,
    addresses: Vec<String>,
) -> CommandResult<Vec<RecipientKeyStatus>> {
    mail::recipient_keys(&state.engine, &account, scheme, &addresses).await
}

/// What Autocrypt suggests for a message from `account` to the address lists (a suggestion
/// the compose window shows; never applied by itself).
#[tauri::command]
pub(crate) async fn autocrypt_advice(
    state: State<'_, AppState>,
    account: String,
    addresses: Vec<String>,
) -> CommandResult<AutocryptAdvice> {
    mail::autocrypt_advice(&state.engine, &account, &addresses).await
}

/// Whether the recipients decide the scheme (`OpenPGP` or S/MIME), or the user must.
#[tauri::command]
pub(crate) async fn scheme_choice(
    state: State<'_, AppState>,
    account: String,
    addresses: Vec<String>,
) -> CommandResult<SchemeChoice> {
    mail::scheme_choice(&state.engine, &account, &addresses).await
}

/// Uses this key or certificate for the address from now on (the user confirmed or chose it).
#[tauri::command]
pub(crate) async fn pin_recipient_key(
    state: State<'_, AppState>,
    scheme: ProtectionScheme,
    address: String,
    fingerprint: String,
) -> CommandResult<()> {
    Ok(state
        .engine
        .pin_recipient_key(scheme, &address, &fingerprint)
        .await?)
}

/// Looks up keys for the address on the network; nothing is imported yet.
#[tauri::command]
pub(crate) async fn locate_recipient_key(
    state: State<'_, AppState>,
    address: String,
) -> CommandResult<Vec<FoundKey>> {
    Ok(state.engine.locate_recipient_key(&address).await?)
}

/// Imports a key found by `locate_recipient_key` after the user confirmed it, and pins it.
#[tauri::command]
pub(crate) async fn import_recipient_key(
    state: State<'_, AppState>,
    address: String,
    fingerprint: String,
) -> CommandResult<()> {
    Ok(state
        .engine
        .import_recipient_key(&address, &fingerprint)
        .await?)
}

/// Outgoing mail the SMTP server refused, to retry, edit or discard; not the mail being edited
/// in a compose window.
#[tauri::command]
pub(crate) async fn failed_mail(
    state: State<'_, AppState>,
    windows: State<'_, crate::compose::ComposeWindows>,
) -> CommandResult<Vec<FailedMail>> {
    let mut failed = state.engine.failed_mail().await?;
    let editing = windows.failed_being_edited();
    failed.retain(|mail| !editing.contains(&mail.id));
    Ok(failed)
}

#[tauri::command]
pub(crate) async fn retry_failed_mail(state: State<'_, AppState>, id: i64) -> CommandResult<()> {
    Ok(state.engine.retry_failed_mail(id).await?)
}

#[tauri::command]
pub(crate) async fn discard_failed_mail(state: State<'_, AppState>, id: i64) -> CommandResult<()> {
    Ok(state.engine.discard_failed_mail(id).await?)
}

/// The compose window's fields of refused mail, to edit it.
#[tauri::command]
pub(crate) async fn failed_mail_draft(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<ComposeDraft> {
    mail::failed_mail_draft(&state.engine, id).await
}

/// Opens a link from a message: a web link after the user confirmed it, a `mailto:` link in
/// compose; true if opened.
#[tauri::command]
pub(crate) async fn open_url(app: AppHandle, url: String) -> CommandResult<bool> {
    crate::links::open_url(&app, &url).await
}

/// Opens an attachment with the system's default app (programs and scripts are only offered
/// to be saved); true if opened.
#[tauri::command]
pub(crate) async fn open_attachment(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    part: u32,
) -> CommandResult<bool> {
    crate::attachments::open(&app, &state.engine, id, part).await
}

/// Saves an attachment where the user chooses; true if saved.
#[tauri::command]
pub(crate) async fn save_attachment(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    part: u32,
) -> CommandResult<bool> {
    crate::attachments::save(&app, &state.engine, id, part).await
}

/// Saves every attachment of a message into a folder the user chooses; how many.
#[tauri::command]
pub(crate) async fn save_all_attachments(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<usize> {
    crate::attachments::save_all(&app, &state.engine, id).await
}

/// The remembered choices to show mail from `sender` as HTML.
#[tauri::command]
pub(crate) async fn html_preference(
    state: State<'_, AppState>,
    sender: String,
) -> CommandResult<HtmlPreference> {
    Ok(state.engine.html_preference(&sender).await?)
}

/// Remembers (or with `show` None forgets) whether mail from `sender`, its domain or all mail
/// opens as HTML.
#[tauri::command]
pub(crate) async fn set_html_preference(
    state: State<'_, AppState>,
    sender: String,
    scope: HtmlScope,
    show: Option<bool>,
) -> CommandResult<()> {
    Ok(state
        .engine
        .set_html_preference(&sender, scope, show)
        .await?)
}

/// A page of the search (filters, scope, order), continuing after `request.after`.
#[tauri::command]
pub(crate) async fn search(
    state: State<'_, AppState>,
    request: SearchRequest,
) -> CommandResult<SearchPage> {
    Ok(state.engine.search_page(&request).await?)
}

/// Syncs every account in the background; progress and errors arrive as engine events.
#[tauri::command]
pub(crate) fn sync_now(app: AppHandle) {
    for account in all_account_ids(&app) {
        sync_later(app.clone(), account);
    }
}

/// The ids of the mail and the DAV accounts.
fn all_account_ids(app: &AppHandle) -> Vec<String> {
    let engine = &app.state::<AppState>().engine;
    engine
        .accounts()
        .into_iter()
        .map(|account| account.id)
        .chain(
            engine
                .dav_account_ids()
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

/// The current connection state of each mail account that has one (also announced by
/// `ConnectionChanged` events), for a window that starts after the engine connected.
#[tauri::command]
pub(crate) async fn connection_states(
    state: State<'_, AppState>,
) -> CommandResult<std::collections::BTreeMap<String, hermod_protocol::ConnectionState>> {
    Ok(state.engine.connection_states().await)
}

/// Stores `password` in the OS keyring (replacing a refused one) and uses it, then syncs the
/// account. Returns why the keyring refused it, if it did: the password is then kept until the
/// app quits.
#[tauri::command]
pub(crate) async fn provide_password(
    app: AppHandle,
    account: String,
    password: String,
) -> CommandResult<Option<String>> {
    let id = account_id(&account)?;
    let keyring_error = mail::keep_password(&app.state::<AppState>().passwords, &id, password);
    sync_later(app, account);
    Ok(keyring_error)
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

/// Syncs the (mail or DAV) account now and then on the poll interval.
pub(crate) fn watch_later(app: AppHandle, account: String) {
    tauri::async_runtime::spawn(async move {
        let engine = &app.state::<AppState>().engine;
        let Ok(id) = account_id(&account) else {
            return;
        };
        // Only fails for an unknown account; syncs report their own errors as events.
        if engine.is_dav_account(&id) {
            let _ = engine.sync_dav(&id).await;
            let _ = engine.watch_dav(&id).await;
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
        // Failures go out as `sync-failed` and `dav-sync-failed` events.
        if engine.is_dav_account(&id) {
            let _ = engine.sync_dav(&id).await;
        } else {
            let _ = engine.sync(&id).await;
        }
    });
}

/// The General preferences.
#[tauri::command]
pub(crate) async fn general_settings(state: State<'_, AppState>) -> CommandResult<GeneralSettings> {
    settings::general_settings(&state.engine).await
}

/// Changes and saves the General preferences.
#[tauri::command]
pub(crate) async fn set_general_settings(
    state: State<'_, AppState>,
    settings: GeneralSettings,
) -> CommandResult<()> {
    settings::set_general_settings(&state.engine, settings).await
}

/// The settings of All unread.
#[tauri::command]
pub(crate) fn smart_inbox(state: State<'_, AppState>) -> SmartInbox {
    state.engine.smart_inbox()
}

/// Changes and saves the settings of All unread.
#[tauri::command]
pub(crate) async fn set_smart_inbox(
    state: State<'_, AppState>,
    settings: SmartInbox,
) -> CommandResult<()> {
    Ok(state.engine.set_smart_inbox(settings).await?)
}

/// The view that was open when Hermod was closed; None at a first start.
#[tauri::command]
pub(crate) async fn last_view(state: State<'_, AppState>) -> CommandResult<Option<LastView>> {
    Ok(state.engine.last_view().await)
}

/// Keeps the open view for the next start.
#[tauri::command]
pub(crate) async fn save_last_view(
    state: State<'_, AppState>,
    view: LastView,
) -> CommandResult<()> {
    Ok(state.engine.save_last_view(view).await?)
}

/// Changes and saves only the mail layout, the list height above the reader, the sidebar
/// width and the order of the message list.
#[tauri::command]
pub(crate) async fn set_mail_layout(
    state: State<'_, AppState>,
    layout: MailLayout,
    list_height: Option<u32>,
    sidebar_width: Option<u32>,
    message_sort: MessageSort,
) -> CommandResult<()> {
    settings::set_mail_layout(
        &state.engine,
        layout,
        list_height,
        sidebar_width,
        message_sort,
    )
    .await
}

/// The edit form of a mail account (without its password).
#[tauri::command]
pub(crate) fn account_form(
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<NewAccount> {
    settings::account_form(&state.engine, &account)
}

/// Replaces the sender identities of an account.
#[tauri::command]
pub(crate) async fn set_identities(
    state: State<'_, AppState>,
    account: String,
    identities: Vec<Identity>,
) -> CommandResult<()> {
    settings::set_identities(&state.engine, &account, identities).await
}

/// The named signatures.
#[tauri::command]
pub(crate) fn signatures(state: State<'_, AppState>) -> Vec<Signature> {
    settings::signatures(&state.engine)
}

/// Replaces the named signatures; answers them as saved.
#[tauri::command]
pub(crate) async fn set_signatures(
    state: State<'_, AppState>,
    signatures: Vec<Signature>,
) -> CommandResult<Vec<Signature>> {
    settings::set_signatures(&state.engine, signatures).await
}

/// Prints the open message: the main window's print view, the only part its print
/// stylesheet shows.
#[tauri::command]
pub(crate) fn print_message(window: tauri::WebviewWindow) -> CommandResult<()> {
    Ok(crate::printing::print(&window)?)
}

/// The security settings of an account.
#[tauri::command]
pub(crate) fn account_security(
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<AccountSecurity> {
    settings::account_security(&state.engine, &account)
}

/// Changes the security settings of an account.
#[tauri::command]
pub(crate) async fn set_account_security(
    state: State<'_, AppState>,
    account: String,
    security: AccountSecurity,
) -> CommandResult<()> {
    settings::set_account_security(&state.engine, &account, security).await
}

/// Moves a mail account one place up or down in the list of accounts.
#[tauri::command]
pub(crate) async fn move_account(
    state: State<'_, AppState>,
    account: String,
    direction: hermod_protocol::MoveDirection,
) -> CommandResult<()> {
    settings::move_account(&state.engine, &account, direction).await
}

/// The calendar a mail account's invitations go to (None: the default calendar).
#[tauri::command]
pub(crate) async fn invitation_calendar(
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<Option<hermod_protocol::AccountCalendar>> {
    settings::invitation_calendar(&state.engine, &account).await
}

/// Chooses the calendar a mail account's invitations go to (None: the default calendar).
#[tauri::command]
pub(crate) async fn set_invitation_calendar(
    state: State<'_, AppState>,
    account: String,
    calendar: Option<hermod_protocol::AccountCalendar>,
) -> CommandResult<()> {
    settings::set_invitation_calendar(&state.engine, &account, calendar).await
}

/// Every pinned recipient key.
#[tauri::command]
pub(crate) async fn pinned_keys(state: State<'_, AppState>) -> CommandResult<Vec<PinnedKey>> {
    settings::pinned_keys(&state.engine).await
}

/// Forgets a pinned recipient key.
#[tauri::command]
pub(crate) async fn forget_pinned_key(
    state: State<'_, AppState>,
    scheme: ProtectionScheme,
    address: String,
) -> CommandResult<()> {
    settings::forget_pinned_key(&state.engine, scheme, &address).await
}
