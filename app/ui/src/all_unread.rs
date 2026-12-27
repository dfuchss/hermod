//! All unread, the list of the unread mail of several accounts (switched on in Settings →
//! General): its row in the sidebar, its settings, and what is open and stays listed.
//!
//! A message read there stays listed until another folder opens, as in the list of a folder
//! nothing vanishes under the pointer: the view remembers every message it listed since it was
//! opened (the visit) and asks for them along with the unread. Settings, the calendar and a
//! search are no other folder. Which folders take part is the engine's answer
//! ([`MailboxSummary::in_all_unread`]).

use crate::icon::Icon;
use crate::settings::SettingRow;
use crate::state::{Screen, Ui};
use crate::tauri::call;
use hermod_protocol::{ConnectionState, MailboxSummary, SmartFolders, SmartInbox};
use leptos::prelude::*;
use std::collections::{HashMap, HashSet};

crate::tauri::commands! {
    fn set_smart_inbox(settings: &SmartInbox) -> ();
}

/// The settings of the view, whether it is open, and what it listed since.
#[derive(Clone, Copy)]
pub(crate) struct AllUnread {
    settings: RwSignal<SmartInbox>,
    /// Open in place of a mailbox; the number is bumped to load the list again.
    open: RwSignal<Option<u32>>,
    /// The messages listed since the view was opened.
    visited: StoredValue<HashSet<i64>>,
}

impl AllUnread {
    pub(crate) fn new() -> Self {
        Self {
            settings: RwSignal::new(SmartInbox::default()),
            open: RwSignal::new(None),
            visited: StoredValue::new(HashSet::new()),
        }
    }

    /// Whether the sidebar shows the view.
    pub(crate) fn enabled(self) -> bool {
        self.settings.with(|settings| settings.all_unread)
    }

    /// The revision of the open list; None while the view is not open.
    pub(crate) fn revision(self) -> Option<u32> {
        self.open.get()
    }

    /// Whether the view is open (a search may cover it).
    pub(crate) fn is_open(self) -> bool {
        self.open.with(Option::is_some)
    }

    /// [`Self::is_open`] outside a reactive context.
    pub(crate) fn is_open_untracked(self) -> bool {
        self.open.with_untracked(Option::is_some)
    }

    /// Another folder opens: the visit is over.
    pub(crate) fn leave(self) {
        if self.is_open_untracked() {
            self.open.set(None);
        }
        self.visited.update_value(HashSet::clear);
    }

    /// Loads the open list again.
    pub(crate) fn refresh(self) {
        if self.is_open_untracked() {
            self.open
                .update(|open| *open = open.map(|revision| revision.wrapping_add(1)));
        }
    }

    /// The list shows `ids`: they stay for this visit.
    pub(crate) fn listed(self, ids: &[i64]) {
        if self.is_open_untracked() {
            self.visited.update_value(|visited| visited.extend(ids));
        }
    }

    /// The messages listed in this visit.
    pub(crate) fn visited(self) -> Vec<i64> {
        self.visited
            .with_value(|visited| visited.iter().copied().collect())
    }

    /// Reads the settings from the backend.
    pub(crate) async fn load(self) {
        if let Ok(settings) = call::<SmartInbox>("smart_inbox", ()).await {
            let _ = self.settings.try_set(settings);
        }
    }

    #[cfg(test)]
    pub(crate) fn enable(self) {
        self.settings.update(|settings| settings.all_unread = true);
    }
}

impl Ui {
    /// Opens All unread because the user picked it.
    pub(crate) fn choose_all_unread(self) {
        self.mailbox_chosen();
        self.show(Screen::Mail);
        self.open_all_unread();
    }

    /// Opens All unread in the list, as [`Ui::open_mailbox`] a mailbox. Opened again while it
    /// is open, it is the same visit: what was read stays.
    pub(crate) fn open_all_unread(self) {
        self.reset_list(!self.all_unread().is_open_untracked());
        self.all_unread().open.update(|open| {
            *open = Some(open.map_or(0, |revision| revision.wrapping_add(1)));
        });
        self.mailbox.set(None);
    }

