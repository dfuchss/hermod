//! UI state shared by the components (as a Leptos context) and how backend data flows into it.

use crate::all_unread::{self, AllUnread};
use crate::api;
use crate::errors::{self, ErrorKind};
use crate::restore::Restore;
use crate::selection::Selection;
use crate::status::{self, SyncStatus};
use crate::toasts::{NewToast, ToastAction, ToastStack};
use hermod_protocol::{
    AccountSummary, AddressBookSummary, CalendarSummary, ComposeDraft, ComposeRequest,
    ConnectionState, ContactCard, DiscoveryProgress, EngineEvent, FailedMail, MailboxSummary,
    MessageFilter, MessageSummary, SearchScope, SearchSort, SyncCounts,
};
use leptos::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

/// Whether this page is the main window, not a compose or message window.
fn in_main_window() -> bool {
    !crate::message_window::is_message_window() && !crate::compose::is_compose_window()
}

/// What the message list shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ListSource {
    Mailbox(OpenMailbox),
    /// The unread mail of several accounts; the number is bumped to load it again.
    AllUnread(u32),
    Search(SearchSpec),
}

/// A search as the list runs it: the query, where and in which order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchSpec {
    pub query: String,
    pub scope: SearchScope,
    pub sort: SearchSort,
    /// Asks the IMAP servers (for mail stored by its header only) instead of the local index.
    pub server: bool,
}

/// Where the user wants to search, relative to the open mailbox.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ScopeChoice {
    /// The open mailbox.
    Folder,
    /// The open mailbox's account.
    Account,
    #[default]
    Everywhere,
}

/// The search options the user picked (kept while the app runs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SearchOptions {
    pub scope: ScopeChoice,
    pub sort: SearchSort,
    /// Search on the servers; for one query only (a new one searches locally again).
    pub server: bool,
}

/// The mailbox shown in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenMailbox {
    /// The stored mailbox, to address it.
    pub id: i64,
    pub account: String,
    /// Server name, to recognize the mailbox in sync events.
    pub name: String,
    pub message_count: u64,
    /// Bumped when a sync changed the mailbox, so the list loads again.
    pub revision: u32,
}

impl OpenMailbox {
    pub(crate) fn of(mailbox: &MailboxSummary) -> Self {
        Self {
            id: mailbox.id,
            account: mailbox.account.clone(),
            name: mailbox.name.clone(),
            message_count: mailbox.message_count,
            revision: 0,
        }
    }

    pub(crate) fn is(&self, account: &str, name: &str) -> bool {
        self.account == account && self.name == name
    }

    /// This mailbox among the `mailboxes` of its account: a rename here changes its name but
    /// not its id; listed anew, it has another id under its name.
    pub(crate) fn find_in<'a>(
        &self,
        mailboxes: &'a [MailboxSummary],
    ) -> Option<&'a MailboxSummary> {
        mailboxes
            .iter()
            .find(|mailbox| mailbox.id == self.id)
            .or_else(|| mailboxes.iter().find(|mailbox| mailbox.name == self.name))
    }
}

/// Whether the INBOX of `account`, just synced for the first time, opens instead of `open`:
/// at start the first account's (in the sidebar's `order`) INBOX is shown, whichever
/// account finishes its first sync first. So it replaces only the INBOX of an account further
/// down, never a mailbox the user opened elsewhere.
fn takes_over_at_start(order: &[String], open: &OpenMailbox, account: &str) -> bool {
    let position = |id: &str| order.iter().position(|known| known == id);
    open.name == "INBOX"
        && open.account != account
        && matches!(
            (position(account), position(&open.account)),
            (Some(new), Some(shown)) if new < shown
        )
}

/// The list shows search hits while a query is set, else the open mailbox. Without an open
/// mailbox, a search looks everywhere.
pub(crate) fn list_source(
    mailbox: Option<OpenMailbox>,
    query: &str,
    options: SearchOptions,
) -> Option<ListSource> {
    let query = query.trim();
    if query.is_empty() {
        return mailbox.map(ListSource::Mailbox);
    }
    let scope = match (options.scope, mailbox) {
        (ScopeChoice::Folder, Some(open)) => SearchScope::Mailbox(open.id),
        (ScopeChoice::Account, Some(open)) => SearchScope::Account(open.account),
        _ => SearchScope::Everywhere,
    };
    Some(ListSource::Search(SearchSpec {
        query: query.to_owned(),
        scope,
        sort: options.sort,
        server: options.server,
    }))
}

/// How a notice looks: failures, confirmations and hints differ in colour and icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    Error,
    Success,
    Info,
}

/// How an account's connection is, as its last `ConnectionChanged` said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Connection {
    pub state: ConnectionState,
    /// When an offline connection is tried again.
    pub retry_seconds: Option<u64>,
}

/// The list's messages: their ids in order and the summaries loaded so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ListData {
    pub order: Vec<i64>,
    pub rows: HashMap<i64, MessageSummary>,
    /// Bumped to load the list again (a search does not follow the mailboxes' revisions).
    pub revision: u32,
}

/// The dialogs of triage; one at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dialog {
    /// Asks before deleting these messages for good, beyond undo.
    ConfirmDelete(Vec<i64>, crate::triage::DeleteOutcome),
    Move(crate::triage::MoveRequest),
    /// Every keyboard shortcut.
    Shortcuts,
}

