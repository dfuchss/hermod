//! Typed wrappers of the backend commands.

use crate::tauri::call;
use hermod_protocol::{
    AccountStorage, AccountSummary, AddedAccount, AddedDavAccount, AgendaItem, AgendaQuery,
    AppInfo, AutocryptAdvice, CalendarSummary, CancelAction, ComposeDraft, DisplayMessage,
    DownloadOptions, FailedMail, FoundKey, FreeSpace, FreeSpaceRequest, Invitation,
    InvitationResponse, MailboxSummary, MessageAuthentication, MessageSummary, NewAccount,
    NewDavAccount, ProtectionScheme, RecipientKeyStatus, RecipientSuggestion, ReplyKind,
    SchemeChoice, SearchPage, SearchRequest, SenderCrypto, ServerSearchRequest, ServerSearchResult,
};
use serde::Serialize;

thread_local! {
    /// The app info, asked for once: it does not change while the app runs.
    static APP_INFO: std::cell::RefCell<Option<AppInfo>> = const { std::cell::RefCell::new(None) };
}

/// Name, version and regional format of the app; the backend is asked the first time only.
pub(crate) async fn app_info() -> Result<AppInfo, String> {
    if let Some(info) = APP_INFO.with_borrow(Clone::clone) {
        return Ok(info);
    }
    let info: AppInfo = call("app_info", ()).await?;
    APP_INFO.set(Some(info.clone()));
    Ok(info)
}

/// Prints the main window (its print view, laid out by [`crate::printing`]).
pub(crate) async fn print_message() -> Result<(), String> {
    call("print_message", ()).await
}

pub(crate) async fn list_accounts() -> Result<Vec<AccountSummary>, String> {
    call("list_accounts", ()).await
}

#[derive(Serialize)]
struct AddAccountArguments<'a> {
    account: &'a NewAccount,
}

pub(crate) async fn add_account(account: &NewAccount) -> Result<AddedAccount, String> {
    call("add_account", AddAccountArguments { account }).await
}

#[derive(Serialize)]
struct AddDavAccountArguments<'a> {
    account: &'a NewDavAccount,
}

pub(crate) async fn add_dav_account(account: &NewDavAccount) -> Result<AddedDavAccount, String> {
    call("add_dav_account", AddDavAccountArguments { account }).await
}

#[derive(Serialize)]
struct QueryArgument<'a> {
    query: &'a str,
}

/// Contacts, then addresses from stored mail, for what was typed into an address field.
pub(crate) async fn suggest_recipients(query: &str) -> Result<Vec<RecipientSuggestion>, String> {
    call("suggest_recipients", QueryArgument { query }).await
}

#[derive(Serialize)]
struct AccountArgument<'a> {
    account: &'a str,
}

pub(crate) async fn list_mailboxes(account: &str) -> Result<Vec<MailboxSummary>, String> {
    call("list_mailboxes", AccountArgument { account }).await
}

#[derive(Serialize)]
struct CreateMailboxArguments<'a> {
    account: &'a str,
    parent: Option<i64>,
    name: &'a str,
}

/// Creates a folder; its id.
pub(crate) async fn create_mailbox(
    account: &str,
    parent: Option<i64>,
    name: &str,
) -> Result<i64, String> {
    call(
        "create_mailbox",
        CreateMailboxArguments {
            account,
            parent,
            name,
        },
    )
    .await
}

#[derive(Serialize)]
struct RenameMailboxArguments<'a> {
    mailbox: i64,
    parent: Option<i64>,
    name: &'a str,
}

/// Renames a folder and puts it into `parent` (None: at the top).
pub(crate) async fn rename_mailbox(
    mailbox: i64,
    parent: Option<i64>,
    name: &str,
) -> Result<(), String> {
    call(
        "rename_mailbox",
        RenameMailboxArguments {
            mailbox,
            parent,
            name,
        },
    )
    .await
}

/// Marks every message of a folder read; returns how many were unread.
pub(crate) async fn mark_mailbox_read(mailbox: i64) -> Result<usize, String> {
    call("mark_mailbox_read", MailboxArgument { mailbox }).await
}

/// Deletes a folder, its messages going to Trash first.
pub(crate) async fn delete_mailbox(mailbox: i64) -> Result<(), String> {
    call("delete_mailbox", MailboxArgument { mailbox }).await
}

#[derive(Serialize)]
struct ListMessagesArguments {
    mailbox: i64,
    offset: usize,
    limit: usize,
}

/// A page of a mailbox (by its id), newest first.
pub(crate) async fn list_messages(
    mailbox: i64,
    offset: usize,
    limit: usize,
) -> Result<Vec<MessageSummary>, String> {
    let arguments = ListMessagesArguments {
        mailbox,
        offset,
        limit,
    };
    call("list_messages", arguments).await
}