    /// The view was switched off, or its settings are another profile's: an open one gives way
    /// to the first Inbox.
    pub(crate) fn close_all_unread_if_off(self) {
        let view = self.all_unread();
        if view.settings.with_untracked(|settings| settings.all_unread) || !view.is_open_untracked()
        {
            return;
        }
        match self.first_inbox() {
            Some(inbox) => self.open_mailbox(&inbox),
            None => view.leave(),
        }
    }

    /// The INBOX of the first account (in the sidebar's order) that has one.
    pub(crate) fn first_inbox(self) -> Option<MailboxSummary> {
        self.accounts.with_untracked(|accounts| {
            self.mailboxes.with_untracked(|all| {
                accounts.iter().find_map(|account| {
                    all.get(&account.id)?
                        .iter()
                        .find(|mailbox| mailbox.name == "INBOX")
                        .cloned()
                })
            })
        })
    }

    /// Changes the settings of the view at once and saves them; then the mailboxes say anew
    /// which take part. Not saved, they are as before.
    fn save_all_unread(self, change: impl FnOnce(&mut SmartInbox)) {
        let settings = self.all_unread().settings;
        let before = settings.get_untracked();
        settings.update(change);
        let after = settings.get_untracked();
        leptos::task::spawn_local(async move {
            if self.report(set_smart_inbox(&after).await).is_none() {
                settings.set(before);
                return;
            }
            let accounts = self.accounts.with_untracked(|accounts| {
                accounts
                    .iter()
                    .map(|account| account.id.clone())
                    .collect::<Vec<_>>()
            });
            for account in accounts {
                self.load_mailboxes(&account, false).await;
            }
            self.close_all_unread_if_off();
            self.all_unread().refresh();
        });
    }
}

/// How many unread messages the list of the view holds, by its folders.
fn unread_count(accounts: &[String], all: &HashMap<String, Vec<MailboxSummary>>) -> u64 {
    accounts
        .iter()
        .filter_map(|account| all.get(account))
        .flatten()
        .filter(|mailbox| mailbox.in_all_unread)
        .map(|mailbox| mailbox.unread_count)
        .sum()
}

/// Whether the folders of the view among `now` differ from those among `before`, or their
/// mail does: then its list loads again.
pub(crate) fn members_changed(before: &[MailboxSummary], now: &[MailboxSummary]) -> bool {
    let members = |mailboxes: &[MailboxSummary]| -> Vec<(i64, u64, u64)> {
        mailboxes
            .iter()
            .filter(|mailbox| mailbox.in_all_unread)
            .map(|mailbox| (mailbox.id, mailbox.unread_count, mailbox.message_count))
            .collect()
    };
    members(before) != members(now)
}

