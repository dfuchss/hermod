//! UI state shared by the components (as a Leptos context) and how backend data flows into it.

use crate::api;
use crate::status::{self, SyncStatus};
use hermod_protocol::{
    AccountSummary, CalendarSummary, ComposeDraft, ComposeRequest, EngineEvent, FailedMail,
    MailboxSummary,
};
use leptos::prelude::*;
use std::collections::HashMap;

/// What the message list shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ListSource {
    Mailbox(OpenMailbox),
    Search(String),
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
}

/// The list shows search hits while a query is set, else the open mailbox.
pub(crate) fn list_source(mailbox: Option<OpenMailbox>, query: &str) -> Option<ListSource> {
    let query = query.trim();
    if query.is_empty() {
        mailbox.map(ListSource::Mailbox)
    } else {
        Some(ListSource::Search(query.to_owned()))
    }
}

/// How a notice looks: failures, confirmations and hints differ in colour and icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    Error,
    Success,
    Info,
}

/// A message for the user in the corner of the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Notice {
    pub kind: NoticeKind,
    pub text: String,
}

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
    pub message: RwSignal<Option<i64>>,
    pub sync: RwSignal<SyncStatus>,
    /// The last failure or confirmation, shown in the corner of the window.
    pub notice: RwSignal<Option<Notice>>,
    /// Accounts waiting for the user to type their password.
    pub password_requests: RwSignal<Vec<String>>,
    /// Accounts whose password request the user put off ("Later"); the sidebar offers to
    /// enter it.
    pub password_postponed: RwSignal<Vec<String>>,
    pub adding_account: RwSignal<bool>,
    /// The draft in the compose window; None while it is closed.
    pub compose: RwSignal<Option<ComposeDraft>>,
    /// Outgoing mail the SMTP server refused, waiting for the user.
    pub failed_mail: RwSignal<Vec<FailedMail>>,
    /// The agenda is shown instead of the message list and the reader.
    pub calendar_open: RwSignal<bool>,
    /// The synced calendars of the DAV accounts.
    pub calendars: RwSignal<Vec<CalendarSummary>>,
    /// Bumped when a sync or an answer changed a calendar, so the agenda loads again.
    pub calendar_revision: RwSignal<u32>,
}

impl Ui {
    pub(crate) fn new() -> Self {
        Self {
            accounts: RwSignal::new(Vec::new()),
            accounts_loaded: RwSignal::new(false),
            mailboxes: RwSignal::new(HashMap::new()),
            mailbox: RwSignal::new(None),
            query: RwSignal::new(String::new()),
            message: RwSignal::new(None),
            sync: RwSignal::new(SyncStatus::new()),
            notice: RwSignal::new(None),
            password_requests: RwSignal::new(Vec::new()),
            password_postponed: RwSignal::new(Vec::new()),
            adding_account: RwSignal::new(false),
            compose: RwSignal::new(None),
            failed_mail: RwSignal::new(Vec::new()),
            calendar_open: RwSignal::new(false),
            calendars: RwSignal::new(Vec::new()),
            calendar_revision: RwSignal::new(0),
        }
    }

    pub(crate) fn notify(self, kind: NoticeKind, text: impl Into<String>) {
        self.notice.set(Some(Notice {
            kind,
            text: text.into(),
        }));
    }

