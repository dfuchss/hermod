//! The address books and calendars of a DAV account in Settings → Accounts: a switch each to
//! sync it or not. Every one the server lists is shown, also those switched off, so they can be
//! switched on again. Off, Hermod deletes its contacts or events here (the engine refuses while
//! changes to them wait for the server, and the error says so); on, it is synced afresh. A
//! synced, writable one can be the default for new contacts or events (one of each kind); the
//! functions at the end pick where something new goes, falling back as before there were
//! defaults when none is set or it is off, read-only or gone.

use crate::state::Ui;
use crate::tauri::call;
use hermod_protocol::{
    AddressBookSummary, CalendarSummary, DavAccountSummary, DavCollection, DavCollectionDefault,
    DavCollectionKind, DavCollectionSync,
};
use leptos::prelude::*;
use serde::Serialize;

/// The collections of `account` in the order shown: address books, then calendars, each by
/// name (as the server lists them).
pub(crate) fn ordered(account: &DavAccountSummary) -> Vec<DavCollection> {
    let mut collections = account.collections.clone();
    collections.sort_by(|a, b| {
        (a.kind == DavCollectionKind::Calendar, a.name.to_lowercase())
            .cmp(&(b.kind == DavCollectionKind::Calendar, b.name.to_lowercase()))
    });
    collections
}

/// The kind in a sentence: `address book` or `calendar`.
pub(crate) fn kind_name(kind: DavCollectionKind) -> &'static str {
    match kind {
        DavCollectionKind::AddressBook => "address book",
        DavCollectionKind::Calendar => "calendar",
    }
}

/// What the row says under the name.
pub(crate) fn collection_hint(collection: &DavCollection) -> String {
    let kind = match collection.kind {
        DavCollectionKind::AddressBook => "Address book",
        DavCollectionKind::Calendar => "Calendar",
    };
    let mut hint = kind.to_owned();
    if collection.read_only {
        hint.push_str(" · read-only");
    }
    if !collection.synced {
        hint.push_str(" · not synced, nothing of it is kept here");
    }
    if collection.default {
        hint.push_str(match collection.kind {
            DavCollectionKind::AddressBook => " · new contacts go here",
            DavCollectionKind::Calendar => " · new events go here",
        });
    }
    hint
}

/// The collections of every DAV account that has listed some.
#[component]
pub(crate) fn DavCollectionLists(
    dav: LocalResource<Result<Vec<DavAccountSummary>, String>>,
) -> impl IntoView {
    move || {
        dav.get()
            .and_then(Result::ok)
            .unwrap_or_default()
            .into_iter()
            .filter(|account| !account.collections.is_empty())
            .map(|account| view! { <DavCollectionList account changed=move || dav.refetch() /> })
            .collect_view()
    }
}

#[derive(Serialize)]
struct SyncArgument<'a> {
    change: &'a DavCollectionSync,
}

#[derive(Serialize)]
struct DefaultArgument<'a> {
    change: &'a DavCollectionDefault,
}

/// What a row changes: its sync, or whether it is the default.
enum Change {
    Sync(DavCollectionSync),
    Default(DavCollectionDefault),
}

/// Sends the change; an error (such as changes still waiting for the server) is shown, and the
/// list is loaded again either way, so the switches show what is so.
fn apply(ui: Ui, busy: RwSignal<bool>, changed: impl Fn() + 'static, change: Change) {
    busy.set(true);
    leptos::task::spawn_local(async move {
        let result = match &change {
            Change::Sync(change) => {
                call::<()>("set_dav_collection_sync", SyncArgument { change }).await
            }
            Change::Default(change) => {
                call::<()>("set_default_dav_collection", DefaultArgument { change }).await
            }
        };
        ui.report(result);
        busy.set(false);
        changed();
        ui.load_calendars().await;
    });
}

