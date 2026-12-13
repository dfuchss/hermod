//! "Move to…" for a contact or an event: a dialog that lists the address books or calendars
//! the item can move to, grouped by DAV account (the Local address book under "On this
//! device"). Only synced, writable ones are listed, and not the item's own. A long name ends
//! in "…" and shows in full as a hint; a long list scrolls; the arrow keys, Home and End go
//! through the list.

use crate::dialog::Modal;
use crate::icon::Icon;
use hermod_protocol::{AddressBookSummary, CalendarSummary};
use leptos::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{HtmlElement, KeyboardEvent};

/// Names longer than this get a hint with the full name, as the row may cut them off.
const LONG_NAME: usize = 28;

/// The full name as a hint, if it is long enough to be cut off.
pub(crate) fn long_name_hint(name: &str) -> Option<String> {
    (name.chars().count() > LONG_NAME).then(|| name.to_owned())
}

/// An address book or calendar an item can move to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Destination {
    pub(crate) id: i64,
    pub(crate) account: String,
    pub(crate) name: String,
    /// A calendar's color (None: an address book).
    pub(crate) color: Option<String>,
}

/// What the dialog asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MoveRequest {
    pub(crate) title: String,
    pub(crate) hint: String,
    pub(crate) destinations: Vec<Destination>,
}

/// The writable calendars other than `current`.
pub(crate) fn calendar_destinations(
    calendars: &[CalendarSummary],
    current: i64,
) -> Vec<Destination> {
    calendars
        .iter()
        .filter(|calendar| !calendar.read_only && calendar.id != current)
        .map(|calendar| Destination {
            id: calendar.id,
            account: calendar.account.clone(),
            name: calendar.name.clone(),
            color: Some(
                calendar
                    .color
                    .clone()
                    .unwrap_or_else(|| "var(--accent)".to_owned()),
            ),
        })
        .collect()
}

/// The heading of the Local address book among the DAV accounts.
pub(crate) const ON_THIS_DEVICE: &str = "On this device";

/// The account an address book is listed under: its DAV account, or "On this device" for
/// Local.
pub(crate) fn book_group(book: &AddressBookSummary) -> String {
    if book.local {
        ON_THIS_DEVICE.to_owned()
    } else {
        book.account.clone()
    }
}

/// The writable address books other than `current` (Local among them).
pub(crate) fn book_destinations(books: &[AddressBookSummary], current: i64) -> Vec<Destination> {
    books
        .iter()
        .filter(|book| !book.read_only && book.id != current)
        .map(|book| Destination {
            id: book.id,
            account: book_group(book),
            name: book.name.clone(),
            color: None,
        })
        .collect()
}

/// The destinations by account, accounts in the order they first appear.
fn grouped(destinations: Vec<Destination>) -> Vec<(String, Vec<Destination>)> {
    let mut groups: Vec<(String, Vec<Destination>)> = Vec::new();
    for destination in destinations {
        match groups
            .iter_mut()
            .find(|(account, _)| *account == destination.account)
        {
            Some((_, members)) => members.push(destination),
            None => groups.push((destination.account.clone(), vec![destination])),
        }
    }
    groups
}

/// The dialog, open while `request` is Some; `on_pick` gets the chosen destination's id.
#[component]
pub(crate) fn MoveDialog(
    request: RwSignal<Option<MoveRequest>>,
    on_pick: Callback<i64>,
) -> impl IntoView {
    let open = Signal::derive(move || request.with(Option::is_some));
    view! {
        <Modal open on_close=move || request.set(None) class="move-dialog">
            {move || request.get().map(|asked| view! { <MoveChoice asked request on_pick /> })}
        </Modal>
    }
}

