//! A clickable address in the reader (From, To, Cc): a button that opens a small menu with
//! "Add to contacts…" (or "Edit contact" for an address that belongs to a contact), "New
//! message to…" and "Copy address". "Add to contacts…" opens the contact editor prefilled with
//! the name and the address, in the default address book (the Local one or a synced one, which
//! the editor lets the user change).
//!
//! Keyboard: Enter or Space opens the menu on its first entry, the down and up arrows on the
//! first or the last; in the menu the arrows, Home and End move, Escape closes it and gives the
//! focus back to the address, Tab closes it.
//!
//! A message window has no contacts view: there "Add to contacts…" and "Edit contact" open the
//! contact in the main window, which comes forward ([`show_contact`] on its event).

use crate::dav_api;
use crate::folders::{focus_first, keep_in_window, menu_key};
use crate::icon::Icon;
use crate::state::{NoticeKind, Screen, Ui};
use hermod_protocol::WindowContact;
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, KeyboardEvent};

/// The open menu: where it sits, and the contact the address belongs to (if any).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Opened {
    left: f64,
    top: f64,
    contact: Option<i64>,
    /// Focus the last entry (opened with the up arrow), else the first.
    last: bool,
}

/// An address with its menu; `children` is what the button shows (the name and the address,
/// as the reader shows them).
#[component]
pub(crate) fn AddressMenu(
    /// The name that goes with the address, if any (for a new contact).
    name: Option<String>,
    address: String,
    /// More classes of the button.
    #[prop(optional)]
    class: &'static str,
    children: Children,
) -> impl IntoView {
    let opened: RwSignal<Option<Opened>> = RwSignal::new(None);
    let button = NodeRef::<html::Button>::new();
    let lookup = address.clone();
    let show = move |last: bool| {
        let Some(element) = button.get_untracked() else {
            return;
        };
        let rect = element.get_bounding_client_rect();
        let address = lookup.clone();
        leptos::task::spawn_local(async move {
            // Unknown (the lookup failed): offered as new, which the editor can still cancel.
            let contact = dav_api::contact_by_address(&address).await.ok().flatten();
            opened.set(Some(Opened {
                left: rect.left(),
                top: rect.bottom() + 4.0,
                contact,
                last,
            }));
        });
    };
    let close = move |restore_focus: bool| {
        opened.set(None);
        if restore_focus && let Some(element) = button.get_untracked() {
            let _ = element.focus();
        }
    };
    let toggle = {
        let show = show.clone();
        move |_| {
            if opened.with_untracked(Option::is_some) {
                close(false);
            } else {
                show(false);
            }
        }
    };
    let key = move |event: KeyboardEvent| {
        let last = match event.key().as_str() {
            "ArrowDown" => false,
            "ArrowUp" => true,
            _ => return,
        };
        // Not the next message: the arrow opens the menu.
        event.prevent_default();
        event.stop_propagation();
        show(last);
    };
    let target = StoredValue::new((name, address));
    view! {
        <button type="button" node_ref=button class=format!("address-button {class}")
            aria-haspopup="menu"
            aria-expanded=move || opened.with(Option::is_some).to_string()
            on:click=toggle on:keydown=key>
            {children()}
        </button>
        {move || opened.get().map(|at| view! {
            <div class="menu-backdrop" on:click=move |_| close(false)></div>
            <AddressActions at target close />
        })}
    }
}

