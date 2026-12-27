//! Typed wrappers of the backend commands.

use crate::tauri::call;
use hermod_protocol::{
    AccountStorage, AccountSummary, AddedAccount, AddedDavAccount, AgendaItem, AgendaQuery,
    AppInfo, AutocryptAdvice, CalendarSummary, CancelAction, ComposeDraft, ComposeOpen,
    ConnectionState, DatabaseCompaction, DisplayMessage, DownloadOptions, FailedMail, FoundKey,
    FreeSpace, FreeSpaceRequest, Invitation, InvitationResponse, LoginFailure, MailboxSummary,
    MessageAuthentication, MessageFilter, MessageSort, MessageSummary, NewAccount, NewDavAccount,
    ProtectionScheme, RecipientKeyStatus, RecipientSuggestion, ReplyKind, SchemeChoice, SearchPage,
    SearchRequest, SenderCrypto, ServerSearchRequest, ServerSearchResult,
};
use std::collections::BTreeMap;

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

crate::tauri::commands! {
    /// Prints the main window (its print view, laid out by [`crate::printing`]).
    pub(crate) fn print_message() -> ();

    pub(crate) fn list_accounts() -> Vec<AccountSummary>;

    /// Tries the logins of an account that is not added yet, saving nothing; what failed.
    pub(crate) fn check_account_login(account: &NewAccount) -> Option<LoginFailure>;

    pub(crate) fn add_account(account: &NewAccount) -> AddedAccount;

    pub(crate) fn add_dav_account(account: &NewDavAccount) -> AddedDavAccount;

    /// Contacts, then addresses from stored mail, for what was typed into an address field.
    pub(crate) fn suggest_recipients(query: &str) -> Vec<RecipientSuggestion>;

    pub(crate) fn list_mailboxes(account: &str) -> Vec<MailboxSummary>;

    /// Creates a folder; its id.
    pub(crate) fn create_mailbox(account: &str, parent: Option<i64>, name: &str) -> i64;

    /// Renames a folder and puts it into `parent` (None: at the top).
    pub(crate) fn rename_mailbox(mailbox: i64, parent: Option<i64>, name: &str) -> ();

    /// Marks every message of a folder read; returns how many were unread.
    pub(crate) fn mark_mailbox_read(mailbox: i64) -> usize;

    /// Deletes a folder, its messages going to Trash first.
    pub(crate) fn delete_mailbox(mailbox: i64) -> ();

    /// A page of a mailbox (by its id), newest first.
    pub(crate) fn list_messages(mailbox: i64, offset: usize, limit: usize) -> Vec<MessageSummary>;

    /// A keyset page of the search; `request.after` continues after an earlier page.
    pub(crate) fn search(request: &SearchRequest) -> SearchPage;

    pub(crate) fn get_message(id: i64) -> DisplayMessage;

    /// Checks the sending domain of a message (DKIM, DMARC) with DNS; takes up to a few seconds.
    pub(crate) fn check_message_authentication(id: i64) -> MessageAuthentication;

    /// The message decrypted on request; gpg may ask for the passphrase.
    pub(crate) fn decrypt_message(id: i64) -> DisplayMessage;

    pub(crate) fn sync_now() -> ();

    pub(crate) fn password_requests() -> Vec<String>;

    /// The accounts' connection states the engine reported before this window listened.
    pub(crate) fn connection_states() -> BTreeMap<String, ConnectionState>;

    pub(crate) fn provide_password(account: &str, password: &str) -> Option<String>;

    /// Sets (`set`) or clears a flag such as `\\Seen` on the messages; returns the action.
    pub(crate) fn set_flags(ids: &[i64], flag: &str, set: bool) -> i64;

    /// Moves messages to another mailbox (by its id) of their account as one action.
    pub(crate) fn move_messages(ids: &[i64], mailbox: i64) -> i64;

    /// Moves messages to Trash, or deletes those in there for good, as one action.
    pub(crate) fn delete_messages(ids: &[i64]) -> i64;

    /// What deleting the messages would do: (deleted for good, of those beyond undo).
    pub(crate) fn delete_plan(ids: &[i64]) -> (usize, usize);

    /// Moves messages to the Archive mailbox of their account as one action.
    pub(crate) fn archive_messages(ids: &[i64]) -> i64;

    /// Moves messages to the Junk mailbox of their account as one action.
    pub(crate) fn junk_messages(ids: &[i64]) -> i64;

    /// Takes back a move, delete, archive or junk action while the undo window holds it.
    pub(crate) fn undo_action(action: i64) -> ();

    /// Takes sent mail back while the undo window holds it, as what the compose window opens.
    pub(crate) fn undo_send(action: i64) -> ComposeOpen;

    /// How long changes and sent mail can be undone, in seconds.
    pub(crate) fn undo_seconds() -> u64;

    /// The message ids of a mailbox in `sort` order: those that pass `filter`, and those of
    /// `keep` listed there whatever the filter.
    pub(crate) fn list_message_ids(
        mailbox: i64,
        sort: MessageSort,
        filter: MessageFilter,
        keep: &[i64],
    ) -> Vec<i64>;

    /// The message ids of All unread in `sort` order: the unread mail that passes `filter`, and
    /// those of `keep` though they are read by now (those of `selected` whatever its marks).
    pub(crate) fn list_all_unread(
        sort: MessageSort,
        filter: MessageFilter,
        keep: &[i64],
        selected: &[i64],
    ) -> Vec<i64>;

    /// The rows of a list page by their message ids, in no particular order (those gone are
    /// left out).
    pub(crate) fn list_message_summaries(ids: &[i64]) -> Vec<MessageSummary>;

    /// Changes and outgoing mail waiting for the server, by account.
    pub(crate) fn pending_changes() -> BTreeMap<String, usize>;

    pub(crate) fn reply_draft(id: i64, kind: ReplyKind) -> ComposeDraft;

    /// Queues the message; it goes out when the account is online, after the undo window.
    /// Returns the action for [`undo_send`].
    pub(crate) fn send_message(draft: &ComposeDraft) -> i64;

    /// Outgoing mail the SMTP server refused, of every account.
    pub(crate) fn failed_mail() -> Vec<FailedMail>;

    /// Queues refused mail for sending again.
    pub(crate) fn retry_failed_mail(id: i64) -> ();

    /// Drops refused mail for good.
    pub(crate) fn discard_failed_mail(id: i64) -> ();

    /// The compose window's fields of refused mail, to edit it.
    pub(crate) fn failed_mail_draft(id: i64) -> ComposeDraft;

    /// Asks the user (natively) whether to open the web link; true if opened.
    pub(crate) fn open_url(url: &str) -> bool;

    /// The view to open first in demo mode (`HERMOD_DEMO_VIEW`); None in the real app.
    pub(crate) fn demo_view() -> Option<String>;

    /// The account's own key (`OpenPGP`) or certificate (S/MIME) and its signing and encryption
    /// defaults.
    pub(crate) fn sender_crypto(account: &str, scheme: ProtectionScheme) -> SenderCrypto;

    /// The encryption key or certificate in `scheme` of every recipient in the address lists
    /// (To, Cc, Bcc as typed) of a message from `account`.
    pub(crate) fn recipient_keys(
        account: &str,
        scheme: ProtectionScheme,
        addresses: &[String],
    ) -> Vec<RecipientKeyStatus>;

    /// What Autocrypt suggests for a message from `account` to the address lists.
    pub(crate) fn autocrypt_advice(account: &str, addresses: &[String]) -> AutocryptAdvice;

    /// Whether the recipients decide between `OpenPGP` and S/MIME, or the user must.
    pub(crate) fn scheme_choice(account: &str, addresses: &[String]) -> SchemeChoice;

    /// Uses this key or certificate for the address from now on.
    pub(crate) fn pin_recipient_key(
        scheme: ProtectionScheme,
        address: &str,
        fingerprint: &str,
    ) -> ();

    /// Looks up keys for the address on the network (nothing is imported).
    pub(crate) fn locate_recipient_key(address: &str) -> Vec<FoundKey>;

    /// Imports a key the lookup found and uses it for the address.
    pub(crate) fn import_recipient_key(address: &str, fingerprint: &str) -> ();

    pub(crate) fn list_calendars() -> Vec<CalendarSummary>;

    /// The event occurrences in the query's range, by start.
    pub(crate) fn agenda(query: AgendaQuery) -> Vec<AgendaItem>;

    /// The invitation, cancellation or reply in the message, if any.
    pub(crate) fn get_invitation(id: i64, utc_offset: i32) -> Option<Invitation>;

    /// `allow_unverified`: the user deliberately acts on a message Hermod can't verify
    /// ([`Invitation::unverified`](hermod_protocol::Invitation::unverified)).
    pub(crate) fn respond_to_invitation(
        id: i64,
        response: InvitationResponse,
        calendar: Option<i64>,
        allow_unverified: bool,
    ) -> ();

    pub(crate) fn apply_cancellation(id: i64, action: CancelAction, allow_unverified: bool) -> ();

    pub(crate) fn apply_reply(id: i64, allow_unverified: bool) -> ();

    /// What an IMAP account downloads (an error for a POP3 account).
    pub(crate) fn download_options(account: &str) -> DownloadOptions;

    /// Saves what an IMAP account downloads; the options as saved.
    pub(crate) fn set_download_options(options: &DownloadOptions) -> DownloadOptions;

    /// Syncs a folder the download options leave out, once.
    pub(crate) fn sync_folder(mailbox: i64) -> ();

    /// What each account's mail takes on disk.
    pub(crate) fn storage_usage() -> Vec<AccountStorage>;

    /// What Free space would drop, without dropping anything.
    pub(crate) fn free_space_preview(request: &FreeSpaceRequest) -> FreeSpace;

    /// Drops the bodies of old or large mail the server keeps.
    pub(crate) fn free_space(request: &FreeSpaceRequest) -> FreeSpace;

    /// What the database files take on disk, in bytes.
    pub(crate) fn database_size() -> u64;

    /// Shrinks the database; its size before and after.
    pub(crate) fn compact_database() -> DatabaseCompaction;

    /// Searches the IMAP servers; the stored messages they found.
    pub(crate) fn search_on_server(request: &ServerSearchRequest) -> ServerSearchResult;
}