/// `Work, Personal and Club`.
fn enumerated(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// The accounts that take part, in the sidebar's order. Read in a reactive context, it tracks
/// them.
fn accounts_shown(ui: Ui) -> Vec<String> {
    let settings = ui.all_unread().settings;
    ui.accounts.with(|accounts| {
        settings.with(|settings| {
            accounts
                .iter()
                .map(|account| account.id.clone())
                .filter(|account| settings.includes(account))
                .collect()
        })
    })
}

/// What the empty view says (title and text): everything is read, as far as the accounts that
/// are not connected were synced. Read in a reactive context, it tracks the accounts and their
/// connections.
pub(crate) fn empty_text(ui: Ui) -> (String, String) {
    let accounts = accounts_shown(ui);
    let offline: Vec<String> = ui.backend().with(|backend| {
        accounts
            .iter()
            .filter(|account| {
                backend.connections.get(*account).is_some_and(|connection| {
                    matches!(
                        connection.state,
                        ConnectionState::Offline | ConnectionState::AuthFailed
                    )
                })
            })
            .cloned()
            .collect()
    });
    all_read(&accounts, &offline)
}

fn all_read(accounts: &[String], offline: &[String]) -> (String, String) {
    if accounts.is_empty() {
        return (
            "No account chosen".to_owned(),
            "Choose the accounts of All unread in Settings → General.".to_owned(),
        );
    }
    let mut text = format!("No unread mail in {}.", enumerated(accounts));
    if !offline.is_empty() {
        let verb = if offline.len() == 1 { "is" } else { "are" };
        text = format!(
            "{text} {} {verb} not connected: newer mail there is not listed yet.",
            enumerated(offline)
        );
    }
    ("All read".to_owned(), text)
}

/// The row above the accounts that opens the view, with the unread mail it lists.
#[component]
pub(crate) fn AllUnreadEntry() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let view = ui.all_unread();
    let is_open = move || view.is_open() && ui.query.with(String::is_empty);
    let unread = Memo::new(move |_| {
        let accounts: Vec<String> = ui
            .accounts
            .with(|accounts| accounts.iter().map(|account| account.id.clone()).collect());
        ui.mailboxes.with(|all| unread_count(&accounts, all))
    });
    let title = move || match enumerated(&accounts_shown(ui)) {
        names if names.is_empty() => "No account takes part".to_owned(),
        names => format!("Unread mail in {names}"),
    };
    view! {
        <Show when=move || view.enabled()>
            <button
                class="entry all-unread"
                class:active=is_open
                aria-current=move || is_open().then_some("page")
                title=title
                on:click=move |_| ui.choose_all_unread()
            >
                <Icon icon=icondata::LuCircleDot />
                <span class="label ellipsis">"All unread"</span>
                <Show when=move || { unread.get() > 0 }>
                    <span class="pill" aria-label=move || format!("{} unread", unread.get())>
                        {move || unread.get()}
                    </span>
                </Show>
            </button>
        </Show>
    }
}