/// The open menu of an address.
#[component]
fn AddressActions(
    at: Opened,
    target: StoredValue<(Option<String>, String)>,
    close: impl Fn(bool) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let node = NodeRef::<html::Div>::new();
    Effect::new(move |_| {
        if let Some(menu) = node.get() {
            keep_in_window(&menu);
            if at.last {
                focus_last(&menu);
            } else {
                focus_first(&menu);
            }
        }
    });
    let address = target.with_value(|(_, address)| address.clone());
    let label = address.clone();
    let then = move |action: fn(Ui, Option<&str>, &str, Option<i64>)| {
        move |_: web_sys::MouseEvent| {
            close(false);
            target.with_value(|(name, address)| action(ui, name.as_deref(), address, at.contact));
        }
    };
    let contact_entry = if at.contact.is_some() {
        view! {
            <button role="menuitem" on:click=then(edit_contact)>
                <Icon icon=icondata::LuPencil />"Edit contact"
            </button>
        }
        .into_any()
    } else {
        view! {
            <button role="menuitem" on:click=then(add_contact)>
                <Icon icon=icondata::LuUserPlus />"Add to contacts…"
            </button>
        }
        .into_any()
    };
    view! {
        <div class="context-menu address-menu" role="menu" aria-label=label node_ref=node
            style=format!("left: {}px; top: {}px", at.left, at.top)
            on:keydown=move |event| if menu_key(&event) { close(true) }>
            <div class="menu-label ellipsis" aria-hidden="true">{address}</div>
            {contact_entry}
            <button role="menuitem" on:click=then(new_message)>
                <Icon icon=icondata::LuMailPlus />"New message to…"
            </button>
            <button role="menuitem" on:click=then(copy_address)>
                <Icon icon=icondata::LuCopy />"Copy address"
            </button>
        </div>
    }
}

/// Focuses the last entry of `menu`.
fn focus_last(menu: &HtmlElement) {
    let Ok(found) = menu.query_selector_all("[role=menuitem]:not(:disabled)") else {
        return;
    };
    if let Some(last) = found
        .item(found.length().saturating_sub(1))
        .and_then(|node| node.dyn_into::<HtmlElement>().ok())
    {
        let _ = last.focus();
    }
}

/// Opens the contact editor with the name and the address, in the default address book.
fn add_contact(ui: Ui, name: Option<&str>, address: &str, _: Option<i64>) {
    open_contact(
        ui,
        WindowContact::Add {
            name: name.map(str::to_owned),
            address: address.to_owned(),
        },
    );
}

/// Opens the contact the address belongs to in the editor.
fn edit_contact(ui: Ui, _: Option<&str>, _: &str, contact: Option<i64>) {
    if let Some(id) = contact {
        open_contact(ui, WindowContact::Edit(id));
    }
}

/// Opens `contact` in the contacts view; a message window has none, so there the main window
/// opens it (and comes forward).
fn open_contact(ui: Ui, contact: WindowContact) {
    if crate::message_window::is_message_window() {
        leptos::task::spawn_local(async move {
            ui.report(crate::message_window::contact_in_main(&contact).await);
        });
    } else {
        show_contact(ui, contact);
    }
}

/// Shows Contacts with `contact` in the editor: a new one prefilled with the name and the
/// address, or an existing one. In the main window, for its own address menu and for a
/// message window's.
pub(crate) fn show_contact(ui: Ui, contact: WindowContact) {
    match contact {
        WindowContact::Add { name, address } => {
            let address = address.as_str();
            let card =
                crate::contacts::sender_card(name.as_deref().unwrap_or(address), Some(address));
            ui.contact_prefill().set(Some(card));
        }
        WindowContact::Edit(id) => ui.contact_edit().set(Some(id)),
    }
    ui.show(Screen::Contacts);
}

fn new_message(ui: Ui, _: Option<&str>, address: &str, _: Option<i64>) {
    crate::reader::compose_to(ui, address);
}

fn copy_address(ui: Ui, _: Option<&str>, address: &str, _: Option<i64>) {
    let Some(clipboard) = web_sys::window().map(|window| window.navigator().clipboard()) else {
        return;
    };
    let promise = clipboard.write_text(address);
    let address = address.to_owned();
    leptos::task::spawn_local(async move {
        match wasm_bindgen_futures::JsFuture::from(promise).await {
            Ok(_) => ui.notify(NoticeKind::Success, format!("{address} copied")),
            Err(_) => ui.notify(
                NoticeKind::Info,
                "The address could not be copied: the system did not allow it.",
            ),
        }
    });
}
