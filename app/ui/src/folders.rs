//! Folder management from the sidebar: a context menu on accounts and folders, dialogs to
//! create, rename (or move into another folder) and delete folders, and dropping dragged
//! messages onto a folder to move them there.

use crate::api;
use crate::dialog::Modal;
use crate::icon::Icon;
use crate::state::Ui;
use crate::triage::{self, Triage};
use hermod_protocol::MailboxSummary;
use leptos::html;
use leptos::prelude::*;
use std::cell::RefCell;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{HtmlElement, KeyboardEvent, MouseEvent};

/// The open context menu and folder dialog; provided by the sidebar.
#[derive(Clone, Copy)]
pub(crate) struct FolderActions {
    menu: RwSignal<Option<Menu>>,
    dialog: RwSignal<Option<FolderDialog>>,
    /// The item the menu was opened from; Escape gives it the focus back.
    opener: StoredValue<Option<HtmlElement>, LocalStorage>,
}

impl FolderActions {
    pub(crate) fn new() -> Self {
        Self {
            menu: RwSignal::new(None),
            dialog: RwSignal::new(None),
            opener: StoredValue::new_local(None),
        }
    }

    /// Opens the menu of `mailbox` (None: of the account) where the pointer is.
    pub(crate) fn open_menu(
        self,
        event: &MouseEvent,
        account: String,
        mailbox: Option<MailboxSummary>,
    ) {
        event.prevent_default();
        let menu = Menu {
            x: f64::from(event.client_x()),
            y: f64::from(event.client_y()),
            account,
            mailbox,
        };
        self.show(menu, current_element(event.current_target()));
    }

    /// Opens the menu from the keyboard (Shift+F10 or the context menu key on the focused
    /// item), below that item.
    pub(crate) fn open_menu_from_key(
        self,
        event: &KeyboardEvent,
        account: String,
        mailbox: Option<MailboxSummary>,
    ) {
        let key = event.key();
        if key != "ContextMenu" && !(key == "F10" && event.shift_key()) {
            return;
        }
        event.prevent_default();
        let Some(opener) = current_element(event.current_target()) else {
            return;
        };
        let rect = opener.get_bounding_client_rect();
        let menu = Menu {
            x: rect.left() + 24.0,
            y: rect.bottom(),
            account,
            mailbox,
        };
        self.show(menu, Some(opener));
    }

    /// Opens `menu` unless one is open: the backdrop catches every pointer while it is, so a
    /// second request is the `contextmenu` event the browser fires after the context menu key
    /// (or Shift+F10) already opened it from the keyboard.
    fn show(self, menu: Menu, opener: Option<HtmlElement>) {
        if self.menu.with_untracked(Option::is_some) {
            return;
        }
        self.opener.set_value(opener);
        self.menu.set(Some(menu));
    }

    /// Closes the menu; `restore_focus` gives the item it came from the focus back.
    fn close_menu(self, restore_focus: bool) {
        self.menu.set(None);
        if restore_focus && let Some(opener) = self.opener.get_value() {
            let _ = opener.focus();
        }
    }
}

/// The element a handler is attached to.
fn current_element(target: Option<web_sys::EventTarget>) -> Option<HtmlElement> {
    target?.dyn_into().ok()
}

#[derive(Debug, Clone, PartialEq)]
struct Menu {
    x: f64,
    y: f64,
    account: String,
    mailbox: Option<MailboxSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FolderDialog {
    Create {
        account: String,
        parent: Option<i64>,
    },
    Rename(MailboxSummary),
    Delete(MailboxSummary),
}

/// Why a folder cannot be renamed or deleted; None if it can.
pub(crate) fn fixed_reason(mailbox: &MailboxSummary) -> Option<&'static str> {
    if mailbox.name.eq_ignore_ascii_case("INBOX") {
        Some("The inbox cannot be renamed or deleted")
    } else if mailbox.special_use.is_some() {
        Some("Special folders (Sent, Drafts, Trash, …) cannot be renamed or deleted")
    } else {
        None
    }
}

/// The last path step of a folder's display name: `Q3` of `Projects/Q3`.
fn leaf(mailbox: &MailboxSummary) -> String {
    match mailbox
        .delimiter
        .as_deref()
        .and_then(|text| text.chars().next())
    {
        Some(delimiter) => mailbox
            .display_name
            .rsplit(delimiter)
            .next()
            .unwrap_or_default()
            .to_owned(),
        None => mailbox.display_name.clone(),
    }
}