/// The collections of one DAV account, with a sync switch each and the default choice;
/// `changed` runs after a change (to load the accounts again).
#[component]
pub(crate) fn DavCollectionList(
    account: DavAccountSummary,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    let rows = ordered(&account)
        .into_iter()
        .map(|collection| {
            view! { <CollectionRow account=account.id.clone() collection busy changed /> }
        })
        .collect_view();
    let title = format!("Address books and calendars of {}", account.id);
    view! {
        <h3 class="settings-subheading">{title.clone()}</h3>
        <p class="hint settings-subhint">"Switched off, Hermod keeps nothing of it on this computer: its contacts or events leave Contacts, Calendar, search and the recipient suggestions. Switched on again, it is synced afresh. New contacts and events go to the default address book and calendar."</p>
        <div class="settings-group folder-downloads dav-collections" role="group" aria-label=title>
            {rows}
        </div>
    }
}

/// One address book or calendar: its sync switch, and (synced and writable) Default.
#[component]
fn CollectionRow(
    account: String,
    collection: DavCollection,
    busy: RwSignal<bool>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let label = collection.name.clone();
    let hint = collection_hint(&collection);
    let kind = kind_name(collection.kind);
    let (synced, default) = (collection.synced, collection.default);
    let can_be_default = synced && !collection.read_only;
    let switch_label = format!("Sync {kind} {label}");
    let default_label = format!("Make {label} the default {kind}");
    let target = StoredValue::new((account, collection));
    let toggle = move |on: bool| {
        let (account, collection) = target.get_value();
        let change = DavCollectionSync {
            account,
            kind: collection.kind,
            href: collection.href,
            synced: on,
        };
        apply(ui, busy, changed, Change::Sync(change));
    };
    let choose = move |_| {
        let (account, collection) = target.get_value();
        // Pressed again: no default any more.
        let href = (!collection.default).then_some(collection.href);
        let change = DavCollectionDefault {
            account,
            kind: collection.kind,
            href,
        };
        apply(ui, busy, changed, Change::Default(change));
    };
    view! {
        <div class="setting-row" class:unsynced=!synced>
            <div class="setting-text">
                <span class="setting-label">{label}</span>
                <span class="hint">{hint}</span>
            </div>
            <div class="setting-control">
                {can_be_default.then(|| view! {
                    <button type="button" class="default-choice" aria-label=default_label
                        aria-pressed=default.to_string() disabled=move || busy.get()
                        on:click=choose>"Default"</button>
                })}
                <input type="checkbox" class="switch" aria-label=switch_label
                    prop:checked=synced disabled=move || busy.get()
                    on:change=move |event| toggle(event_target_checked(&event)) />
            </div>
        </div>
    }
}

/// The address book a new contact goes to: the default, else the first writable one (as
/// before there were defaults).
pub(crate) fn new_contact_book(books: &[AddressBookSummary]) -> Option<i64> {
    books
        .iter()
        .find(|book| book.default && !book.read_only)
        .or_else(|| books.iter().find(|book| !book.read_only))
        .map(|book| book.id)
}

/// The calendar a new event goes to: the default, else the first writable one.
pub(crate) fn new_event_calendar(calendars: &[CalendarSummary]) -> Option<i64> {
    calendars
        .iter()
        .find(|calendar| calendar.default && !calendar.read_only)
        .or_else(|| calendars.iter().find(|calendar| !calendar.read_only))
        .map(|calendar| calendar.id)
}