/// What the backend reports beyond mail: connections, waiting changes, the undo window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Backend {
    /// The connection of each account, by id.
    pub connections: BTreeMap<String, Connection>,
    /// Changes and outgoing mail waiting for the server, by account (only those with any).
    pub pending: BTreeMap<String, usize>,
    /// How long changes and sent mail can be undone.
    pub undo_window: Duration,
}

/// The signals of triage and the sync status, and whether the user picked a mailbox.
#[derive(Clone, Copy)]
struct TriageState {
    /// Set once the user opened a mailbox: from then on no INBOX takes over at start.
    mailbox_chosen: RwSignal<bool>,
    selection: RwSignal<Selection>,
    list: RwSignal<ListData>,
    /// Which messages a mailbox's list shows: its marks (unread, flagged, with attachments
    /// only) kept from folder to folder, the quick filter's text until another folder opens;
    /// not saved.
    list_filter: RwSignal<MessageFilter>,
    all_unread: AllUnread,
    restore: Restore,
    dialog: RwSignal<Option<Dialog>>,
    toasts: RwSignal<ToastStack>,
    backend: RwSignal<Backend>,
    sync: RwSignal<SyncStatus>,
    /// The latest of the search reloads a sync asked for ([`Ui::refresh_search_soon`]).
    search_refresh: StoredValue<u32>,
}

impl Ui {
    /// The selected messages of the list.
    pub(crate) fn selection(self) -> RwSignal<Selection> {
        self.triage.get_value().selection
    }

    /// The messages of the list.
    pub(crate) fn list(self) -> RwSignal<ListData> {
        self.triage.get_value().list
    }

    /// Which messages a mailbox's list shows.
    pub(crate) fn list_filter(self) -> RwSignal<MessageFilter> {
        self.triage.get_value().list_filter
    }

    /// The view All unread.
    pub(crate) fn all_unread(self) -> AllUnread {
        self.triage.get_value().all_unread
    }

    /// What of the last time's view has yet to come back.
    pub(crate) fn restore(self) -> Restore {
        self.triage.get_value().restore
    }

    /// The triage dialog that is open.
    pub(crate) fn dialog(self) -> RwSignal<Option<Dialog>> {
        self.triage.get_value().dialog
    }

    /// Failures, confirmations and hints in the corner of the window.
    pub(crate) fn toasts(self) -> RwSignal<ToastStack> {
        self.triage.get_value().toasts
    }

    /// Connections, pending changes and the undo window.
    pub(crate) fn backend(self) -> RwSignal<Backend> {
        self.triage.get_value().backend
    }

    /// What the accounts' sync is doing, for the status line.
    pub(crate) fn sync(self) -> RwSignal<SyncStatus> {
        self.triage.get_value().sync
    }

    /// Closes the open dialog if `is_it` says it is the one asking.
    pub(crate) fn close_dialog(self, is_it: impl Fn(&Dialog) -> bool) {
        if self
            .dialog()
            .with_untracked(|dialog| dialog.as_ref().is_some_and(&is_it))
        {
            self.dialog().set(None);
        }
    }
}

/// The signals of password prompts and the add-account dialog.
#[derive(Clone, Copy)]
struct AccountPrompts {
    password_requests: RwSignal<Vec<String>>,
    password_postponed: RwSignal<Vec<String>>,
    /// The DAV account and the address its discovery was redirected to, which the user is
    /// asked to confirm.
    redirect_request: RwSignal<Option<(String, String)>>,
    adding_account: RwSignal<bool>,
    /// The last step the backend's search for server settings started.
    discovery_progress: RwSignal<Option<DiscoveryProgress>>,
}

impl Ui {
    /// Accounts waiting for the user to type their password.
    pub(crate) fn password_requests(self) -> RwSignal<Vec<String>> {
        self.account_prompts.get_value().password_requests
    }

    /// The DAV account and redirect target the user is asked to confirm.
    pub(crate) fn redirect_request(self) -> RwSignal<Option<(String, String)>> {
        self.account_prompts.get_value().redirect_request
    }

    /// An open question about `account` is asked again about `to` if that is another address
    /// than the one it names (the dialog shows what the user would agree to).
    pub(crate) fn refresh_redirect_request(self, account: &str, to: &str) {
        self.redirect_request().update(|asked| {
            if let Some((waiting, target)) = asked
                && waiting == account
                && target != to
            {
                to.clone_into(target);
            }
        });
    }

    /// Asks whether DAV account `account` should use `target`, where its discovery leads.
    pub(crate) fn request_redirect(self, account: String, target: String) {
        self.redirect_request().set(Some((account, target)));
    }

    /// Accounts whose password request the user put off ("Later"); the sidebar offers to
    /// enter it.
    pub(crate) fn password_postponed(self) -> RwSignal<Vec<String>> {
        self.account_prompts.get_value().password_postponed
    }

    /// The add-account dialog is open.
    pub(crate) fn adding_account(self) -> RwSignal<bool> {
        self.account_prompts.get_value().adding_account
    }

    /// The last step of a search for server settings (the backend's `discovery` event).
    pub(crate) fn discovery_progress(self) -> RwSignal<Option<DiscoveryProgress>> {
        self.account_prompts.get_value().discovery_progress
    }
}

/// What the panes beside the sidebar show. One state for all four, so choosing one always
/// leaves the others: a folder, Calendar or Contacts close the settings, which apply at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screen {
    Mail,
    Calendar,
    Contacts,
    Settings,
}