/// The parent of a folder among `mailboxes`: the one named like it without its last step.
fn parent_of(mailbox: &MailboxSummary, mailboxes: &[MailboxSummary]) -> Option<i64> {
    let delimiter = mailbox.delimiter.as_deref()?;
    let (outer, _) = mailbox.name.rsplit_once(delimiter)?;
    mailboxes
        .iter()
        .find(|candidate| candidate.name == outer)
        .map(|candidate| candidate.id)
}

/// Whether `candidate` is `mailbox` or inside it.
fn is_within(candidate: &MailboxSummary, mailbox: &MailboxSummary) -> bool {
    candidate.id == mailbox.id
        || mailbox.delimiter.as_deref().is_some_and(|delimiter| {
            candidate
                .name
                .starts_with(&format!("{}{delimiter}", mailbox.name))
        })
}

/// The folders a folder can be put into: every one but itself and those inside it.
fn parent_choices(
    mailboxes: &[MailboxSummary],
    moving: Option<&MailboxSummary>,
) -> Vec<MailboxSummary> {
    mailboxes
        .iter()
        .filter(|candidate| moving.is_none_or(|moving| !is_within(candidate, moving)))
        .cloned()
        .collect()
}

thread_local! {
    /// The messages being dragged from the list.
    static DRAGGED: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
}

/// Starts dragging the message `id`, with the rest of the selection if it is selected.
pub(crate) fn drag_messages(ui: Ui, id: i64) {
    let ids = ui.selection().with_untracked(|selection| {
        if selection.contains(id) {
            ui.list()
                .with_untracked(|list| selection.in_order(&list.order))
        } else {
            vec![id]
        }
    });
    DRAGGED.with(|dragged| *dragged.borrow_mut() = ids);
}

/// Moves the dragged messages into `mailbox` (of the same account: the move checks).
pub(crate) fn drop_messages(ui: Ui, mailbox: i64) {
    let ids = DRAGGED.with(|dragged| std::mem::take(&mut *dragged.borrow_mut()));
    triage::request(ui, Triage::Move(mailbox), ids);
}

/// Whether messages are being dragged.
pub(crate) fn dragging() -> bool {
    DRAGGED.with(|dragged| !dragged.borrow().is_empty())
}

/// Ends a drag that was not dropped on a folder.
pub(crate) fn drag_ended() {
    DRAGGED.with(|dragged| dragged.borrow_mut().clear());
}

/// The context menu and dialogs; placed once in the sidebar.
#[component]
pub(crate) fn FolderMenu() -> impl IntoView {
    let actions = expect_context::<FolderActions>();
    let close = move || actions.close_menu(false);
    view! {
        <Show when=move || actions.menu.with(Option::is_some)>
            <div class="menu-backdrop" on:click=move |_| close() on:contextmenu=move |event| { event.prevent_default(); close(); }></div>
            <MenuItems />
        </Show>
        <FolderDialogs />
    }
}

