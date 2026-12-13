//! The address books and calendars of a DAV account in Settings → Accounts: a switch each to
//! sync it or not. Every one the server lists is shown, also those switched off, so they can be
//! switched on again. Off, Hermod deletes its contacts or events here (the engine refuses while
//! changes to them wait for the server, and the error says so); on, it is synced afresh.

use crate::state::Ui;
use crate::tauri::call;
use hermod_protocol::{DavAccountSummary, DavCollection, DavCollectionKind, DavCollectionSync};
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

/// The collections of one DAV account, with a sync switch each; `changed` runs after a
/// switch (to load the accounts again).
#[component]
pub(crate) fn DavCollectionList(
    account: DavAccountSummary,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let busy = RwSignal::new(false);
    let id = StoredValue::new(account.id.clone());
    let toggle = move |collection: &DavCollection, on: bool| {
        let change = DavCollectionSync {
            account: id.get_value(),
            kind: collection.kind,
            href: collection.href.clone(),
            synced: on,
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            let result =
                call::<()>("set_dav_collection_sync", SyncArgument { change: &change }).await;
            ui.report(result);
            busy.set(false);
            changed();
            ui.load_calendars().await;
        });
    };
    let rows = ordered(&account)
        .into_iter()
        .map(|collection| {
            let label = collection.name.clone();
            let hint = collection_hint(&collection);
            let synced = collection.synced;
            let switch_label = format!("Sync {} {label}", kind_name(collection.kind));
            let target = StoredValue::new(collection);
            view! {
                <div class="setting-row" class:unsynced=!synced>
                    <div class="setting-text">
                        <span class="setting-label">{label}</span>
                        <span class="hint">{hint}</span>
                    </div>
                    <div class="setting-control">
                        <input type="checkbox" class="switch" aria-label=switch_label
                            prop:checked=synced disabled=move || busy.get()
                            on:change=move |event| {
                                let on = event_target_checked(&event);
                                target.with_value(|collection| toggle(collection, on));
                            } />
                    </div>
                </div>
            }
        })
        .collect_view();
    let title = format!("Address books and calendars of {}", account.id);
    view! {
        <h3 class="settings-subheading">{title.clone()}</h3>
        <p class="hint settings-subhint">"Switched off, Hermod keeps nothing of it on this computer: its contacts or events leave Contacts, Calendar, search and the recipient suggestions. Switched on again, it is synced afresh."</p>
        <div class="settings-group folder-downloads dav-collections" role="group" aria-label=title>
            {rows}
        </div>
    }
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
        assert_eq!(
            collection_hint(&collection(DavCollectionKind::Calendar, "Holidays")),
            "Calendar"
        );
    }
}