/// The screen beside the sidebar and the signals of the agenda and the contacts view.
#[derive(Clone, Copy)]
struct Views {
    screen: RwSignal<Screen>,
    /// The last screen other than the settings, where closing the settings returns to.
    workspace: RwSignal<Screen>,
    calendars: RwSignal<Vec<CalendarSummary>>,
    calendar_revision: RwSignal<u32>,
    address_books: RwSignal<Vec<AddressBookSummary>>,
    contact_prefill: RwSignal<Option<ContactCard>>,
    contact_edit: RwSignal<Option<i64>>,
    dav_revision: RwSignal<u32>,
    dav_accounts_revision: RwSignal<u32>,
}

impl Ui {
    /// What the panes beside the sidebar show.
    pub(crate) fn screen(self) -> ReadSignal<Screen> {
        self.dav.get_value().screen.read_only()
    }

    /// The screen the settings return to; the one shown while they are closed.
    pub(crate) fn workspace(self) -> ReadSignal<Screen> {
        self.dav.get_value().workspace.read_only()
    }

    /// Shows `screen` beside the sidebar. The agenda and the contacts take the reader's
    /// place, so the open message closes.
    pub(crate) fn show(self, screen: Screen) {
        let views = self.dav.get_value();
        self.restore().screen_chosen(screen);
        if matches!(screen, Screen::Calendar | Screen::Contacts) {
            self.message.set(None);
        }
        if screen != Screen::Settings {
            views.workspace.set(screen);
        }
        if views.screen.get_untracked() != screen {
            views.screen.set(screen);
        }
    }

    /// Closes the settings: back to the mail, the agenda or the contacts, whichever was last.
    pub(crate) fn close_settings(self) {
        let views = self.dav.get_value();
        if views.screen.get_untracked() == Screen::Settings {
            views.screen.set(views.workspace.get_untracked());
        }
    }

    /// Opens the settings, or closes them when they are open (the footer's Settings button).
    pub(crate) fn toggle_settings(self) {
        if self.screen().get_untracked() == Screen::Settings {
            self.close_settings();
        } else {
            self.show(Screen::Settings);
        }
    }

    /// The synced calendars of the DAV accounts.
    pub(crate) fn calendars(self) -> RwSignal<Vec<CalendarSummary>> {
        self.dav.get_value().calendars
    }

    /// Bumped when a sync or an answer changed a calendar, so the agenda loads again.
    pub(crate) fn calendar_revision(self) -> RwSignal<u32> {
        self.dav.get_value().calendar_revision
    }

    /// The synced address books of the DAV accounts, then the Local one.
    pub(crate) fn address_books(self) -> RwSignal<Vec<AddressBookSummary>> {
        self.dav.get_value().address_books
    }

    /// A new contact to open in the editor (e.g. "Add to contacts…" on an address).
    pub(crate) fn contact_prefill(self) -> RwSignal<Option<ContactCard>> {
        self.dav.get_value().contact_prefill
    }

    /// A contact to open in the editor (e.g. "Edit contact" on an address).
    pub(crate) fn contact_edit(self) -> RwSignal<Option<i64>> {
        self.dav.get_value().contact_edit
    }

    /// Bumped when contacts or events changed (a sync, saved or refused changes), so the
    /// contacts view and the list of changes waiting for the user load again.
    pub(crate) fn dav_revision(self) -> RwSignal<u32> {
        self.dav.get_value().dav_revision
    }

    /// Bumped when a DAV account was added or its sync finished (which finds its address
    /// books and calendars anew), so the lists of the accounts and their collections in the
    /// settings load again.
    pub(crate) fn dav_accounts_revision(self) -> RwSignal<u32> {
        self.dav.get_value().dav_accounts_revision
    }

    /// A DAV account was added, or its address books and calendars may have changed.
    pub(crate) fn dav_accounts_changed(self) {
        self.dav_accounts_revision()
            .update(|revision| *revision = revision.wrapping_add(1));
    }
}

/// How long confirmations and hints stay.
const NOTICE_DURATION: Duration = Duration::from_secs(5);

/// How long syncs that changed mail pause before a search runs again.
const SEARCH_REFRESH_PAUSE: Duration = Duration::from_millis(750);

#[derive(Clone, Copy)]
pub(crate) struct Ui {
    pub accounts: RwSignal<Vec<AccountSummary>>,
    /// Whether the accounts were loaded once (before that, "no accounts" is not known yet).
    pub accounts_loaded: RwSignal<bool>,
    /// Mailboxes by account id.
    pub mailboxes: RwSignal<HashMap<String, Vec<MailboxSummary>>>,
    pub mailbox: RwSignal<Option<OpenMailbox>>,
    /// The search query of the list; empty shows the mailbox.
    pub query: RwSignal<String>,
    /// Why the query cannot run (too long, too many words), shown at the search box.
    pub search_error: RwSignal<Option<String>>,
    /// Where a search looks and how it sorts.
    pub search: RwSignal<SearchOptions>,
    /// The message open in the reader: the selected one while exactly one is selected.
    pub message: RwSignal<Option<i64>>,
    /// The list's selection, the toasts, the sync status and what triage needs (behind one
    /// handle, so `Ui` stays small to copy).
    triage: StoredValue<TriageState>,
    /// Password prompts and the add-account dialog (behind one handle, like `triage`).
    account_prompts: StoredValue<AccountPrompts>,
    /// A draft to open in a compose window of its own; the main window opens it and sets
    /// this back to None ([`crate::compose::ComposeOpener`]).
    pub compose: RwSignal<Option<ComposeDraft>>,
    /// Bumped when a draft was saved, sent or discarded, so the Drafts list loads again.
    pub drafts_revision: RwSignal<u32>,
    /// Outgoing mail the SMTP server refused, waiting for the user.
    pub failed_mail: RwSignal<Vec<FailedMail>>,
    /// The agenda, the contacts view and what they show (behind one handle).
    dav: StoredValue<Views>,
}

