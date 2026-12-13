//! The context menu of the message list's rows (right-click, the context menu key or
//! Shift+F10 on the focused row): open in a window of its own, answer, mark, move, archive and
//! delete. It acts on the selection when the row is part of it, else on the row, which it
//! selects. Keys and placement are the folder menu's ([`crate::folders`]).

use crate::api;
use crate::folders::{focus_first, keep_in_window, menu_key};
use crate::icon::Icon;
use crate::keys;
use crate::roles::Role;
use crate::selection::Selection;
use crate::state::{ListData, Ui};
use crate::triage::{self, Availability, FLAGGED, SEEN, Triage};
use hermod_protocol::ReplyKind;
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, KeyboardEvent, MouseEvent};

/// The open row menu; provided by the main window.
#[derive(Clone, Copy)]
pub(crate) struct RowMenus {
    menu: RwSignal<Option<Menu>>,
    /// The row the menu was opened on; it gets the focus back when the menu closes.
    opener: StoredValue<Option<HtmlElement>, LocalStorage>,
}

#[derive(Debug, Clone, PartialEq)]
struct Menu {
    x: f64,
    y: f64,
    /// The messages it acts on, in list order.
    ids: Vec<i64>,
}

/// The messages a menu opened on row `id` acts on: the selection if the row is part of a
/// selection of several (in list order), else the row alone (then selected).
fn targets(selection: &Selection, order: &[i64], id: i64) -> (Vec<i64>, bool) {
    if selection.len() > 1 && selection.contains(id) {
        (selection.in_order(order), false)
    } else {
        (vec![id], true)
    }
}

impl RowMenus {
    pub(crate) fn provide() -> Self {
        let menus = Self {
            menu: RwSignal::new(None),
            opener: StoredValue::new_local(None),
        };
        provide_context(menus);
        menus
    }

    /// Opens the menu of row `id` where the pointer is.
    pub(crate) fn open(self, ui: Ui, id: i64, event: &MouseEvent) {
        event.prevent_default();
        let opener = event
            .current_target()
            .and_then(|target| target.dyn_into::<HtmlElement>().ok());
        let at = (f64::from(event.client_x()), f64::from(event.client_y()));
        self.show(ui, id, at, opener);
    }

    /// Opens the menu of the focused row `id` from the keyboard (the context menu key or
    /// Shift+F10), below the row's start.
    pub(crate) fn open_from_key(self, ui: Ui, id: i64, event: &KeyboardEvent) {
        let key = event.key();
        if key != "ContextMenu" && !(key == "F10" && event.shift_key()) {
            return;
        }
        event.prevent_default();
        event.stop_propagation();
        let Some(opener) = event
            .current_target()
            .and_then(|target| target.dyn_into::<HtmlElement>().ok())
        else {
            return;
        };
        let rect = opener.get_bounding_client_rect();
        self.show(ui, id, (rect.left() + 24.0, rect.bottom()), Some(opener));
    }

    /// Unless a menu is open (the `contextmenu` event the browser fires after the context
    /// menu key would open a second one), opens it for row `id` at `(x, y)`.
    fn show(self, ui: Ui, id: i64, (x, y): (f64, f64), opener: Option<HtmlElement>) {
        if self.menu.with_untracked(Option::is_some) {
            return;
        }
        let (ids, select) = ui.list().with_untracked(|ListData { order, .. }| {
            ui.selection()
                .with_untracked(|selection| targets(selection, order, id))
        });
        if select {
            ui.selection().set(Selection::single(id));
        }
        self.opener.set_value(opener);
        self.menu.set(Some(Menu { x, y, ids }));
    }

    /// Closes the menu; `restore_focus` gives the row it came from the focus back.
    pub(crate) fn close(self, restore_focus: bool) {
        if self.menu.with_untracked(Option::is_none) {
            return;
        }
        self.menu.set(None);
        if restore_focus
            && let Some(opener) = self.opener.get_value()
            && opener.is_connected()
        {
            let _ = opener.focus();
        }
    }
}

/// The menu, placed once in the main window.
#[component]
pub(crate) fn RowMenuView() -> impl IntoView {
    let menus = expect_context::<RowMenus>();
    let close = move || menus.close(false);
    view! {
        <Show when=move || menus.menu.with(Option::is_some)>
            <div
                class="menu-backdrop"
                on:click=move |_| close()
                on:wheel=move |_| close()
                on:contextmenu=move |event| { event.prevent_default(); close(); }
            ></div>
            <MenuItems />
        </Show>
    }
}

/// The open mailbox's account and name (None in a search, where messages of any account show).
fn list_location(ui: Ui) -> (Option<String>, Option<String>) {
    let searching = !ui.query.with_untracked(|query| query.trim().is_empty());
    match ui.mailbox.get_untracked() {
        Some(open) if !searching => (Some(open.account), Some(open.name)),
        _ => (None, None),
    }
}

