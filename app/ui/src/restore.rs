//! The view of the last time: Hermod reopens the folder (or All unread, the calendar, the
//! contacts) that was open when it was closed, with the message that was selected.
//!
//! The backend keeps it per data directory ([`LastView`]: names and an id, nothing of the
//! mail). At a start the accounts and their mailboxes load one after the other, so the view
//! comes back in steps, and each step waits for what it needs: the screen for the calendars
//! and contacts, the folder for its account's mailboxes, the message for the folder's list.
//! What is gone meanwhile is left out without a word: the first Inbox opens instead of a
//! folder, no message is selected. The user always wins: once they pick a folder, a screen or
//! a message, what has not come back stays away.
//!
//! A message selected this way stays unread if it was: nobody opened it now. A click on it (or
//! opening it again later) reads it as always.

use crate::selection::Selection;
use crate::state::{OpenMailbox, Screen, Ui};
use crate::tauri::call;
use hermod_protocol::{EngineEvent, LastFolder, LastScreen, LastView, MailboxSummary};
use leptos::prelude::*;

crate::tauri::commands! {
    fn save_last_view(view: &LastView) -> ();
}

/// What has not come back yet.
#[derive(Clone, Copy)]
pub(crate) struct Restore {
    screen: RwSignal<Option<LastScreen>>,
    folder: RwSignal<Option<LastFolder>>,
    message: RwSignal<Option<i64>>,
    /// The accounts' mailboxes are loading for the first time: no INBOX opens in place of a
    /// folder that may still come.
    starting: RwSignal<bool>,
    /// The folder came back and the user has not picked another since: it stays open whichever
    /// INBOX is synced first.
    reopened: RwSignal<bool>,
    /// The account of the folder that came back until its first sync: when that finds the
    /// folder gone, the first Inbox opens.
    unverified: RwSignal<Option<String>>,
    /// The message came back and was not clicked yet: it does not count as opened.
    unopened: RwSignal<Option<i64>>,
    /// The view as the backend has it for sure; None while a save is on its way or failed.
    saved: StoredValue<Option<LastView>>,
    /// The latest save.
    save: StoredValue<u32>,
}

/// What the mailboxes of an account, just loaded, mean for the folder to reopen.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// Here it is.
    Open(MailboxSummary),
    /// It may still come: nothing else opens.
    Wait,
    /// As without a folder to reopen.
    AsUsual,
}

impl Restore {
    pub(crate) fn new() -> Self {
        Self {
            screen: RwSignal::new(None),
            folder: RwSignal::new(None),
            message: RwSignal::new(None),
            starting: RwSignal::new(false),
            reopened: RwSignal::new(false),
            unverified: RwSignal::new(None),
            unopened: RwSignal::new(None),
            saved: StoredValue::new(None),
            save: StoredValue::new(0),
        }
    }

    /// Asks the backend for the last view, before the accounts are loaded.
    pub(crate) async fn load(self) {
        if let Ok(Some(view)) = call::<Option<LastView>>("last_view", ()).await {
            self.begin(view);
        }
    }

    /// `view` is to come back.
    fn begin(self, view: LastView) {
        self.saved.set_value(Some(view.clone()));
        self.screen
            .set(Some(view.screen).filter(|screen| *screen != LastScreen::Mail));
        self.folder.set(Some(view.folder));
        self.message.set(view.message);
        self.starting.set(true);
    }

    /// The user picked a folder: neither the last one nor its message comes back.
    pub(crate) fn folder_chosen(self) {
        self.drop_folder();
        self.reopened.set(false);
        self.unverified.set(None);
    }

    /// `screen` is shown: another one no longer comes back, nor a message to a screen without
    /// a list.
    pub(crate) fn screen_chosen(self, screen: Screen) {
        if self.screen.with_untracked(Option::is_some) {
            self.screen.set(None);
        }
        if matches!(screen, Screen::Calendar | Screen::Contacts) {
            self.message.set(None);
        }
    }

    fn drop_folder(self) {
        self.folder.set(None);
        self.message.set(None);
    }

    /// Whether message `id` came back and was not clicked since. Read in a reactive context,
    /// it tracks that.
    pub(crate) fn stays_unread(self, id: i64) -> bool {
        self.unopened.get() == Some(id)
    }

    /// Message `id` was clicked: now it counts as opened.
    pub(crate) fn clicked(self, id: i64) {
        if self.unopened.get_untracked() == Some(id) {
            self.unopened.set(None);
        }
    }