/// The calendar an invitation's event goes to unless the user picks another: the default,
/// else the first writable one, else the first (the server then refuses it, and the change
/// waits for the user).
pub(crate) fn invitation_calendar(calendars: &[CalendarSummary]) -> Option<i64> {
    calendars
        .iter()
        .find(|calendar| calendar.default && !calendar.read_only)
        .or_else(|| calendars.iter().find(|calendar| !calendar.read_only))
        .or_else(|| calendars.first())
        .map(|calendar| calendar.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collection(kind: DavCollectionKind, name: &str) -> DavCollection {
        DavCollection {
            kind,
            href: format!("/{name}/"),
            name: name.to_owned(),
            color: None,
            read_only: false,
            synced: true,
            default: false,
        }
    }

    #[test]
    fn address_books_come_first_then_calendars_by_name() {
        let account = DavAccountSummary {
            id: "cloud".to_owned(),
            url: "https://cloud.example.org".to_owned(),
            username: "ada".to_owned(),
            sync_contacts: true,
            sync_calendars: true,
            address_books: Vec::new(),
            calendars: Vec::new(),
            insecure_local_test: false,
            invitations_by: hermod_protocol::InvitationsBy::default(),
            collections: vec![
                collection(DavCollectionKind::Calendar, "work"),
                collection(DavCollectionKind::AddressBook, "Rowing club"),
                collection(DavCollectionKind::Calendar, "Holidays"),
                collection(DavCollectionKind::AddressBook, "contacts"),
            ],
        };
        let names: Vec<String> = ordered(&account)
            .into_iter()
            .map(|collection| collection.name)
            .collect();
        assert_eq!(names, ["contacts", "Rowing club", "Holidays", "work"]);
    }

    fn calendar(id: i64, read_only: bool, default: bool) -> CalendarSummary {
        CalendarSummary {
            id,
            account: "cloud".to_owned(),
            name: format!("calendar {id}"),
            color: None,
            event_count: 0,
            read_only,
            default,
        }
    }

    #[test]
    fn new_events_go_to_the_default_else_the_first_writable_calendar() {
        let shared = calendar(1, true, false);
        let home = calendar(2, false, false);
        let work = calendar(3, false, true);
        let all = [shared.clone(), home.clone(), work];
        assert_eq!(new_event_calendar(&all), Some(3));
        assert_eq!(invitation_calendar(&all), Some(3));
        // No default (none set, or it is off or gone): as before there were defaults.
        let without = [shared.clone(), home];
        assert_eq!(new_event_calendar(&without), Some(2));
        assert_eq!(invitation_calendar(&without), Some(2));
        // A read-only default (made read-only on the server since) does not count.
        let read_only_default = [calendar(4, true, true), calendar(5, false, false)];
        assert_eq!(new_event_calendar(&read_only_default), Some(5));
        assert_eq!(invitation_calendar(&read_only_default), Some(5));
        assert_eq!(new_event_calendar(std::slice::from_ref(&shared)), None);
        // Only read-only calendars: the invitation goes to the first, the server decides.
        assert_eq!(invitation_calendar(&[shared]), Some(1));
        assert_eq!(new_event_calendar(&[]), None);
        assert_eq!(invitation_calendar(&[]), None);
    }

    #[test]
    fn new_contacts_go_to_the_default_else_the_first_writable_book() {
        let book = |id: i64, read_only: bool, default: bool| AddressBookSummary {
            id,
            account: "Cloud".to_owned(),
            name: format!("book {id}"),
            contact_count: 0,
            read_only,
            default,
        };
        let directory = book(1, true, false);
        let contacts = book(2, false, false);
        let club = book(3, false, true);
        assert_eq!(
            new_contact_book(&[directory.clone(), contacts.clone(), club]),
            Some(3)
        );
        assert_eq!(new_contact_book(&[directory.clone(), contacts]), Some(2));
        assert_eq!(new_contact_book(&[directory]), None);
    }

    #[test]
    fn the_hint_says_the_kind_and_what_is_off() {
        let mut book = collection(DavCollectionKind::AddressBook, "Directory");
        assert_eq!(collection_hint(&book), "Address book");
        book.read_only = true;
        book.synced = false;
        assert_eq!(
            collection_hint(&book),
            "Address book · read-only · not synced, nothing of it is kept here"
        );
        let mut holidays = collection(DavCollectionKind::Calendar, "Holidays");
        assert_eq!(collection_hint(&holidays), "Calendar");
        holidays.default = true;
        assert_eq!(collection_hint(&holidays), "Calendar · new events go here");
    }
}