impl Ui {
    pub(crate) fn new() -> Self {
        Self {
            accounts: RwSignal::new(Vec::new()),
            accounts_loaded: RwSignal::new(false),
            mailboxes: RwSignal::new(HashMap::new()),
            mailbox: RwSignal::new(None),
            query: RwSignal::new(String::new()),
            search_error: RwSignal::new(None),
            search: RwSignal::new(SearchOptions::default()),
            message: RwSignal::new(None),
            triage: StoredValue::new(TriageState {
                mailbox_chosen: RwSignal::new(false),
                selection: RwSignal::new(Selection::default()),
                list: RwSignal::new(ListData::default()),
                list_filter: RwSignal::new(MessageFilter::default()),
                all_unread: AllUnread::new(),
                restore: Restore::new(),
                dialog: RwSignal::new(None),
                toasts: RwSignal::new(ToastStack::default()),
                backend: RwSignal::new(Backend::default()),
                sync: RwSignal::new(SyncStatus::new()),
                search_refresh: StoredValue::new(0),
            }),
            account_prompts: StoredValue::new(AccountPrompts {
                password_requests: RwSignal::new(Vec::new()),
                password_postponed: RwSignal::new(Vec::new()),
                redirect_request: RwSignal::new(None),
                adding_account: RwSignal::new(false),
                discovery_progress: RwSignal::new(None),
            }),
            compose: RwSignal::new(None),
            drafts_revision: RwSignal::new(0),
            failed_mail: RwSignal::new(Vec::new()),
            dav: StoredValue::new(Views {
                screen: RwSignal::new(Screen::Mail),
                workspace: RwSignal::new(Screen::Mail),
                calendars: RwSignal::new(Vec::new()),
                calendar_revision: RwSignal::new(0),
                address_books: RwSignal::new(Vec::new()),
                contact_prefill: RwSignal::new(None),
                contact_edit: RwSignal::new(None),
                dav_revision: RwSignal::new(0),
                dav_accounts_revision: RwSignal::new(0),
            }),
        }
    }

    pub(crate) fn notify(self, kind: NoticeKind, text: impl Into<String>) {
        self.toast(NewToast::new(kind, text));
    }

    /// Shows a toast; confirmations and hints fade out, errors stay until dismissed.
    pub(crate) fn toast(self, toast: NewToast) {
        self.toast_for(toast, NOTICE_DURATION);
    }

    /// Shows a toast that (unless it is an error) fades out after `duration`, e.g. an Undo
    /// toast after the undo window.
    pub(crate) fn toast_for(self, toast: NewToast, duration: Duration) {
        let lasts = toast.kind != NoticeKind::Error;
        let id = self.toasts().try_update(|stack| stack.push(toast));
        if let Some(id) = id.filter(|_| lasts) {
            set_timeout(
                move || {
                    self.toasts().update(|stack| stack.dismiss(id));
                },
                duration,
            );
        }
    }

    /// Shows an error in readable words; repeats of it merge.
    pub(crate) fn error(self, error: &str) {
        leptos::logging::warn!("{error}");
        let readable = errors::readable(error);
        let action = match readable.kind {
            // The other windows may not ask for a sync.
            ErrorKind::Offline if in_main_window() => Some(ToastAction::Reconnect),
            _ => None,
        };
        self.toast(NewToast {
            group: Some(readable.kind),
            action,
            ..NewToast::new(NoticeKind::Error, readable.text)
        });
    }