/// The settings of the view: whether the sidebar shows it, which folders it looks in and in
/// which accounts.
#[component]
pub(crate) fn AllUnreadSettings() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let view = ui.all_unread();
    let settings = view.settings;
    let folders = move |choice: SmartFolders, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || settings.with(|s| s.folders == choice).to_string()
                on:click=move |_| ui.save_all_unread(|s| s.folders = choice)>{label}</button>
        }
    };
    let choose = move |account: String, on: bool| {
        ui.save_all_unread(|settings| {
            settings.leave_out.retain(|left_out| *left_out != account);
            if !on {
                settings.leave_out.push(account);
            }
        });
    };
    view! {
        <SettingRow label="All unread" hint="One list of the unread mail of several accounts, above them in the sidebar.">
            <input type="checkbox" class="switch" prop:checked=move || view.enabled()
                on:change=move |event| { let on = event_target_checked(&event); ui.save_all_unread(|s| s.all_unread = on); } />
        </SettingRow>
        <Show when=move || view.enabled()>
            <SettingRow label="Look in" hint="Never in Junk, Trash, Sent, Drafts or Archive, nor in folders inside them.">
                <div class="segmented" role="group" aria-label="Look in">
                    {folders(SmartFolders::All, "Inboxes and folders")}
                    {folders(SmartFolders::Inboxes, "Inboxes only")}
                </div>
            </SettingRow>
            <SettingRow label="Accounts" hint="Whose mail All unread lists. An account added later takes part.">
                <div class="account-choices" role="group" aria-label="Accounts of All unread">
                    <For
                        each=move || ui.accounts.with(|accounts| accounts.iter().map(|account| account.id.clone()).collect::<Vec<_>>())
                        key=Clone::clone
                        children=move |account| {
                            let (id, name) = (account.clone(), account.clone());
                            view! {
                                <label>
                                    <input type="checkbox" aria-label=account.clone()
                                        prop:checked=move || settings.with(|s| s.includes(&id))
                                        on:change=move |event| choose(account.clone(), event_target_checked(&event)) />
                                    <span class="ellipsis" title=name.clone()>{name.clone()}</span>
                                </label>
                            }
                        }
                    />
                </div>
            </SettingRow>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(account: &str, id: i64, name: &str, unread: u64) -> MailboxSummary {
        MailboxSummary {
            id,
            account: account.to_owned(),
            name: name.to_owned(),
            display_name: name.to_owned(),
            delimiter: Some("/".to_owned()),
            special_use: None,
            message_count: 10,
            unread_count: unread,
            synced: true,
            in_all_unread: name != "Junk",
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Only the folders that take part, only of the accounts there are.
    #[test]
    fn the_count_is_that_of_the_folders_that_take_part() {
        let all = HashMap::from([
            (
                "work".to_owned(),
                vec![
                    mailbox("work", 1, "INBOX", 3),
                    mailbox("work", 2, "Junk", 40),
                ],
            ),
            ("club".to_owned(), vec![mailbox("club", 3, "Members", 2)]),
            (
                "removed".to_owned(),
                vec![mailbox("removed", 4, "INBOX", 9)],
            ),
        ]);
        assert_eq!(unread_count(&names(&["work", "club"]), &all), 5);
        assert_eq!(unread_count(&[], &all), 0);
    }

    #[test]
    fn the_list_loads_again_when_the_mail_of_its_folders_changed() {
        let before = [
            mailbox("work", 1, "INBOX", 3),
            mailbox("work", 2, "Junk", 4),
        ];
        let mut now = before.clone();
        now[1].unread_count = 5;
        assert!(!members_changed(&before, &now), "Junk takes no part");
        now[0].unread_count = 4;
        assert!(members_changed(&before, &now));
        let mut left_out = before.clone();
        left_out[0].in_all_unread = false;
        assert!(members_changed(&before, &left_out));
    }

    #[test]
    fn the_empty_view_says_whose_mail_is_read() {
        let accounts = names(&["Work", "Personal", "Club"]);
        assert_eq!(
            all_read(&accounts, &[]),
            (
                "All read".to_owned(),
                "No unread mail in Work, Personal and Club.".to_owned()
            )
        );
        let (_, text) = all_read(&accounts, &names(&["Club"]));
        assert!(
            text.ends_with("Club is not connected: newer mail there is not listed yet."),
            "{text}"
        );
        let (title, _) = all_read(&[], &[]);
        assert_eq!(title, "No account chosen");
    }

    /// Opened again, or left for a search or the calendar, it is the same visit; another
    /// folder ends it.
    #[test]
    fn a_visit_lasts_until_another_folder_opens() {
        let owner = Owner::new();
        owner.set();
        let ui = Ui::new();
        ui.all_unread().enable();
        ui.choose_all_unread();
        assert!(ui.mailbox.with_untracked(Option::is_none));
        ui.all_unread().listed(&[1, 2]);
        ui.show(Screen::Calendar);
        ui.query.set("invoice".to_owned());
        ui.choose_all_unread();
        assert_eq!(ui.screen().get_untracked(), Screen::Mail);
        assert_eq!(ui.query.get_untracked(), "");
        let mut visited = ui.all_unread().visited();
        visited.sort_unstable();
        assert_eq!(visited, [1, 2]);

        ui.choose_mailbox(&mailbox("work", 1, "INBOX", 3));
        assert!(!ui.all_unread().is_open());
        assert_eq!(ui.all_unread().visited(), Vec::<i64>::new());
        // An answer that comes late is no part of the next visit.
        ui.all_unread().listed(&[3]);
        assert_eq!(ui.all_unread().visited(), Vec::<i64>::new());
    }

    /// Switched off while it is open: the first account's Inbox; without one, no list.
    #[test]
    fn switched_off_the_open_view_gives_way_to_the_first_inbox() {
        let owner = Owner::new();
        owner.set();
        let ui = Ui::new();
        ui.all_unread().enable();
        ui.choose_all_unread();
        ui.close_all_unread_if_off();
        assert!(ui.all_unread().is_open(), "it is on");
        ui.all_unread().settings.set(SmartInbox::default());
        ui.close_all_unread_if_off();
        assert!(!ui.all_unread().is_open());
        assert_eq!(ui.mailbox.get_untracked(), None);
    }
}