#[component]
fn MenuItems() -> impl IntoView {
    let actions = expect_context::<FolderActions>();
    let Some(menu) = actions.menu.get_untracked() else {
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
    let open = move |dialog: FolderDialog| {
        actions.close_menu(false);
        actions.dialog.set(Some(dialog));
    };
    let create = FolderDialog::Create {
        account: menu.account.clone(),
        parent: menu.mailbox.as_ref().map(|mailbox| mailbox.id),
    };
    let create_label = if menu.mailbox.is_some() {
        "New folder inside…"
    } else {
        "New folder…"
    };
    let mark_read = menu.mailbox.clone().map(|mailbox| {
        let ui = expect_context::<Ui>();
        let nothing_unread = mailbox.unread_count == 0;
        let mark = move |_| {
            actions.close_menu(false);
            mark_all_read(ui, &mailbox);
        };
        view! {
            <button
                role="menuitem"
                disabled=nothing_unread
                title=nothing_unread.then_some("No unread mail in this folder")
                on:click=mark
            >
                <Icon icon=icondata::LuCheckCheck />"Mark all as read"
            </button>
        }
    });
    let run_rules = menu.mailbox.clone().map(|mailbox| {
        let ui = expect_context::<Ui>();
        let run = move |_| {
            actions.close_menu(false);
            crate::rules::run_on(ui, mailbox.clone());
        };
        view! {
            <button role="menuitem" on:click=run>
                <Icon icon=icondata::LuPlay />"Run rules now"
            </button>
        }
    });
    let (ui, transfers) = (
        expect_context::<Ui>(),
        expect_context::<crate::transfer::Transfers>(),
    );
    // An .eml folder tree is imported into a POP3 account only: its folders are local.
    let pop3 = ui.accounts.with_untracked(|accounts| {
        accounts
            .iter()
            .any(|account| account.id == menu.account && account.pop3)
    });
    let tree_account = menu.account.clone();
    let transfer_items = menu.mailbox.clone().map(|mailbox| {
        let (export, tree_export, tree_parent) = (mailbox.clone(), mailbox.clone(), mailbox.clone());
        let tree_import = pop3.then(|| {
            let account = tree_account.clone();
            view! {
                <button role="menuitem" on:click=move |_| { actions.close_menu(false); crate::transfer::import_tree(ui, transfers, account.clone(), Some(&tree_parent)); }>
                    <Icon icon=icondata::LuFolderTree />"Import .eml folder tree here…"
                </button>
            }
        });
        view! {
            <hr class="menu-separator" />
            <button role="menuitem" on:click=move |_| { actions.close_menu(false); crate::transfer::import_into(ui, transfers, &mailbox); }>
                <Icon icon=icondata::LuFolderInput />"Import mail…"
            </button>
            {tree_import}
            <button role="menuitem" on:click=move |_| { actions.close_menu(false); crate::transfer::export_folder(ui, transfers, &export); }>
                <Icon icon=icondata::LuFolderOutput />"Export folder…"
            </button>
            <button role="menuitem" on:click=move |_| { actions.close_menu(false); crate::transfer::export_tree(ui, transfers, &tree_export); }>
                <Icon icon=icondata::LuFolderTree />"Export as .eml folder tree…"
            </button>
        }
    });
    let account_tree_import = (menu.mailbox.is_none() && pop3).then(|| {
        let account = tree_account.clone();
        view! {
            <hr class="menu-separator" />
            <button role="menuitem" on:click=move |_| { actions.close_menu(false); crate::transfer::import_tree(ui, transfers, account.clone(), None); }>
                <Icon icon=icondata::LuFolderTree />"Import .eml folder tree…"
            </button>
        }
    });
    let changes = menu.mailbox.map(|mailbox| {
        let fixed = fixed_reason(&mailbox);
        let (rename, delete) = (mailbox.clone(), mailbox);
        view! {
            <button role="menuitem" disabled=fixed.is_some() title=fixed on:click=move |_| open(FolderDialog::Rename(rename.clone()))>
                <Icon icon=icondata::LuPencil />"Rename or move…"
            </button>
            <hr class="menu-separator" />
            <button role="menuitem" class="danger-text" disabled=fixed.is_some() title=fixed on:click=move |_| open(FolderDialog::Delete(delete.clone()))>
                <Icon icon=icondata::LuTrash2 />"Delete folder…"
            </button>
        }
    });
    view! {
        <div
            class="context-menu"
            role="menu"
            aria-label="Folder actions"
            style=style
            node_ref=node
            on:keydown=move |event| if menu_key(&event) { actions.close_menu(true) }
            // The context menu key pressed in the menu: no second (native) menu over it.
            on:contextmenu=move |event| event.prevent_default()
        >
            <button role="menuitem" on:click=move |_| open(create.clone())>
                <Icon icon=icondata::LuFolderPlus />{create_label}
            </button>
            {run_rules}
            {mark_read}
            {transfer_items}
            {account_tree_import}
            {changes}
        </div>
    }
    .into_any()
}

/// Marks every message of `mailbox` read, also those the list has not loaded: its unread
/// count and the rows shown change at once, the store and the server follow (offline too).
fn mark_all_read(ui: Ui, mailbox: &MailboxSummary) {
    let (id, account) = (mailbox.id, mailbox.account.clone());
    ui.mailboxes.update(|all| {
        if let Some(found) = all
            .get_mut(&account)
            .and_then(|mailboxes| mailboxes.iter_mut().find(|known| known.id == id))
        {
            found.unread_count = 0;
        }
    });
    let listed = ui.query.with_untracked(|query| query.trim().is_empty())
        && ui
            .mailbox
            .with_untracked(|open| open.as_ref().is_some_and(|open| open.id == id));
    if listed {
        ui.list().update(|list| {
            for row in list.rows.values_mut() {
                if !row.flags.iter().any(|flag| flag == triage::SEEN) {
                    row.flags.push(triage::SEEN.to_owned());
                }
            }
        });
    }
    leptos::task::spawn_local(async move {
        if let Some(count) = ui.report(api::mark_mailbox_read(id).await) {
            ui.notify(
                crate::state::NoticeKind::Success,
                triage::flag_text(triage::SEEN, true, count),
            );
        }
        // The counts as stored, also after a failure.
        ui.changed_locally(account);
    });
}

/// Moves a menu opened near the window's right or bottom edge back inside the window.
pub(crate) fn keep_in_window(menu: &HtmlElement) {
    const MARGIN: f64 = 8.0;
    let Some(window) = web_sys::window() else {
        return;
    };
    let size = |value: Result<JsValue, JsValue>| value.ok().and_then(|value| value.as_f64());
    let (Some(width), Some(height)) = (size(window.inner_width()), size(window.inner_height()))
    else {
        return;
    };
    let rect = menu.get_bounding_client_rect();
    let top = rect.top().min(height - rect.height() - MARGIN).max(MARGIN);
    let left = rect.left().min(width - rect.width() - MARGIN).max(MARGIN);
    let _ = menu.set_attribute("style", &format!("left: {left}px; top: {top}px"));
}

/// The enabled entries of a menu, in order.
fn entries(menu: &HtmlElement) -> Vec<HtmlElement> {
    let Ok(found) = menu.query_selector_all("[role=menuitem]:not(:disabled)") else {
        return Vec::new();
    };
    (0..found.length())
        .filter_map(|index| found.item(index)?.dyn_into().ok())
        .collect()
}

/// Where an arrow key moves from the entry at `current` (None: none focused) among `count`
/// entries, wrapping around.
fn step(current: Option<usize>, count: usize, forward: bool) -> usize {
    match (current, forward) {
        (Some(index), true) => (index + 1) % count,
        (Some(index), false) => (index + count - 1) % count,
        (None, true) => 0,
        (None, false) => count - 1,
    }
}

/// Keys in an open menu: arrows, Home and End move between the entries; Enter presses the
/// focused entry (a button). No key reaches the shortcuts behind the menu. True for Escape and
/// Tab: the caller closes the menu and gives the focus back to where it was opened from.
pub(crate) fn menu_key(event: &KeyboardEvent) -> bool {
    event.stop_propagation();
    let Some(menu) = current_element(event.current_target()) else {
        return false;
    };
    let entries = entries(&menu);
    if entries.is_empty() {
        return false;
    }
    let focused = event.target().map(JsValue::from);
    let current = entries
        .iter()
        .position(|entry| focused.as_ref() == Some(JsValue::from(entry.clone())).as_ref());
    let target = match event.key().as_str() {
        "ArrowDown" => step(current, entries.len(), true),
        "ArrowUp" => step(current, entries.len(), false),
        "Home" => 0,
        "End" => entries.len() - 1,
        "Escape" | "Tab" => {
            event.prevent_default();
            return true;
        }
        _ => return false,
    };
    event.prevent_default();
    let _ = entries[target].focus();
    false
}

/// Focuses the first enabled entry of `menu`.
pub(crate) fn focus_first(menu: &HtmlElement) {
    if let Some(first) = entries(menu).into_iter().next() {
        let _ = first.focus();
    }
}

#[component]
fn FolderDialogs() -> impl IntoView {
    let actions = expect_context::<FolderActions>();
    let close = move || actions.dialog.set(None);
    let open = Signal::derive(move || actions.dialog.with(Option::is_some));
    view! {
        <Modal open on_close=close>
            {move || match actions.dialog.get() {
                Some(FolderDialog::Delete(mailbox)) => view! { <DeleteFolder mailbox /> }.into_any(),
                Some(dialog) => view! { <FolderForm dialog /> }.into_any(),
                None => ().into_any(),
            }}
        </Modal>
    }
}

/// Runs a folder change; on success closes the dialog and reloads the account's folders, else
/// shows the error in the dialog.
fn run_change(
    ui: Ui,
    account: String,
    error: RwSignal<Option<String>>,
    change: impl std::future::Future<Output = Result<(), String>> + 'static,
) {
    let actions = expect_context::<FolderActions>();
    leptos::task::spawn_local(async move {
        match change.await {
            Ok(()) => {
                actions.dialog.set(None);
                ui.load_mailboxes(&account, false).await;
            }
            Err(message) => error.set(Some(message)),
        }
    });
}

/// Create or rename: the name and the folder it is in.
#[component]
fn FolderForm(dialog: FolderDialog) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let actions = expect_context::<FolderActions>();
    let (account, renaming, parent) = match &dialog {
        FolderDialog::Create { account, parent } => (account.clone(), None, *parent),
        FolderDialog::Rename(mailbox) => {
            let parent = ui.mailboxes.with_untracked(|all| {
                all.get(&mailbox.account)
                    .and_then(|mailboxes| parent_of(mailbox, mailboxes))
            });
            (mailbox.account.clone(), Some(mailbox.clone()), parent)
        }
        FolderDialog::Delete(_) => return ().into_any(),
    };
    let choices = ui.mailboxes.with_untracked(|all| {
        parent_choices(
            all.get(&account).map_or(&[], Vec::as_slice),
            renaming.as_ref(),
        )
    });
    let name = RwSignal::new(renaming.as_ref().map_or_default(leaf));
    let parent = RwSignal::new(parent);
    let error = RwSignal::new(None::<String>);
    let title = if renaming.is_some() {
        "Rename folder"
    } else {
        "New folder"
    };
    let action = if renaming.is_some() { "Save" } else { "Create" };
    let target = renaming.as_ref().map(|mailbox| mailbox.id);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let (typed, into) = (name.get_untracked(), parent.get_untracked());
        let account = account.clone();
        let change = {
            let account = account.clone();
            async move {
                match target {
                    Some(mailbox) => api::rename_mailbox(mailbox, into, &typed).await,
                    None => api::create_mailbox(&account, into, &typed).await.map(drop),
                }
            }
        };
        run_change(ui, account, error, change);
    };
    let on_parent = move |event| {
        parent.set(event_target_value(&event).parse::<i64>().ok());
    };
    let options = choices
        .into_iter()
        .map(|mailbox| {
            let selected = parent.get_untracked() == Some(mailbox.id);
            view! { <option value=mailbox.id.to_string() selected=selected>{mailbox.display_name}</option> }
        })
        .collect_view();
    view! {
        <form class="dialog-body form" on:submit=submit>
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuFolderPen /></div>
                <div>
                    <h3>{title}</h3>
                    <p>"Changes reach the server with the next sync; offline they wait."</p>
                </div>
            </div>
            <label>"Name" <input required autofocus placeholder="Projects" bind:value=name /></label>
            <label>
                "Inside"
                <select on:change=on_parent>
                    <option value="" selected=parent.get_untracked().is_none()>"(top level)"</option>
                    {options}
                </select>
            </label>
            {move || error.get().map(|message| view! {
                <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{message}</p>
            })}
            <div class="dialog-actions">
                <button type="button" on:click=move |_| actions.dialog.set(None)>"Cancel"</button>
                <button type="submit" class="primary">{action}</button>
            </div>
        </form>
    }
    .into_any()
}