#[component]
fn MoveChoice(
    asked: MoveRequest,
    request: RwSignal<Option<MoveRequest>>,
    on_pick: Callback<i64>,
) -> impl IntoView {
    let empty = asked.destinations.is_empty();
    let groups = grouped(asked.destinations);
    let several = groups.len() > 1;
    let mut first = true;
    let sections = groups
        .into_iter()
        .map(|(account, members)| {
            let rows = members
                .into_iter()
                .map(|destination| {
                    let focus = std::mem::take(&mut first);
                    destination_row(destination, focus, request, on_pick)
                })
                .collect_view();
            view! {
                <li class="move-group">
                    {several.then(|| view! { <div class="move-account" aria-hidden="true">{account.clone()}</div> })}
                    <ul role="group" aria-label=account>{rows}</ul>
                </li>
            }
        })
        .collect_view();
    view! {
        <div class="dialog-body">
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuFolderInput /></div>
                <div class="move-heading">
                    <h3>{asked.title}</h3>
                    <p>{asked.hint}</p>
                </div>
            </div>
            {if empty {
                view! { <p class="hint move-empty">"There is nowhere to move it. Other places are read-only or switched off."</p> }.into_any()
            } else {
                view! { <ul class="move-list" on:keydown=move |event| list_key(&event)>{sections}</ul> }.into_any()
            }}
            <div class="dialog-actions">
                <button type="button" autofocus=empty on:click=move |_| request.set(None)>"Cancel"</button>
            </div>
        </div>
    }
}

fn destination_row(
    destination: Destination,
    focus: bool,
    request: RwSignal<Option<MoveRequest>>,
    on_pick: Callback<i64>,
) -> impl IntoView {
    let id = destination.id;
    let hint = long_name_hint(&destination.name);
    let swatch = destination.color.map(|color| {
        view! { <span class="move-swatch" style=format!("background: {color}") aria-hidden="true" /> }
    });
    view! {
        <li>
            <button type="button" class="entry move-target" autofocus=focus data-tooltip=hint
                on:click=move |_| {
                    request.set(None);
                    on_pick.run(id);
                }>
                {match swatch {
                    Some(swatch) => swatch.into_any(),
                    None => view! { <Icon icon=icondata::LuBookUser /> }.into_any(),
                }}
                <span class="label ellipsis">{destination.name}</span>
            </button>
        </li>
    }
}

/// Up, Down, Home and End move the focus through the list's buttons.
fn list_key(event: &KeyboardEvent) {
    let Some(element) = event
        .current_target()
        .and_then(|target| target.dyn_into::<HtmlElement>().ok())
    else {
        return;
    };
    let Ok(found) = element.query_selector_all("button.move-target") else {
        return;
    };
    let buttons: Vec<HtmlElement> = (0..found.length())
        .filter_map(|index| found.item(index)?.dyn_into().ok())
        .collect();
    let Some(last) = buttons.len().checked_sub(1) else {
        return;
    };
    let focused = event.target().map(JsValue::from);
    let current = buttons
        .iter()
        .position(|button| focused.as_ref() == Some(&JsValue::from(button.clone())));
    let next = match (event.key().as_str(), current) {
        ("ArrowDown", Some(index)) => (index + 1).min(last),
        ("ArrowUp", Some(index)) => index.saturating_sub(1),
        ("Home", _) | ("ArrowDown", None) => 0,
        ("End", _) | ("ArrowUp", None) => last,
        _ => return,
    };
    event.prevent_default();
    if let Some(button) = buttons.get(next) {
        let _ = button.focus();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn destination(id: i64, account: &str) -> Destination {
        Destination {
            id,
            account: account.to_owned(),
            name: format!("place {id}"),
            color: None,
        }
    }

    #[test]
    fn destinations_are_grouped_by_account_in_their_order() {
        let groups = grouped(vec![
            destination(1, "Cloud"),
            destination(2, "Work"),
            destination(3, "Cloud"),
        ]);
        let ids: Vec<(String, Vec<i64>)> = groups
            .into_iter()
            .map(|(account, members)| (account, members.iter().map(|member| member.id).collect()))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("Cloud".to_owned(), vec![1, 3]),
                ("Work".to_owned(), vec![2])
            ]
        );
    }

    #[test]
    fn only_other_writable_calendars_are_offered() {
        let calendar = |id: i64, read_only: bool| CalendarSummary {
            id,
            account: "Cloud".to_owned(),
            name: format!("calendar {id}"),
            color: None,
            event_count: 0,
            read_only,
            default: false,
        };
        let offered = calendar_destinations(
            &[calendar(1, false), calendar(2, true), calendar(3, false)],
            1,
        );
        assert_eq!(
            offered.iter().map(|offer| offer.id).collect::<Vec<_>>(),
            vec![3]
        );
    }
}