#[derive(Serialize)]
struct SearchArguments<'a> {
    request: &'a SearchRequest,
}

/// A keyset page of the search; `request.after` continues after an earlier page.
pub(crate) async fn search(request: &SearchRequest) -> Result<SearchPage, String> {
    call("search", SearchArguments { request }).await
}

#[derive(Serialize)]
struct MessageArgument {
    id: i64,
}

pub(crate) async fn get_message(id: i64) -> Result<DisplayMessage, String> {
    call("get_message", MessageArgument { id }).await
}

/// Checks the sending domain of a message (DKIM, DMARC) with DNS; takes up to a few seconds.
pub(crate) async fn check_message_authentication(id: i64) -> Result<MessageAuthentication, String> {
    call("check_message_authentication", MessageArgument { id }).await
}

/// The message decrypted on request; gpg may ask for the passphrase.
pub(crate) async fn decrypt_message(id: i64) -> Result<DisplayMessage, String> {
    call("decrypt_message", MessageArgument { id }).await
}

pub(crate) async fn sync_now() -> Result<(), String> {
    call("sync_now", ()).await
}

pub(crate) async fn password_requests() -> Result<Vec<String>, String> {
    call("password_requests", ()).await
}

/// The accounts' connection states the engine reported before this window listened.
pub(crate) async fn connection_states()
-> Result<std::collections::BTreeMap<String, hermod_protocol::ConnectionState>, String> {
    call("connection_states", ()).await
}

#[derive(Serialize)]
struct PasswordArguments<'a> {
    account: &'a str,
    password: &'a str,
}

pub(crate) async fn provide_password(account: &str, password: &str) -> Result<(), String> {
    call("provide_password", PasswordArguments { account, password }).await
}

#[derive(Serialize)]
struct FlagArguments<'a> {
    ids: &'a [i64],
    flag: &'a str,
    set: bool,
}

/// Sets (`set`) or clears a flag such as `\\Seen` on the messages; returns the action.
pub(crate) async fn set_flags(ids: &[i64], flag: &str, set: bool) -> Result<i64, String> {
    call("set_flags", FlagArguments { ids, flag, set }).await
}

#[derive(Serialize)]
struct MoveArguments<'a> {
    ids: &'a [i64],
    mailbox: i64,
}

/// Moves messages to another mailbox (by its id) of their account as one action.
pub(crate) async fn move_messages(ids: &[i64], mailbox: i64) -> Result<i64, String> {
    call("move_messages", MoveArguments { ids, mailbox }).await
}

#[derive(Serialize)]
struct MessagesArgument<'a> {
    ids: &'a [i64],
}

/// Moves messages to Trash, or deletes those in there for good, as one action.
pub(crate) async fn delete_messages(ids: &[i64]) -> Result<i64, String> {
    call("delete_messages", MessagesArgument { ids }).await
}

/// What deleting the messages would do: (deleted for good, of those beyond undo).
pub(crate) async fn delete_plan(ids: &[i64]) -> Result<(usize, usize), String> {
    call("delete_plan", MessagesArgument { ids }).await
}

/// Moves messages to the Archive mailbox of their account as one action.
pub(crate) async fn archive_messages(ids: &[i64]) -> Result<i64, String> {
    call("archive_messages", MessagesArgument { ids }).await
}

/// Moves messages to the Junk mailbox of their account as one action.
pub(crate) async fn junk_messages(ids: &[i64]) -> Result<i64, String> {
    call("junk_messages", MessagesArgument { ids }).await
}

#[derive(Serialize)]
struct ActionArgument {
    action: i64,
}

/// Takes back a move, delete, archive or junk action while the undo window holds it.
pub(crate) async fn undo_action(action: i64) -> Result<(), String> {
    call("undo_action", ActionArgument { action }).await
}

/// Takes sent mail back while the undo window holds it, as what the compose window opens.
pub(crate) async fn undo_send(action: i64) -> Result<hermod_protocol::ComposeOpen, String> {
    call("undo_send", ActionArgument { action }).await
}

/// How long changes and sent mail can be undone, in seconds.
pub(crate) async fn undo_seconds() -> Result<u64, String> {
    call("undo_seconds", ()).await
}

#[derive(Serialize)]
struct MailboxArgument {
    mailbox: i64,
}

/// Every message id of a mailbox, newest first.
pub(crate) async fn list_message_ids(mailbox: i64) -> Result<Vec<i64>, String> {
    call("list_message_ids", MailboxArgument { mailbox }).await
}