    /// Whether something has yet to come back. Read in a reactive context, it tracks that.
    fn pending(self) -> bool {
        // All are read, so that a change of any is noticed.
        let pending = [
            self.starting.get(),
            self.screen.with(Option::is_some),
            self.folder.with(Option::is_some),
            self.message.with(Option::is_some),
        ];
        pending.contains(&true)
    }

    fn step(self, account: &str, mailboxes: &[MailboxSummary]) -> Step {
        let found = self.folder.with_untracked(|folder| match folder {
            Some(LastFolder::Mailbox {
                account: wanted,
                name,
            }) if wanted == account => mailboxes
                .iter()
                .find(|mailbox| mailbox.name == *name)
                .cloned(),
            _ => None,
        });
        match found {
            Some(mailbox) => Step::Open(mailbox),
            None if self.starting.get_untracked() => Step::Wait,
            None => Step::AsUsual,
        }
    }
}

/// The account whose sync `event` ends, and whether it succeeded.
pub(crate) fn ended_sync(event: &EngineEvent) -> Option<(String, bool)> {
    match event {
        EngineEvent::SyncFinished { account } => Some((account.clone(), true)),
        EngineEvent::SyncFailed { account, .. } => Some((account.clone(), false)),
        _ => None,
    }
}

impl Ui {
    /// Whether the user has not begun anything in the mail: no search, and no message open or
    /// selected but the one that came back by itself.
    fn untouched(self) -> bool {
        let back = self.restore().unopened.get_untracked();
        let own = |id: i64| Some(id) != back;
        !self.message.get_untracked().is_some_and(own)
            && self.query.with_untracked(String::is_empty)
            && self.selection().with_untracked(|selection| {
                selection.len() == 0 || selection.only().is_some_and(|id| !own(id))
            })
    }

    /// Shows the calendar or the contacts again, once it is known that there are any, unless
    /// the user is at work in the mail by then.
    pub(crate) fn restore_screen(self) {
        if !self.untouched() {
            self.restore().screen.set(None);
            return;
        }
        let screen = match self.restore().screen.get_untracked() {
            Some(LastScreen::Calendar) if !self.calendars().with_untracked(Vec::is_empty) => {
                Screen::Calendar
            }
            Some(LastScreen::Contacts) if untrack(|| crate::sidebar::has_contacts(self)) => {
                Screen::Contacts
            }
            _ => {
                self.restore().screen.set(None);
                return;
            }
        };
        self.show(screen);
    }

    /// The accounts are known: All unread opens again if it is still switched on, and a folder
    /// of an account that is gone does not come back.
    pub(crate) fn restore_all_unread(self) {
        let restore = self.restore();
        match restore.folder.get_untracked() {
            Some(LastFolder::AllUnread) => {
                let message = restore.message.get_untracked();
                restore.drop_folder();
                if untrack(|| self.all_unread().enabled()) {
                    self.open_all_unread();
                    // Read before Hermod was closed, it is listed all the same.
                    self.all_unread().listed(message.as_slice());
                    restore.message.set(message);
                }
            }
            Some(LastFolder::Mailbox { account, .. }) => {
                let known = self
                    .accounts
                    .with_untracked(|accounts| accounts.iter().any(|it| it.id == account));
                if !known {
                    restore.drop_folder();
                }
            }
            None => {}
        }
    }

    /// The `mailboxes` of `account` were loaded: opens the last folder if it is one of them.
    /// True if that settles what is open: no INBOX opens then.
    pub(crate) fn restore_folder(self, account: &str, mailboxes: &[MailboxSummary]) -> bool {
        let restore = self.restore();
        match restore.step(account, mailboxes) {
            Step::Open(mailbox) => {
                let quiet = self.untouched();
                let message = restore.message.get_untracked();
                restore.drop_folder();
                if !quiet {
                    // The user is at work in what opened instead.
                    return false;
                }
                self.open_mailbox(&mailbox);
                restore.message.set(message);
                restore.reopened.set(true);
                restore.unverified.set(Some(account.to_owned()));
                true
            }
            Step::Wait => true,
            Step::AsUsual => self.leave_vanished(account, mailboxes),
        }
    }