#[component]
fn MenuItems() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let menus = expect_context::<RowMenus>();
    let Some(menu) = menus.menu.get_untracked() else {
        return ().into_any();
    };
    let style = format!("left: {}px; top: {}px", menu.x, menu.y);
    let node = NodeRef::<html::Div>::new();
    // Once the menu is in the page: inside the window, its first entry focused.
    Effect::new(move |_| {
        let Some(menu) = node.get() else {
            return;
        };
        keep_in_window(&menu);
        focus_first(&menu);
    });
    let ids = StoredValue::new(menu.ids.clone());
    let single = (menu.ids.len() == 1).then(|| menu.ids[0]);
    let (account, mailbox) = list_location(ui);
    let archive = triage::availability(ui, account.as_deref(), mailbox.as_deref(), Role::Archive);
    let all_unread = ui.list().with_untracked(|ListData { rows, .. }| {
        menu.ids.iter().all(|id| {
            rows.get(id)
                .is_some_and(|summary| !summary.flags.iter().any(|flag| flag == SEEN))
        })
    });
    let all_flagged = triage::all_have(ui, &menu.ids, FLAGGED);
    // Every entry closes the menu first; the row gets the focus back unless the entry opens
    // something of its own (a window, a dialog).
    let act = move |restore: bool, action: Box<dyn FnOnce(Vec<i64>)>| {
        menus.close(restore);
        action(ids.get_value());
    };
    let reply = move |kind: ReplyKind| {
        move |_: MouseEvent| {
            act(
                false,
                Box::new(move |ids: Vec<i64>| {
                    let Some(&id) = ids.first() else { return };
                    leptos::task::spawn_local(async move {
                        if let Some(draft) = ui.report(api::reply_draft(id, kind).await) {
                            ui.compose.set(Some(draft));
                        }
                    });
                }),
            );
        }
    };
    let single_entries = single.map(|id| {
        view! {
            <button role="menuitem" on:click=move |_| act(false, Box::new(move |_: Vec<i64>| crate::message_window::open(ui, id)))>
                <Icon icon=icondata::LuAppWindow />"Open in new window"
                <span class="menu-shortcut">{keys::label("Mod+O")}</span>
            </button>
            <hr class="menu-separator" />
            <button role="menuitem" on:click=reply(ReplyKind::Reply)>
                <Icon icon=icondata::LuReply />"Reply"<span class="menu-shortcut">"R"</span>
            </button>
            <button role="menuitem" on:click=reply(ReplyKind::ReplyAll)>
                <Icon icon=icondata::LuReplyAll />"Reply all"
                <span class="menu-shortcut">{keys::label("Shift+R")}</span>
            </button>
            <button role="menuitem" on:click=reply(ReplyKind::Forward)>
                <Icon icon=icondata::LuForward />"Forward"<span class="menu-shortcut">"F"</span>
            </button>
            <hr class="menu-separator" />
        }
    });
    let (move_account, move_from) = (account.clone(), mailbox.clone());
    let archive_title = match archive {
        Availability::Ready => None,
        Availability::Missing => Some("This account has no Archive folder"),
        Availability::Here => Some("Already in Archive"),
    };
    view! {
        <div
            class="context-menu"
            role="menu"
            aria-label="Message actions"
            style=style
            node_ref=node
            on:keydown=move |event| if menu_key(&event) { menus.close(true) }
            // The context menu key pressed in the menu: no second (native) menu over it.
            on:contextmenu=move |event| event.prevent_default()
        >
            {single_entries}
            <button role="menuitem" on:click=move |_| act(true, Box::new(move |ids: Vec<i64>| triage::toggle_read(ui, ids)))>
                {if all_unread {
                    view! { <Icon icon=icondata::LuMailOpen />"Mark as read" }.into_any()
                } else {
                    view! { <Icon icon=icondata::LuMail />"Mark as unread" }.into_any()
                }}
                <span class="menu-shortcut">"U"</span>
            </button>
            <button role="menuitem" on:click=move |_| act(true, Box::new(move |ids: Vec<i64>| triage::toggle_flag(ui, ids)))>
                <Icon icon=icondata::LuFlag />{if all_flagged { "Remove flag" } else { "Flag" }}
                <span class="menu-shortcut">"S"</span>
            </button>
            <hr class="menu-separator" />
            <button role="menuitem" on:click=move |_| {
                let (account, from) = (move_account.clone(), move_from.clone());
                act(false, Box::new(move |ids: Vec<i64>| triage::request_move(ui, ids, account, from)));
            }>
                <Icon icon=icondata::LuFolderInput />"Move to…"<span class="menu-shortcut">"V"</span>
            </button>
            <button
                role="menuitem"
                disabled={archive != Availability::Ready}
                title=archive_title
                on:click=move |_| act(true, Box::new(move |ids: Vec<i64>| triage::request(ui, Triage::Archive, ids)))
            >
                <Icon icon=icondata::LuArchive />"Archive"<span class="menu-shortcut">"E"</span>
            </button>
            <hr class="menu-separator" />
            <button role="menuitem" class="danger-text" on:click=move |_| act(true, Box::new(move |ids: Vec<i64>| triage::request(ui, Triage::Delete, ids)))>
                <Icon icon=icondata::LuTrash2 />"Delete"
                <span class="menu-shortcut">{keys::label("Delete")}</span>
            </button>
        </div>
    }
    .into_any()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row of a selection of several: the menu acts on all of them, in list order; any
    /// other row: on that row alone, which is selected.
    #[test]
    fn the_menu_acts_on_the_selection_it_was_opened_in() {
        let order = [1, 2, 3, 4];
        let mut selection = Selection::default();
        selection.toggle(3);
        selection.toggle(1);
        assert_eq!(targets(&selection, &order, 3), (vec![1, 3], false));
        assert_eq!(targets(&selection, &order, 2), (vec![2], true));
        assert_eq!(
            targets(&Selection::single(4), &order, 4),
            (vec![4], true),
            "a single selection is the row itself"
        );
        assert_eq!(targets(&Selection::default(), &order, 1), (vec![1], true));
    }
}