/// Changes and outgoing mail waiting for the server, by account.
pub(crate) async fn pending_changes() -> Result<std::collections::BTreeMap<String, usize>, String> {
    call("pending_changes", ()).await
}

#[derive(Serialize)]
struct ReplyArguments {
    id: i64,
    kind: ReplyKind,
}

pub(crate) async fn reply_draft(id: i64, kind: ReplyKind) -> Result<ComposeDraft, String> {
    call("reply_draft", ReplyArguments { id, kind }).await
}

#[derive(Serialize)]
struct SendArguments<'a> {
    draft: &'a ComposeDraft,
}

/// Queues the message; it goes out when the account is online, after the undo window.
/// Returns the action for [`undo_send`].
pub(crate) async fn send_message(draft: &ComposeDraft) -> Result<i64, String> {
    call("send_message", SendArguments { draft }).await
}

/// Outgoing mail the SMTP server refused, of every account.
pub(crate) async fn failed_mail() -> Result<Vec<FailedMail>, String> {
    call("failed_mail", ()).await
}

#[derive(Serialize)]
struct FailedMailArgument {
    id: i64,
}

/// Queues refused mail for sending again.
pub(crate) async fn retry_failed_mail(id: i64) -> Result<(), String> {
    call("retry_failed_mail", FailedMailArgument { id }).await
}

/// Drops refused mail for good.
pub(crate) async fn discard_failed_mail(id: i64) -> Result<(), String> {
    call("discard_failed_mail", FailedMailArgument { id }).await
}

/// The compose window's fields of refused mail, to edit it.
pub(crate) async fn failed_mail_draft(id: i64) -> Result<ComposeDraft, String> {
    call("failed_mail_draft", FailedMailArgument { id }).await
}

#[derive(Serialize)]
struct UrlArgument<'a> {
    url: &'a str,
}

/// Asks the user (natively) whether to open the web link; true if opened.
pub(crate) async fn open_url(url: &str) -> Result<bool, String> {
    call("open_url", UrlArgument { url }).await
}

/// The view to open first in demo mode (`HERMOD_DEMO_VIEW`); None in the real app.
pub(crate) async fn demo_view() -> Result<Option<String>, String> {
    call("demo_view", ()).await
}

#[derive(Serialize)]
struct SenderCryptoArguments<'a> {
    account: &'a str,
    scheme: ProtectionScheme,
}

/// The account's own key (`OpenPGP`) or certificate (S/MIME) and its signing and encryption
/// defaults.
pub(crate) async fn sender_crypto(
    account: &str,
    scheme: ProtectionScheme,
) -> Result<SenderCrypto, String> {
    call("sender_crypto", SenderCryptoArguments { account, scheme }).await
}

#[derive(Serialize)]
struct RecipientKeysArguments<'a> {
    account: &'a str,
    scheme: ProtectionScheme,
    addresses: &'a [String],
}

/// The encryption key or certificate in `scheme` of every recipient in the address lists
/// (To, Cc, Bcc as typed) of a message from `account`.
pub(crate) async fn recipient_keys(
    account: &str,
    scheme: ProtectionScheme,
    addresses: &[String],
) -> Result<Vec<RecipientKeyStatus>, String> {
    call(
        "recipient_keys",
        RecipientKeysArguments {
            account,
            scheme,
            addresses,
        },
    )
    .await
}

/// What Autocrypt suggests for a message from `account` to the address lists.
pub(crate) async fn autocrypt_advice(
    account: &str,
    addresses: &[String],
) -> Result<AutocryptAdvice, String> {
    call(
        "autocrypt_advice",
        SchemeChoiceArguments { account, addresses },
    )
    .await
}

#[derive(Serialize)]
struct SchemeChoiceArguments<'a> {
    account: &'a str,
    addresses: &'a [String],
}

/// Whether the recipients decide between `OpenPGP` and S/MIME, or the user must.
pub(crate) async fn scheme_choice(
    account: &str,
    addresses: &[String],
) -> Result<SchemeChoice, String> {
    call(
        "scheme_choice",
        SchemeChoiceArguments { account, addresses },
    )
    .await
}

#[derive(Serialize)]
struct RecipientKeyArguments<'a> {
    address: &'a str,
    fingerprint: &'a str,
}

#[derive(Serialize)]
struct PinArguments<'a> {
    scheme: ProtectionScheme,
    address: &'a str,
    fingerprint: &'a str,
}

/// Uses this key or certificate for the address from now on.
pub(crate) async fn pin_recipient_key(
    scheme: ProtectionScheme,
    address: &str,
    fingerprint: &str,
) -> Result<(), String> {
    call(
        "pin_recipient_key",
        PinArguments {
            scheme,
            address,
            fingerprint,
        },
    )
    .await
}