    /// The reopened folder is no longer among the `mailboxes` of its `account` (renamed or
    /// deleted elsewhere while Hermod was closed, as the first sync found): the first Inbox
    /// opens. Renamed here, it has kept its id and stays.
    fn leave_vanished(self, account: &str, mailboxes: &[MailboxSummary]) -> bool {
        let gone =
            |open: &OpenMailbox| open.account == account && open.find_in(mailboxes).is_none();
        if self.restore().unverified.with_untracked(Option::is_none)
            || !self
                .mailbox
                .with_untracked(|open| open.as_ref().is_some_and(gone))
        {
            return false;
        }
        self.restore().reopened.set(false);
        self.restore().unverified.set(None);
        let Some(inbox) = self.first_inbox() else {
            return false;
        };
        self.open_mailbox(&inbox);
        true
    }

    /// Whether the folder that came back stays open whichever INBOX is synced first.
    pub(crate) fn folder_restored(self) -> bool {
        self.restore().reopened.get_untracked()
    }

    /// Every account's mailboxes were loaded once: if the last folder was not among them, the
    /// first Inbox opens as usual (the folder may still come, with the first sync of its
    /// account).
    pub(crate) fn restore_settled(self) {
        self.restore().starting.set(false);
        if self.mailbox.with_untracked(Option::is_none)
            && !self.all_unread().is_open_untracked()
            && let Some(inbox) = self.first_inbox()
        {
            let restore = self.restore();
            let late = restore.message.get_untracked();
            self.open_mailbox(&inbox);
            // Not of this list, unless no folder is waited for.
            restore
                .message
                .set(late.filter(|_| restore.folder.with_untracked(Option::is_some)));
        }
    }

    /// A sync of `account` ended (its mailboxes were loaded after it), `finished` or failed: a
    /// folder that did not come with it is gone, and one that was still there is no longer
    /// watched once a sync finished.
    pub(crate) fn restore_ends(self, account: &str, finished: bool) {
        let restore = self.restore();
        if finished
            && restore
                .unverified
                .with_untracked(|of| of.as_deref() == Some(account))
        {
            restore.unverified.set(None);
        }
        let waits = restore.folder.with_untracked(|folder| {
            matches!(folder, Some(LastFolder::Mailbox { account: of, .. }) if of == account)
        });
        if waits && !restore.starting.get_untracked() {
            restore.drop_folder();
        }
    }

    /// The list of the open folder (`folder`; else it lists a search) was loaded: selects the
    /// last message if it is listed and nothing else was selected. True if it did.
    pub(crate) fn restore_message(self, folder: bool, listed: &[i64]) -> bool {
        let restore = self.restore();
        if restore.folder.with_untracked(Option::is_some) {
            // This is the list of the Inbox that opened meanwhile.
            return false;
        }
        let Some(message) = restore.message.get_untracked() else {
            return false;
        };
        restore.message.set(None);
        let free = self.message.get_untracked().is_none()
            && self
                .selection()
                .with_untracked(|selection| selection.len() == 0);
        if !folder || !free || !listed.contains(&message) {
            return false;
        }
        restore.unopened.set(Some(message));
        self.selection().set(Selection::single(message));
        self.message.set(Some(message));
        true
    }
}

/// What to reopen at the next start; None while nothing is open, or while the last view has
/// not come back altogether (it would be lost with an app closed right away). Read in a
/// reactive context, it tracks all of it.
fn view_now(ui: Ui) -> Option<LastView> {
    if ui.restore().pending() {
        return None;
    }
    let folder = match ui.mailbox.get() {
        Some(open) => LastFolder::Mailbox {
            account: open.account,
            name: open.name,
        },
        None if ui.all_unread().is_open() => LastFolder::AllUnread,
        None => return None,
    };
    let screen = match ui.workspace().get() {
        Screen::Calendar => LastScreen::Calendar,
        Screen::Contacts => LastScreen::Contacts,
        Screen::Mail | Screen::Settings => LastScreen::Mail,
    };
    // A search is not reopened, so neither is a message found by it.
    let searching = !ui.query.with(|query| query.trim().is_empty());
    let message = ui.message.get().filter(|_| !searching);
    Some(LastView {
        screen,
        folder,
        message,
    })
}