    pub(crate) fn report<T>(self, result: Result<T, String>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.notify(NoticeKind::Error, error);
                None
            }
        }
    }

    pub(crate) fn open_mailbox(self, mailbox: &MailboxSummary) {
        self.calendar_open.set(false);
        self.query.set(String::new());
        self.message.set(None);
        self.mailbox.set(Some(OpenMailbox::of(mailbox)));
    }

    /// Opens the compose window with an empty draft from the first account that can send.
    pub(crate) fn compose_new(self) {
        self.compose_prefilled(ComposeRequest::default());
    }

    /// Opens compose for the `mailto:` links opened since the last call; the last one wins the
    /// window, as there is one. A message being written is never replaced by a link.
    pub(crate) async fn open_compose_requests(self) {
        let Some(requests) = self.report(api::take_compose_requests().await) else {
            return;
        };
        let Some(request) = requests.into_iter().next_back() else {
            return;
        };
        if self.compose.with_untracked(Option::is_some) {
            self.notify(
                NoticeKind::Info,
                "A mailto: link was not opened: send or close the message you are writing first.",
            );
        } else {
            self.compose_prefilled(request);
        }
    }

    /// Opens the compose window with the fields of `request` from the first account that can send.
    fn compose_prefilled(self, request: ComposeRequest) {
        let sending_account = self.accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .find(|account| account.sender.is_some())
                .map(|account| account.id.clone())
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
        leptos::task::spawn_local(async move { self.load_mailboxes(&account, true).await });
    }

    pub(crate) fn request_password(self, account: String) {
        self.password_postponed
            .update(|postponed| postponed.retain(|waiting| *waiting != account));
        self.password_requests.update(|requests| {
            if !requests.contains(&account) {
                requests.push(account);
            }
        });
    }

    /// Puts off the password request of `account`; [`Self::resume_password_requests`] asks
    /// again.
    pub(crate) fn postpone_password(self, account: &str) {
        self.password_requests
            .update(|requests| requests.retain(|request| request != account));
        self.password_postponed.update(|postponed| {
            if !postponed.iter().any(|waiting| waiting == account) {
                postponed.push(account.to_owned());
            }
        });
    }

    /// Asks again for every password the user put off.
    pub(crate) fn resume_password_requests(self) {
        for account in self.password_postponed.get_untracked() {
            self.request_password(account);
        }
    }

    /// Loads the outgoing mail the SMTP server refused.
    pub(crate) async fn load_failed_mail(self) {
        if let Some(failed) = self.report(api::failed_mail().await) {
            self.failed_mail.set(failed);
        }
    }

    /// Loads the calendars and makes the agenda load again.
    pub(crate) async fn load_calendars(self) {
        if let Some(calendars) = self.report(api::list_calendars().await) {
            self.calendars.set(calendars);
        }
        self.calendar_revision.update(|revision| *revision += 1);
    }

    /// Loads every account and its mailboxes.
    pub(crate) async fn load_accounts(self) {
        let Some(accounts) = self.report(api::list_accounts().await) else {
            return;
        };
        self.accounts.set(accounts.clone());
        self.accounts_loaded.set(true);
        self.load_failed_mail().await;
        self.load_calendars().await;
        for account in accounts {
            self.load_mailboxes(&account.id, false).await;
        }
    }

    /// Reloads what is visible after engine events were lost: accounts, failed mail, calendars
    /// and the mailboxes, and the open mailbox's message list. A running sync's status line is
    /// dropped, as its end may have been lost. [`Self::load_mailboxes`] checks the open mailbox
    /// after loading, so an account switch meanwhile is kept.
    pub(crate) async fn resync(self) {
        self.sync.update(status::forget_running);
        self.load_accounts().await;
        if let Some(open) = self.mailbox.get_untracked() {
            self.load_mailboxes(&open.account, true).await;
        }
    }

    /// Loads the mailboxes of an account; opens its INBOX if nothing is open yet. With
    /// `changed`, the open mailbox of this account is loaded again too.
    pub(crate) async fn load_mailboxes(self, account: &str, changed: bool) {
        let Some(mailboxes) = self.report(api::list_mailboxes(account).await) else {
            return;
        };
        let open = self.mailbox.get_untracked();
        match open {
            None => {
                if let Some(inbox) = mailboxes.iter().find(|mailbox| mailbox.name == "INBOX") {
                    self.open_mailbox(inbox);
                }
            }
            Some(open) if open.account == account => {
                if let Some(current) = mailboxes
                    .iter()
                    .find(|mailbox| open.is(account, &mailbox.name))
                {
                    let mut updated = OpenMailbox::of(current);
                    updated.revision = open.revision + u32::from(changed);
                    if updated != open {
                        self.mailbox.set(Some(updated));
                    }
                }
            }
            Some(_) => {}
        }
        self.mailboxes.update(|all| {
            all.insert(account.to_owned(), mailboxes);
        });
    }

    /// Updates the status line and reloads what a sync changed.
    pub(crate) fn on_engine_event(self, event: EngineEvent) {
        self.sync.update(|sync| status::apply(sync, &event));
        let reload = match event {
            EngineEvent::MailboxSynced {
                account,
                mailbox,
                counts,
            } => {
                let changed =
                    counts.new_messages + counts.flag_changes + counts.removed > 0 || counts.reset;
                let open = self.mailbox.with_untracked(|open| {
                    open.as_ref()
                        .is_some_and(|open| open.is(&account, &mailbox))
                });
                (changed && open).then_some((account, true))
            }
            EngineEvent::SyncFinished { account } => Some((account, false)),
            EngineEvent::CalendarSynced { counts, .. } => {
                if counts.changed + counts.removed > 0 || counts.reset {
                    leptos::task::spawn_local(self.load_calendars());
                }
                None
            }
            EngineEvent::OperationFailed { account, error } => {
                self.notify(
                    NoticeKind::Error,
                    format!("{account}: a change was undone: {error}"),
                );
                Some((account, true))
            }
            EngineEvent::DownloadFailed { account, error } => {
                self.notify(
                    NoticeKind::Error,
                    format!("{account}: a message could not be downloaded: {error}"),
                );
                None
            }
            EngineEvent::SendFailed { account, error } => {
                self.notify(
                    NoticeKind::Error,
                    format!("{account}: a message was not sent: {error}"),
                );
                leptos::task::spawn_local(self.load_failed_mail());
                None
            }
            EngineEvent::MessageSent { account } => {
                self.notify(NoticeKind::Success, format!("Message sent from {account}"));
                // A reply or forward marked its original.
                Some((account, true))
            }
            _ => None,
        };
        if let Some((account, changed)) = reload {
            leptos::task::spawn_local(async move { self.load_mailboxes(&account, changed).await });
        }
    }
}

#[cfg(test)]
mod tests {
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
        assert_eq!(list_source(None, ""), None);
        assert_eq!(
            list_source(Some(inbox()), "  "),
            Some(ListSource::Mailbox(inbox()))
        );
        assert_eq!(
            list_source(Some(inbox()), " invoice "),
            Some(ListSource::Search("invoice".to_owned()))
        );
    }

    #[test]
    fn postponed_password_requests_are_asked_again() {
        let owner = Owner::new();
        owner.set();
        let ui = Ui::new();
        ui.request_password("work".to_owned());
        ui.request_password("home".to_owned());

        ui.postpone_password("work");
        assert_eq!(ui.password_requests.get_untracked(), ["home"]);
        assert_eq!(ui.password_postponed.get_untracked(), ["work"]);

        ui.resume_password_requests();
        assert_eq!(ui.password_requests.get_untracked(), ["home", "work"]);
        assert_eq!(ui.password_postponed.get_untracked(), Vec::<String>::new());
    }
}