#[derive(Serialize)]
struct AddressArgument<'a> {
    address: &'a str,
}

/// Looks up keys for the address on the network (nothing is imported).
pub(crate) async fn locate_recipient_key(address: &str) -> Result<Vec<FoundKey>, String> {
    call("locate_recipient_key", AddressArgument { address }).await
}

/// Imports a key the lookup found and uses it for the address.
pub(crate) async fn import_recipient_key(address: &str, fingerprint: &str) -> Result<(), String> {
    call(
        "import_recipient_key",
        RecipientKeyArguments {
            address,
            fingerprint,
        },
    )
    .await
}

pub(crate) async fn list_calendars() -> Result<Vec<CalendarSummary>, String> {
    call("list_calendars", ()).await
}

#[derive(Serialize)]
struct AgendaArguments {
    query: AgendaQuery,
}

/// The event occurrences in the query's range, by start.
pub(crate) async fn agenda(query: AgendaQuery) -> Result<Vec<AgendaItem>, String> {
    call("agenda", AgendaArguments { query }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InvitationArguments {
    id: i64,
    utc_offset: i32,
}

/// The invitation, cancellation or reply in the message, if any.
pub(crate) async fn get_invitation(id: i64, utc_offset: i32) -> Result<Option<Invitation>, String> {
    call("get_invitation", InvitationArguments { id, utc_offset }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RespondArguments {
    id: i64,
    response: InvitationResponse,
    calendar: Option<i64>,
    allow_unverified: bool,
}

/// `allow_unverified`: the user deliberately acts on a message Hermod can't verify
/// ([`Invitation::unverified`](hermod_protocol::Invitation::unverified)).
pub(crate) async fn respond_to_invitation(
    id: i64,
    response: InvitationResponse,
    calendar: Option<i64>,
    allow_unverified: bool,
) -> Result<(), String> {
    let arguments = RespondArguments {
        id,
        response,
        calendar,
        allow_unverified,
    };
    call("respond_to_invitation", arguments).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CancellationArguments {
    id: i64,
    action: CancelAction,
    allow_unverified: bool,
}

pub(crate) async fn apply_cancellation(
    id: i64,
    action: CancelAction,
    allow_unverified: bool,
) -> Result<(), String> {
    let arguments = CancellationArguments {
        id,
        action,
        allow_unverified,
    };
    call("apply_cancellation", arguments).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApplyReplyArguments {
    id: i64,
    allow_unverified: bool,
}

pub(crate) async fn apply_reply(id: i64, allow_unverified: bool) -> Result<(), String> {
    call(
        "apply_reply",
        ApplyReplyArguments {
            id,
            allow_unverified,
        },
    )
    .await
}

/// What an IMAP account downloads (an error for a POP3 account).
pub(crate) async fn download_options(account: &str) -> Result<DownloadOptions, String> {
    call("download_options", AccountArgument { account }).await
}

#[derive(Serialize)]
struct DownloadOptionsArgument<'a> {
    options: &'a DownloadOptions,
}

/// Saves what an IMAP account downloads; the options as saved.
pub(crate) async fn set_download_options(
    options: &DownloadOptions,
) -> Result<DownloadOptions, String> {
    call("set_download_options", DownloadOptionsArgument { options }).await
}

/// Syncs a folder the download options leave out, once.
pub(crate) async fn sync_folder(mailbox: i64) -> Result<(), String> {
    call("sync_folder", MailboxArgument { mailbox }).await
}

/// What each account's mail takes on disk.
pub(crate) async fn storage_usage() -> Result<Vec<AccountStorage>, String> {
    call("storage_usage", ()).await
}

#[derive(Serialize)]
struct FreeSpaceArgument<'a> {
    request: &'a FreeSpaceRequest,
}

/// What Free space would drop, without dropping anything.
pub(crate) async fn free_space_preview(request: &FreeSpaceRequest) -> Result<FreeSpace, String> {
    call("free_space_preview", FreeSpaceArgument { request }).await
}

/// Drops the bodies of old or large mail the server keeps.
pub(crate) async fn free_space(request: &FreeSpaceRequest) -> Result<FreeSpace, String> {
    call("free_space", FreeSpaceArgument { request }).await
}

#[derive(Serialize)]
struct ServerSearchArgument<'a> {
    request: &'a ServerSearchRequest,
}

/// Searches the IMAP servers; the stored messages they found.
pub(crate) async fn search_on_server(
    request: &ServerSearchRequest,
) -> Result<ServerSearchResult, String> {
    call("search_on_server", ServerSearchArgument { request }).await
}