/// Hands every change of the view to the backend at once, which waits for a pause before it
/// writes and does not wait when the app quits (a page is not told of that in time). Only the
/// main window does.
pub(crate) fn keep(ui: Ui) {
    let restore = ui.restore();
    Effect::new(move |_| {
        // Another message: the one that came back was left, and opens as any other again.
        let message = ui.message.get();
        if restore
            .unopened
            .get_untracked()
            .is_some_and(|id| message != Some(id))
        {
            restore.unopened.set(None);
        }
    });
    let view = Memo::new(move |_| view_now(ui));
    Effect::new(move |_| {
        let Some(view) = view.get() else { return };
        let mine = restore.save.get_value().wrapping_add(1);
        restore.save.set_value(mine);
        if restore
            .saved
            .with_value(|saved| saved.as_ref() == Some(&view))
        {
            return;
        }
        restore.saved.set_value(None);
        leptos::task::spawn_local(async move {
            match save_last_view(&view).await {
                Ok(()) if restore.save.try_get_value() == Some(mine) => {
                    restore.saved.set_value(Some(view));
                }
                Ok(()) => {}
                // Nothing the user could do about it, and nothing is lost but this.
                Err(error) => leptos::logging::warn!("the open view was not saved: {error}"),
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_protocol::{AccountSummary, SignaturePosition};

    fn account(id: &str) -> AccountSummary {
        AccountSummary {
            id: id.to_owned(),
            username: String::new(),
            host: String::new(),
            sender: None,
            sender_name: None,
            pop3: false,
            insecure_local_test: false,
            identities: Vec::new(),
            signatures: Vec::new(),
            signature_position: SignaturePosition::default(),
        }
    }

    fn mailbox(account: &str, id: i64, name: &str) -> MailboxSummary {
        MailboxSummary {
            id,
            account: account.to_owned(),
            name: name.to_owned(),
            display_name: name.to_owned(),
            delimiter: None,
            special_use: None,
            message_count: 1,
            unread_count: 1,
            synced: true,
            in_all_unread: true,
        }
    }

    fn work() -> Vec<MailboxSummary> {
        vec![mailbox("work", 1, "INBOX"), mailbox("work", 2, "Atlas")]
    }

    fn club() -> Vec<MailboxSummary> {
        vec![mailbox("club", 3, "INBOX"), mailbox("club", 4, "Members")]
    }

    fn in_folder(account: &str, name: &str) -> LastView {
        LastView {
            screen: LastScreen::Mail,
            folder: LastFolder::Mailbox {
                account: account.to_owned(),
                name: name.to_owned(),
            },
            message: Some(7),
        }
    }

    fn people() -> Vec<hermod_protocol::AddressBookSummary> {
        vec![hermod_protocol::AddressBookSummary {
            id: 1,
            account: "cloud".to_owned(),
            name: "People".to_owned(),
            contact_count: 2,
            read_only: false,
            default: true,
            local: false,
        }]
    }

    /// An app that starts with `last` as the view to come back, its accounts loaded.
    struct Start {
        _owner: Owner,
        ui: Ui,
    }

    impl Start {
        fn new(last: Option<LastView>, all_unread: bool) -> Self {
            let owner = Owner::new();
            owner.set();
            let ui = Ui::new();
            if all_unread {
                ui.all_unread().enable();
            }
            if let Some(last) = last {
                ui.restore().begin(last);
            }
            ui.accounts.set(vec![account("work"), account("club")]);
            ui.accounts_loaded.set(true);
            ui.restore_all_unread();
            Self { _owner: owner, ui }
        }

        /// The mailboxes of both accounts, in their order, as the start loads them.
        fn mailboxes(&self, work: Vec<MailboxSummary>, club: Vec<MailboxSummary>) {
            self.ui.take_mailboxes("work", work, false);
            self.ui.take_mailboxes("club", club, false);
            self.ui.restore_settled();
        }

        fn open(&self) -> Option<(String, String)> {
            self.ui
                .mailbox
                .get_untracked()
                .map(|open| (open.account, open.name))
        }

        fn has_open(&self, account: &str, name: &str) -> bool {
            self.open() == Some((account.to_owned(), name.to_owned()))
        }
    }

    #[test]
    fn a_fresh_start_opens_the_first_inbox() {
        let start = Start::new(None, false);
        start.mailboxes(work(), club());
        assert!(start.has_open("work", "INBOX"));
        assert!(!start.ui.restore_message(true, &[7]));
        let view = untrack(|| view_now(start.ui)).unwrap();
        assert_eq!(view.message, None);
    }

    #[test]
    fn the_last_folder_and_its_message_come_back() {
        let last = in_folder("club", "Members");
        let start = Start::new(Some(last.clone()), false);
        start.ui.take_mailboxes("work", work(), false);
        assert_eq!(start.open(), None, "no INBOX on the way");
        start.ui.take_mailboxes("club", club(), false);
        assert!(start.has_open("club", "Members"));
        start.ui.restore_settled();
        assert_eq!(untrack(|| view_now(start.ui)), None, "not all is back");
        assert!(start.ui.restore_message(true, &[5, 7]));
        assert_eq!(start.ui.message.get_untracked(), Some(7));
        assert_eq!(untrack(|| view_now(start.ui)), Some(last));
        // The first INBOX to sync does not take over.
        let mut synced = work();
        synced.push(mailbox("work", 9, "New"));
        start.ui.take_mailboxes("work", synced, false);
        assert!(start.has_open("club", "Members"));
    }

    /// It is not marked read by coming back, only once it is clicked.
    #[test]
    fn a_message_that_came_back_is_not_opened_yet() {
        let start = Start::new(Some(in_folder("work", "Atlas")), false);
        start.mailboxes(work(), club());
        assert!(start.ui.restore_message(true, &[7]));
        let restore = start.ui.restore();
        assert!(untrack(|| restore.stays_unread(7)));
        restore.clicked(5);
        assert!(untrack(|| restore.stays_unread(7)));
        restore.clicked(7);
        assert!(!untrack(|| restore.stays_unread(7)));
    }

    #[test]
    fn a_message_that_is_gone_leaves_nothing_selected() {
        let start = Start::new(Some(in_folder("work", "Atlas")), false);
        start.mailboxes(work(), club());
        assert!(!start.ui.restore_message(true, &[5, 6]));
        assert_eq!(start.ui.message.get_untracked(), None);
        // Not when it is listed later either: that is another moment.
        assert!(!start.ui.restore_message(true, &[7]));
        assert!(start.has_open("work", "Atlas"));
    }

    #[test]
    fn instead_of_a_folder_or_an_account_that_is_gone_the_first_inbox_opens() {
        for last in [in_folder("work", "Gone"), in_folder("removed", "INBOX")] {
            let start = Start::new(Some(last), false);
            start.mailboxes(work(), club());
            assert!(start.has_open("work", "INBOX"));
            // Message 7 is none of this list's, even if it had the id.
            assert!(!start.ui.restore_message(true, &[7]));
            start.ui.restore_ends("work", true);
            assert!(untrack(|| view_now(start.ui)).is_some(), "saved again");
        }
    }

    /// Its account's mailboxes come with its first sync: until that ends it may appear.
    #[test]
    fn a_folder_that_comes_late_opens_unless_the_user_is_at_work() {
        let late = |at_work: fn(Ui)| {
            let start = Start::new(Some(in_folder("club", "Members")), false);
            start.mailboxes(work(), Vec::new());
            assert!(start.has_open("work", "INBOX"));
            assert!(!start.ui.restore_message(true, &[7]));
            at_work(start.ui);
            start.ui.take_mailboxes("club", club(), true);
            start.open().unwrap().1
        };
        assert_eq!(late(|_| {}), "Members");
        assert_eq!(late(|ui| ui.message.set(Some(1))), "INBOX");
        assert_eq!(late(|ui| ui.query.set("invoice".to_owned())), "INBOX");
        let several = |ui: Ui| {
            let mut selection = Selection::single(1);
            selection.toggle(2);
            ui.selection().set(selection);
        };
        assert_eq!(late(several), "INBOX");
        assert_eq!(late(|ui| ui.choose_mailbox(&work()[1])), "Atlas");
        assert_eq!(late(|ui| ui.restore_ends("club", false)), "INBOX");
    }

    /// Renamed or deleted while Hermod was closed: it is there until the first sync.
    #[test]
    fn a_folder_the_first_sync_finds_gone_gives_way_to_the_first_inbox() {
        let start = Start::new(Some(in_folder("club", "Members")), false);
        start.mailboxes(work(), club());
        assert!(start.has_open("club", "Members"));
        let renamed = vec![club().remove(0), mailbox("club", 8, "People")];
        start.ui.take_mailboxes("club", renamed, true);
        assert!(start.has_open("work", "INBOX"));
    }

    /// Its id stays, so it stays open under its new name, which is saved.
    #[test]
    fn a_folder_renamed_here_stays_open() {
        for last in [Some(in_folder("club", "Members")), None] {
            let by_hand = last.is_none();
            let start = Start::new(last, false);
            start.mailboxes(work(), club());
            if by_hand {
                start.ui.choose_mailbox(&club()[1]);
                start.ui.message.set(Some(7));
            } else {
                assert!(start.ui.restore_message(true, &[7]));
            }
            let renamed = vec![club().remove(0), mailbox("club", 4, "Friends/Members")];
            start.ui.take_mailboxes("club", renamed, false);
            assert!(start.has_open("club", "Friends/Members"));
            assert_eq!(start.ui.message.get_untracked(), Some(7));
            assert_eq!(
                untrack(|| view_now(start.ui)),
                Some(in_folder("club", "Friends/Members"))
            );
        }
    }

    /// Only the first sync that succeeds says whether it was gone when Hermod started.
    #[test]
    fn a_folder_deleted_after_the_first_sync_does_not_open_the_inbox() {
        let after = |finished| {
            let start = Start::new(Some(in_folder("club", "Members")), false);
            start.mailboxes(work(), club());
            start.ui.restore_ends("club", finished);
            start
                .ui
                .take_mailboxes("club", vec![club().remove(0)], true);
            start.open().unwrap().1
        };
        assert_eq!(after(true), "Members");
        assert_eq!(after(false), "INBOX");
    }

    #[test]
    fn a_folder_picked_while_the_accounts_load_stays_open() {
        let start = Start::new(Some(in_folder("club", "Members")), false);
        start.ui.take_mailboxes("work", work(), false);
        start.ui.choose_mailbox(&work()[1]);
        start.ui.take_mailboxes("club", club(), false);
        start.ui.restore_settled();
        assert!(start.has_open("work", "Atlas"));
        assert!(!start.ui.restore_message(true, &[7]));
    }

    #[test]
    fn all_unread_comes_back_while_it_is_switched_on() {
        let last = LastView {
            folder: LastFolder::AllUnread,
            ..in_folder("work", "INBOX")
        };
        let start = Start::new(Some(last.clone()), true);
        start.mailboxes(work(), club());
        assert_eq!(start.open(), None);
        assert!(start.ui.all_unread().is_open_untracked());
        // The message was read when Hermod was closed: it is asked for with the unread.
        assert_eq!(start.ui.all_unread().visited(), [7]);
        assert!(start.ui.restore_message(true, &[7]));
        assert_eq!(untrack(|| view_now(start.ui)), Some(last.clone()));

        let off = Start::new(Some(last), false);
        off.mailboxes(work(), club());
        assert!(off.has_open("work", "INBOX"));
        assert!(!off.ui.restore_message(true, &[7]));
    }

    #[test]
    fn a_screen_comes_back_if_it_has_something_to_show() {
        let last = LastView {
            screen: LastScreen::Contacts,
            message: None,
            ..in_folder("work", "Atlas")
        };
        let start = Start::new(Some(last.clone()), false);
        start.ui.restore_screen();
        assert_eq!(start.ui.screen().get_untracked(), Screen::Mail);

        let start = Start::new(Some(last.clone()), false);
        start.ui.address_books().set(people());
        start.ui.restore_screen();
        assert_eq!(start.ui.screen().get_untracked(), Screen::Contacts);
        start.mailboxes(work(), club());
        assert_eq!(untrack(|| view_now(start.ui)), Some(last.clone()));

        // Nor does it cover what the user began in the mail; the message that came back by
        // itself is none of that.
        let after = |begin: fn(Ui)| {
            let start = Start::new(Some(in_folder("work", "Atlas")), false);
            start.mailboxes(work(), club());
            start.ui.restore().screen.set(Some(LastScreen::Contacts));
            start.ui.address_books().set(people());
            begin(start.ui);
            start.ui.restore_screen();
            start.ui.screen().get_untracked()
        };
        assert_eq!(after(|_| {}), Screen::Contacts);
        assert_eq!(
            after(|ui| assert!(ui.restore_message(true, &[7]))),
            Screen::Contacts
        );
        assert_eq!(after(|ui| ui.message.set(Some(1))), Screen::Mail);
        assert_eq!(after(|ui| ui.query.set("invoice".to_owned())), Screen::Mail);
        assert_eq!(
            after(|ui| ui.selection().set(Selection::single(1))),
            Screen::Mail
        );

        // The user opened the settings meanwhile: they stay.
        let start = Start::new(Some(last), false);
        start.ui.show(Screen::Settings);
        start.ui.restore_screen();
        assert_eq!(start.ui.screen().get_untracked(), Screen::Settings);
    }

    /// A message found by a search is not in the folder's list: only the folder is saved.
    #[test]
    fn a_search_saves_the_folder_without_the_message() {
        let start = Start::new(None, false);
        start.mailboxes(work(), club());
        start.ui.message.set(Some(9));
        let view = untrack(|| view_now(start.ui)).unwrap();
        assert_eq!(view.message, Some(9));
        start.ui.query.set("invoice".to_owned());
        let view = untrack(|| view_now(start.ui)).unwrap();
        assert_eq!(view.message, None);
    }
}