    pub(crate) fn report<T>(self, result: Result<T, String>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.error(&error);
                None
            }
        }
    }

    /// Loads how many changes and outgoing messages wait for the server.
    pub(crate) async fn load_pending(self) {
        if let Ok(pending) = api::pending_changes().await
            && self
                .backend()
                .with_untracked(|backend| backend.pending != pending)
        {
            self.backend().update(|backend| backend.pending = pending);
        }
    }

    /// Opens `mailbox` because the user picked it, in place of the agenda, the contacts or the
    /// settings; the first account's INBOX no longer takes over when it finishes its first
    /// sync ([`takes_over_at_start`]).
    pub(crate) fn choose_mailbox(self, mailbox: &MailboxSummary) {
        self.mailbox_chosen();
        self.show(Screen::Mail);
        self.open_mailbox(mailbox);
    }

    /// The user picked what the list shows: no INBOX takes over at start.
    pub(crate) fn mailbox_chosen(self) {
        self.triage.get_value().mailbox_chosen.set(true);
        self.restore().folder_chosen();
    }

    /// Whether `account`'s INBOX, just synced for the first time, replaces `open`
    /// ([`takes_over_at_start`]); never once the user picked a mailbox.
    fn inbox_takes_over(self, order: &[String], open: &OpenMailbox, account: &str) -> bool {
        !self.triage.get_value().mailbox_chosen.get_untracked()
            && !self.folder_restored()
            && takes_over_at_start(order, open, account)
    }

    /// Opens `mailbox` in the list; the screen stays (the INBOX that takes over at start leaves
    /// an open agenda or the settings alone). Another folder than the open one starts without
    /// the quick filter's text (the marks filtered by stay).
    pub(crate) fn open_mailbox(self, mailbox: &MailboxSummary) {
        let other = self
            .mailbox
            .with_untracked(|open| open.as_ref().map(|open| open.id) != Some(mailbox.id));
        self.reset_list(other);
        self.all_unread().leave();
        self.mailbox.set(Some(OpenMailbox::of(mailbox)));
    }

    /// Ends the search and the selection before a list opens; an `other` one than the open one
    /// starts without the quick filter's text.
    pub(crate) fn reset_list(self, other: bool) {
        self.query.set(String::new());
        self.message.set(None);
        self.selection().set(Selection::default());
        if other
            && self
                .list_filter()
                .with_untracked(|filter| !filter.text.is_empty())
        {
            self.list_filter().update(|filter| filter.text.clear());
        }
    }

    /// Opens the compose window with an empty draft from the account of the open folder (else
    /// the first account that can send).
    pub(crate) fn compose_new(self) {
        self.compose_prefilled(ComposeRequest::default());
    }

    /// Opens the compose window with the fields of `request` from the account of the open
    /// folder if it can send, else from the first account that can.
    fn compose_prefilled(self, request: ComposeRequest) {
        let open = self
            .mailbox
            .with_untracked(|mailbox| mailbox.as_ref().map(|mailbox| mailbox.account.clone()));
        let sending_account = self.accounts.with_untracked(|accounts| {
            let can_send = |id: &str| {
                accounts
                    .iter()
                    .any(|account| account.id == id && account.sender.is_some())
            };
            open.filter(|id| can_send(id)).or_else(|| {
                accounts
                    .iter()
                    .find(|account| account.sender.is_some())
                    .map(|account| account.id.clone())
            })
        });
        match sending_account {
            Some(account) => self.compose.set(Some(ComposeDraft {
                account,
                to: request.to,
                cc: request.cc,
                bcc: request.bcc,
                subject: request.subject,
                body_markdown: request.body,
                in_reply_to: request.in_reply_to,
                ..ComposeDraft::default()
            })),
            None => self.notify(
                NoticeKind::Info,
                "No account can send yet: add one with an email address and SMTP server.",
            ),
        }
    }

    /// A local change (flags, move, delete) was made: loads the account's mailboxes and the
    /// open list again.
    pub(crate) fn changed_locally(self, account: String) {
        if !self.query.with_untracked(|query| query.trim().is_empty()) {
            self.list().update(|list| list.revision += 1);
        }
        leptos::task::spawn_local(async move {
            self.load_mailboxes(&account, true).await;
            self.load_pending().await;
        });
    }

    /// Like [`Self::changed_locally`] when the changed messages may be in any account (a
    /// search).
    pub(crate) fn changed_anywhere(self) {
        let accounts: Vec<String> = self
            .accounts
            .with_untracked(|accounts| accounts.iter().map(|account| account.id.clone()).collect());
        self.list().update(|list| list.revision += 1);
        leptos::task::spawn_local(async move {
            for account in accounts {
                self.load_mailboxes(&account, true).await;
            }
            self.load_pending().await;
        });
    }

    pub(crate) fn request_password(self, account: String) {
        self.password_postponed()
            .update(|postponed| postponed.retain(|waiting| *waiting != account));
        self.password_requests().update(|requests| {
            if !requests.contains(&account) {
                requests.push(account);
            }
        });
    }

    /// Puts off the password request of `account`; [`Self::resume_password_requests`] asks
    /// again.
    pub(crate) fn postpone_password(self, account: &str) {
        self.password_requests()
            .update(|requests| requests.retain(|request| request != account));
        self.password_postponed().update(|postponed| {
            if !postponed.iter().any(|waiting| waiting == account) {
                postponed.push(account.to_owned());
            }
        });
    }

    /// Asks again for every password the user put off.
    pub(crate) fn resume_password_requests(self) {
        for account in self.password_postponed().get_untracked() {
            self.request_password(account);
        }
    }

    /// Loads the outgoing mail the SMTP server refused.
    pub(crate) async fn load_failed_mail(self) {
        if let Some(failed) = self.report(api::failed_mail().await) {
            self.failed_mail.set(failed);
        }
    }

    /// Loads the calendars and address books and makes the agenda and contacts load again.
    pub(crate) async fn load_calendars(self) {
        if let Some(calendars) = self.report(api::list_calendars().await) {
            self.calendars().set(calendars);
        }
        if let Some(accounts) = self.report(crate::dav_api::list_dav_accounts().await) {
            // The DAV accounts' address books, then Local (always there).
            let local = self.report(crate::dav_api::local_address_book().await);
            self.address_books().set(
                accounts
                    .into_iter()
                    .flat_map(|account| account.address_books)
                    .chain(local)
                    .collect(),
            );
        }
        self.calendar_revision().update(|revision| *revision += 1);
        self.dav_revision().update(|revision| *revision += 1);
    }

    /// Loads every account and its mailboxes.
    pub(crate) async fn load_accounts(self) {
        let Some(accounts) = self.report(api::list_accounts().await) else {
            return;
        };
        self.accounts.set(accounts.clone());
        self.accounts_loaded.set(true);
        self.restore_all_unread();
        self.load_failed_mail().await;
        self.load_calendars().await;
        self.restore_screen();
        for account in accounts {
            self.load_mailboxes(&account.id, false).await;
        }
        self.restore_settled();
        // An account may be gone, and its mail with it.
        self.all_unread().refresh();
    }

    /// Reloads what is visible after engine events were lost: accounts, failed mail, calendars
    /// and the mailboxes, and the open mailbox's message list. A running sync's status line is
    /// dropped, as its end may have been lost. [`Self::load_mailboxes`] checks the open mailbox
    /// after loading, so an account switch meanwhile is kept.
    pub(crate) async fn resync(self) {
        self.sync().update(status::forget_running);
        self.load_accounts().await;
        if let Some(open) = self.mailbox.get_untracked() {
            self.load_mailboxes(&open.account, true).await;
        }
    }

    /// Loads the mailboxes of an account; opens its INBOX if nothing is open yet. With
    /// `changed`, the open mailbox of this account is loaded again too. Before the account
    /// list is loaded (a sync event can come first), nothing opens and nothing is kept: the
    /// order that decides which INBOX wins is not known yet, and [`Self::load_accounts`] loads
    /// every account again in that order. An INBOX kept here would no longer count as new then,
    /// and leave the place to the next account's.
    pub(crate) async fn load_mailboxes(self, account: &str, changed: bool) {
        let Some(mailboxes) = self.report(api::list_mailboxes(account).await) else {
            return;
        };
        if self.accounts.with_untracked(Vec::is_empty) {
            return;
        }
        self.take_mailboxes(account, mailboxes, changed);
    }

    /// Shows the `mailboxes` of an account as [`Self::load_mailboxes`] loaded them.
    pub(crate) fn take_mailboxes(
        self,
        account: &str,
        mailboxes: Vec<MailboxSummary>,
        changed: bool,
    ) {
        let restored =
            self.accounts_loaded.get_untracked() && self.restore_folder(account, &mailboxes);
        let open = self.mailbox.get_untracked();
        let inbox = mailboxes.iter().find(|mailbox| mailbox.name == "INBOX");
        let had_inbox = self.mailboxes.with_untracked(|all| {
            all.get(account)
                .is_some_and(|known| known.iter().any(|mailbox| mailbox.name == "INBOX"))
        });
        let order: Vec<String> = self
            .accounts
            .with_untracked(|accounts| accounts.iter().map(|summary| summary.id.clone()).collect());
        let first_sync = inbox.is_some() && !had_inbox;
        let quiet =
            self.message.get_untracked().is_none() && self.query.with_untracked(String::is_empty);
        let opens = self.accounts_loaded.get_untracked()
            && !restored
            && !self.all_unread().is_open_untracked()
            && open.as_ref().map_or(inbox.is_some(), |open| {
                first_sync && quiet && self.inbox_takes_over(&order, open, account)
            });
        let unread_changed = self.mailboxes.with_untracked(|all| {
            let known = all.get(account).map_or(&[][..], Vec::as_slice);
            all_unread::members_changed(known, &mailboxes)
                || changed && mailboxes.iter().any(|mailbox| mailbox.in_all_unread)
        });
        match open {
            _ if opens => {
                if let Some(inbox) = inbox {
                    self.open_mailbox(inbox);
                }
            }
            Some(open) if open.account == account => {
                if let Some(current) = open.find_in(&mailboxes) {
                    let mut updated = OpenMailbox::of(current);
                    updated.revision = open.revision + u32::from(changed);
                    if updated != open {
                        self.mailbox.set(Some(updated));
                    }
                }
            }
            None | Some(_) => {}
        }
        self.mailboxes.update(|all| {
            all.insert(account.to_owned(), mailboxes);
        });
        if unread_changed {
            self.all_unread().refresh();
        }
    }

    /// An error the engine reported; repeats of it merge.
    fn failed(self, text: String) {
        self.toast(NewToast {
            group: Some(ErrorKind::Other),
            ..NewToast::new(NoticeKind::Error, text)
        });
    }

    /// Takes the connection states the engine had before this window listened to its events;
    /// a state an event reported meanwhile is newer and stays.
    pub(crate) fn known_connections(self, states: BTreeMap<String, ConnectionState>) {
        self.backend().update(|backend| {
            for (account, state) in states {
                backend.connections.entry(account).or_insert(Connection {
                    state,
                    retry_seconds: None,
                });
            }
        });
    }

    /// Keeps the account's connection state; a rejected password asks to enter it again.
    fn connection_changed(
        self,
        account: String,
        state: ConnectionState,
        retry_seconds: Option<u64>,
    ) {
        let before = self
            .backend()
            .with_untracked(|backend| backend.connections.get(&account).map(|known| known.state));
        if state == ConnectionState::AuthFailed && before != Some(state) {
            self.toast(NewToast {
                group: Some(ErrorKind::Password),
                ..NewToast::new(
                    NoticeKind::Error,
                    format!("The server of {account} refused the password."),
                )
                .with_action(ToastAction::EnterPassword(account.clone()))
            });
        }
        self.backend().update(|backend| {
            backend.connections.insert(
                account,
                Connection {
                    state,
                    retry_seconds,
                },
            );
        });
    }

    /// Shows a failure the engine reported; returns the account to reload, if any.
    fn engine_failure(self, event: EngineEvent) -> Option<(String, bool)> {
        match event {
            EngineEvent::OperationFailed { account, error } => {
                self.failed(format!(
                    "The server of {account} refused a change, so it was undone here: {}",
                    errors::readable(&error).text
                ));
                Some((account, true))
            }
            EngineEvent::DownloadFailed { account, error } => {
                self.failed(format!(
                    "A message of {account} could not be downloaded: {}",
                    errors::readable(&error).text
                ));
                None
            }
            EngineEvent::SendFailed { account, error } => {
                self.failed(format!(
                    "A message from {account} was not sent: {} It waits in the outbox.",
                    errors::readable(&error).text
                ));
                leptos::task::spawn_local(self.load_failed_mail());
                None
            }
            _ => None,
        }
    }

    /// Reloads the calendars and contacts after a DAV sync or replay changed them; a change
    /// the server did not take is reported.
    fn dav_event(self, event: EngineEvent) {
        let changed = match event {
            EngineEvent::CalendarSynced { counts, .. }
            | EngineEvent::ContactsSynced { counts, .. } => {
                counts.changed + counts.removed > 0 || counts.reset
            }
            EngineEvent::DavConflict { account, title } => {
                self.toast(crate::toasts::conflict_notice(&account, &title));
                true
            }
            EngineEvent::DavRedirected { account, from, to } => {
                self.toasts()
                    .update(|stack| stack.dismiss_redirect(&account));
                self.refresh_redirect_request(&account, &to);
                self.toast(crate::toasts::redirect_notice(&account, &from, &to));
                false
            }
            EngineEvent::DavSyncFinished { account } => {
                self.toasts()
                    .update(|stack| stack.dismiss_redirect(&account));
                // The sync found the account's address books and calendars anew.
                self.dav_accounts_changed();
                false
            }
            _ => true,
        };
        if changed {
            leptos::task::spawn_local(self.load_calendars());
        }
    }

    /// A sync changed `mailbox` (or not): the account to reload if it is the open one, or All
    /// unread is open and lists it; a search runs again soon, as hits may have come, gone or changed anywhere.
    fn mailbox_synced(
        self,
        account: String,
        mailbox: &str,
        counts: &SyncCounts,
    ) -> Option<(String, bool)> {
        let changed =
            counts.new_messages + counts.flag_changes + counts.removed > 0 || counts.reset;
        if changed && !self.query.with_untracked(|query| query.trim().is_empty()) {
            self.refresh_search_soon();
        }
        let open = self
            .mailbox
            .with_untracked(|open| open.as_ref().is_some_and(|open| open.is(&account, mailbox)))
            || self.all_unread().is_open_untracked()
                && self.mailboxes.with_untracked(|all| {
                    all.get(&account)
                        .into_iter()
                        .flatten()
                        .any(|known| known.name == mailbox && known.in_all_unread)
                });
        (changed && open).then_some((account, true))
    }

    /// Loads the search hits again once the syncs pause for [`SEARCH_REFRESH_PAUSE`]: a sync
    /// reports one mailbox after another, and the list should load once, not for each.
    fn refresh_search_soon(self) {
        let ticket = self.triage.get_value().search_refresh;
        let mine = ticket.get_value().wrapping_add(1);
        ticket.set_value(mine);
        set_timeout(
            move || {
                let searching = self
                    .query
                    .try_with_untracked(|query| !query.trim().is_empty())
                    .unwrap_or(false);
                if ticket.try_get_value() == Some(mine) && searching {
                    self.list().update(|list| list.revision += 1);
                }
            },
            SEARCH_REFRESH_PAUSE,
        );
    }

    /// Updates the status line and reloads what a sync changed.
    pub(crate) fn on_engine_event(self, event: EngineEvent) {
        self.sync().update(|sync| status::apply(sync, &event));
        if matches!(
            event,
            EngineEvent::SyncFinished { .. }
                | EngineEvent::MessageSent { .. }
                | EngineEvent::SendFailed { .. }
                | EngineEvent::OperationFailed { .. }
                | EngineEvent::ConnectionChanged { .. }
        ) {
            leptos::task::spawn_local(self.load_pending());
        }
        let ended = crate::restore::ended_sync(&event);
        let reload = match event {
            EngineEvent::MailboxSynced {
                account,
                mailbox,
                counts,
            } => self.mailbox_synced(account, &mailbox, &counts),
            EngineEvent::SyncFinished { account } => Some((account, false)),
            event @ (EngineEvent::CalendarSynced { .. }
            | EngineEvent::ContactsSynced { .. }
            | EngineEvent::DavChangesSaved { .. }
            | EngineEvent::DavRedirected { .. }
            | EngineEvent::DavSyncFinished { .. }
            | EngineEvent::DavConflict { .. }) => {
                self.dav_event(event);
                None
            }
            EngineEvent::ConnectionChanged {
                account,
                state,
                retry_seconds,
            } => {
                self.connection_changed(account, state, retry_seconds);
                None
            }
            event @ (EngineEvent::OperationFailed { .. }
            | EngineEvent::DownloadFailed { .. }
            | EngineEvent::SendFailed { .. }) => self.engine_failure(event),
            event @ (EngineEvent::RuleDisabled { .. } | EngineEvent::RulesFailed { .. }) => {
                crate::rules::engine_problem(self, &event);
                None
            }
            EngineEvent::MessageSent { account } => {
                self.notify(NoticeKind::Success, format!("Message sent from {account}"));
                // A reply or forward marked its original.
                Some((account, true))
            }
            _ => None,
        };
        leptos::task::spawn_local(async move {
            if let Some((account, changed)) = reload {
                self.load_mailboxes(&account, changed).await;
            }
            if let Some((account, finished)) = ended {
                self.restore_ends(&account, finished);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_first_accounts_inbox_wins_at_start() {
        let order = ["Work".to_owned(), "Personal".to_owned(), "Club".to_owned()];
        let open = |account: &str, name: &str| super::OpenMailbox {
            id: 1,
            account: account.to_owned(),
            name: name.to_owned(),
            message_count: 0,
            revision: 0,
        };
        let takes_over = super::takes_over_at_start;
        // Personal synced first and opened; Work's INBOX replaces it.
        assert!(takes_over(&order, &open("Personal", "INBOX"), "Work"));
        // Not the other way round, and never a mailbox other than INBOX.
        assert!(!takes_over(&order, &open("Work", "INBOX"), "Personal"));
        assert!(!takes_over(&order, &open("Personal", "Archive"), "Work"));
        assert!(!takes_over(&order, &open("Work", "INBOX"), "Work"));
        assert!(!takes_over(&order, &open("Personal", "INBOX"), "Unknown"));
    }

    use super::*;

    fn inbox() -> OpenMailbox {
        OpenMailbox {
            id: 1,
            account: "work".to_owned(),
            name: "INBOX".to_owned(),
            message_count: 3,
            revision: 0,
        }
    }

    #[test]
    fn a_query_replaces_the_mailbox() {
        let everywhere = SearchOptions::default();
        assert_eq!(list_source(None, "", everywhere), None);
        assert_eq!(
            list_source(Some(inbox()), "  ", everywhere),
            Some(ListSource::Mailbox(inbox()))
        );
        let search = |scope| SearchSpec {
            query: "invoice".to_owned(),
            scope,
            sort: SearchSort::Date,
            server: false,
        };
        assert_eq!(
            list_source(Some(inbox()), " invoice ", everywhere),
            Some(ListSource::Search(search(SearchScope::Everywhere)))
        );
        let in_folder = SearchOptions {
            scope: ScopeChoice::Folder,
            ..everywhere
        };
        assert_eq!(
            list_source(Some(inbox()), "invoice", in_folder),
            Some(ListSource::Search(search(SearchScope::Mailbox(1))))
        );
        let in_account = SearchOptions {
            scope: ScopeChoice::Account,
            ..everywhere
        };
        assert_eq!(
            list_source(Some(inbox()), "invoice", in_account),
            Some(ListSource::Search(search(SearchScope::Account(
                "work".to_owned()
            ))))
        );
        assert_eq!(
            list_source(None, "invoice", in_folder),
            Some(ListSource::Search(search(SearchScope::Everywhere)))
        );
    }

    /// Once the user opened a mailbox, the first account's INBOX no longer replaces it at start.
    #[test]
    fn a_chosen_mailbox_stays_open_at_start() {
        let owner = Owner::new();
        owner.set();
        let ui = Ui::new();
        let order = ["Work".to_owned(), "Personal".to_owned()];
        let personal = MailboxSummary {
            id: 2,
            account: "Personal".to_owned(),
            name: "INBOX".to_owned(),
            display_name: "Inbox".to_owned(),
            delimiter: None,
            special_use: None,
            message_count: 0,
            unread_count: 0,
            synced: true,
            in_all_unread: false,
        };
        let open = OpenMailbox::of(&personal);
        assert!(ui.inbox_takes_over(&order, &open, "Work"));
        ui.choose_mailbox(&personal);
        assert!(!ui.inbox_takes_over(&order, &open, "Work"));
    }

    /// The states read at start fill in what no event reported yet, and nothing more.
    #[test]
    fn connection_states_read_at_start_fill_in_the_unknown() {
        let owner = Owner::new();
        owner.set();
        let ui = Ui::new();
        ui.connection_changed("work".to_owned(), ConnectionState::Offline, Some(30));
        ui.known_connections(BTreeMap::from([
            ("work".to_owned(), ConnectionState::Online),
            ("home".to_owned(), ConnectionState::Online),
        ]));
        let state = |account: &str| {
            ui.backend()
                .with_untracked(|backend| backend.connections.get(account).map(|known| known.state))
        };
        assert_eq!(state("work"), Some(ConnectionState::Offline));
        assert_eq!(state("home"), Some(ConnectionState::Online));
    }

    #[test]
    fn an_open_redirect_question_follows_a_newer_address_of_its_account() {
        let owner = Owner::new();
        owner.set();
        let ui = Ui::new();
        ui.request_redirect("cloud".to_owned(), "https://a.example/".to_owned());
        ui.refresh_redirect_request("work", "https://b.example/");
        assert_eq!(
            ui.redirect_request().get_untracked(),
            Some(("cloud".to_owned(), "https://a.example/".to_owned()))
        );
        ui.refresh_redirect_request("cloud", "https://b.example/");
        assert_eq!(
            ui.redirect_request().get_untracked(),
            Some(("cloud".to_owned(), "https://b.example/".to_owned()))
        );
        // No question open: nothing opens by itself.
        ui.redirect_request().set(None);
        ui.refresh_redirect_request("cloud", "https://c.example/");
        assert_eq!(ui.redirect_request().get_untracked(), None);
    }

    #[test]
    fn postponed_password_requests_are_asked_again() {
        let owner = Owner::new();
        owner.set();
        let ui = Ui::new();
        ui.request_password("work".to_owned());
        ui.request_password("home".to_owned());

        ui.postpone_password("work");
        assert_eq!(ui.password_requests().get_untracked(), ["home"]);
        assert_eq!(ui.password_postponed().get_untracked(), ["work"]);

        ui.resume_password_requests();
        assert_eq!(ui.password_requests().get_untracked(), ["home", "work"]);
        assert_eq!(
            ui.password_postponed().get_untracked(),
            Vec::<String>::new()
        );
    }
}