/// What deleting `mailbox` does, among the account's `mailboxes`: the folders inside it go too,
/// and the messages of all of them are moved to Trash first.
fn delete_text(mailbox: &MailboxSummary, mailboxes: &[MailboxSummary]) -> String {
    let inside: Vec<&MailboxSummary> = mailboxes
        .iter()
        .filter(|candidate| candidate.id != mailbox.id && is_within(candidate, mailbox))
        .collect();
    let messages =
        mailbox.message_count + inside.iter().map(|inner| inner.message_count).sum::<u64>();
    if inside.is_empty() {
        return match messages {
            0 => "The folder is empty.".to_owned(),
            1 => "Its message is moved to Trash first.".to_owned(),
            count => format!("Its {count} messages are moved to Trash first."),
        };
    }
    let folders = match inside.len() {
        1 => "It has 1 folder inside, which is deleted too.".to_owned(),
        count => format!("It has {count} folders inside, which are deleted too."),
    };
    let mail = match messages {
        0 => "They are all empty.".to_owned(),
        1 => "Their 1 message is moved to Trash first.".to_owned(),
        count => format!("Their {count} messages are moved to Trash first."),
    };
    format!("{folders} {mail}")
}

#[component]
fn DeleteFolder(mailbox: MailboxSummary) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let actions = expect_context::<FolderActions>();
    let error = RwSignal::new(None::<String>);
    let text = ui.mailboxes.with_untracked(|all| {
        delete_text(
            &mailbox,
            all.get(&mailbox.account).map_or(&[], Vec::as_slice),
        )
    });
    let (id, account) = (mailbox.id, mailbox.account.clone());
    let confirm = move |_| {
        run_change(ui, account.clone(), error, async move {
            api::delete_mailbox(id).await
        });
    };
    view! {
        <div class="dialog-body">
            <div class="dialog-header">
                <div class="dialog-icon warning"><Icon icon=icondata::LuTrash2 /></div>
                <div>
                    <h3>{format!("Delete “{}”?", mailbox.display_name)}</h3>
                    <p>{text}</p>
                </div>
            </div>
            {move || error.get().map(|message| view! {
                <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{message}</p>
            })}
            <div class="dialog-actions">
                <button type="button" autofocus on:click=move |_| actions.dialog.set(None)>"Cancel"</button>
                <button type="button" class="danger-button" on:click=confirm>"Delete folder"</button>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(id: i64, name: &str, special_use: Option<&str>) -> MailboxSummary {
        MailboxSummary {
            id,
            account: "work".to_owned(),
            name: name.to_owned(),
            display_name: name.to_owned(),
            delimiter: Some("/".to_owned()),
            special_use: special_use.map(str::to_owned),
            message_count: 0,
            unread_count: 0,
            synced: true,
        }
    }

    #[test]
    fn special_folders_are_fixed_and_a_folder_cannot_go_into_itself() {
        let all = [
            mailbox(1, "INBOX", None),
            mailbox(2, "Trash", Some("\\Trash")),
            mailbox(3, "Projects", None),
            mailbox(4, "Projects/Q3", None),
            mailbox(5, "ProjectsOld", None),
        ];
        assert!(fixed_reason(&all[0]).is_some());
        assert!(fixed_reason(&all[1]).is_some());
        assert_eq!(fixed_reason(&all[2]), None);
        let ids = |choices: Vec<MailboxSummary>| choices.iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(parent_choices(&all, Some(&all[2]))), [1, 2, 5]);
        assert_eq!(ids(parent_choices(&all, None)), [1, 2, 3, 4, 5]);
        assert_eq!(parent_of(&all[3], &all), Some(3));
        assert_eq!(parent_of(&all[2], &all), None);
        assert_eq!(leaf(&all[3]), "Q3");
    }

    #[test]
    fn the_delete_text_counts_the_folders_inside_and_all_their_messages() {
        let with_count = |id, name: &str, count| MailboxSummary {
            message_count: count,
            ..mailbox(id, name, None)
        };
        let all = [
            with_count(1, "Projects", 2),
            with_count(2, "Projects/Q3", 3),
            with_count(3, "Projects/Q3/Old", 0),
            with_count(4, "ProjectsOld", 7),
            with_count(5, "Lists", 1),
            with_count(6, "Empty", 0),
        ];
        assert_eq!(
            delete_text(&all[0], &all),
            "It has 2 folders inside, which are deleted too. \
             Their 5 messages are moved to Trash first."
        );
        assert_eq!(
            delete_text(&all[1], &all),
            "It has 1 folder inside, which is deleted too. \
             Their 3 messages are moved to Trash first."
        );
        assert_eq!(delete_text(&all[2], &all), "The folder is empty.");
        assert_eq!(
            delete_text(&all[4], &all),
            "Its message is moved to Trash first."
        );
        assert_eq!(delete_text(&all[5], &all), "The folder is empty.");
    }

    #[test]
    fn a_second_request_does_not_replace_the_open_menu() {
        let actions = FolderActions::new();
        let menu = |x: f64| Menu {
            x,
            y: 0.0,
            account: "work".to_owned(),
            mailbox: None,
        };
        actions.show(menu(24.0), None);
        actions.show(menu(0.0), None);
        assert_eq!(actions.menu.get_untracked(), Some(menu(24.0)));
        actions.close_menu(false);
        actions.show(menu(0.0), None);
        assert_eq!(actions.menu.get_untracked(), Some(menu(0.0)));
    }

    #[test]
    fn arrows_wrap_around_the_menu_entries() {
        assert_eq!(step(Some(0), 3, true), 1);
        assert_eq!(step(Some(2), 3, true), 0);
        assert_eq!(step(Some(0), 3, false), 2);
        assert_eq!(step(None, 3, true), 0);
        assert_eq!(step(None, 3, false), 2);
    }
}
