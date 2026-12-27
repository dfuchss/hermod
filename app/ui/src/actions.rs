//! The action surfaces: the reader toolbar for one message, the bulk bar over the list and the
//! summary in the reader for several, the move dialog and the question before deleting for
//! good. Buttons carry `data-shortcut`, so the keyboard reaches the same behaviour; those that
//! act on the message shown (not on the selection) also `data-message`, so a key pressed while
//! the next message loads does not act on the last one.

use crate::api;
use crate::dialog::Modal;
use crate::icon::Icon;
use crate::keys;
use crate::roles::Role;
use crate::sidebar::mailbox_icon;
use crate::state::{Dialog, ListData, NoticeKind, Ui};
use crate::tree::mailbox_tree;
use crate::triage::{self, Availability, FLAGGED, SEEN, Triage};
use hermod_protocol::ReplyKind;
use leptos::prelude::*;

/// The open message's identity and flags, shared by its actions.
#[derive(Clone, Copy)]
pub(crate) struct OpenMessage {
    pub id: i64,
    pub account: StoredValue<String>,
    /// The mailbox it is in, by server name.
    pub mailbox: StoredValue<String>,
    pub flags: RwSignal<Vec<String>>,
}

impl OpenMessage {
    /// Follows the flags the list has for the message (changed by a shortcut, a bulk action or
    /// an undo).
    pub(crate) fn new(
        ui: Ui,
        id: i64,
        account: String,
        mailbox: String,
        flags: Vec<String>,
    ) -> Self {
        let open = Self {
            id,
            account: StoredValue::new(account),
            mailbox: StoredValue::new(mailbox),
            flags: RwSignal::new(flags),
        };
        Effect::new(move |_| {
            let listed = ui
                .list()
                .with(|ListData { rows, .. }| rows.get(&id).map(|summary| summary.flags.clone()));
            if let Some(mut listed) = listed {
                listed.sort();
                let mut shown = open.flags.get_untracked();
                shown.sort();
                if listed != shown {
                    open.flags.set(listed);
                }
            }
        });
        open
    }

    pub(crate) fn has(self, flag: &str) -> bool {
        self.flags
            .with(|flags| flags.iter().any(|known| known == flag))
    }

    /// What the read button does now.
    fn read_label(self) -> &'static str {
        if self.has(SEEN) {
            "Mark as unread"
        } else {
            "Mark as read"
        }
    }

    /// What the flag button does now.
    fn flag_label(self) -> &'static str {
        if self.has(FLAGGED) {
            "Remove flag"
        } else {
            "Flag"
        }
    }

    /// Sets or clears a flag; with `feedback`, a toast confirms it and offers Undo.
    pub(crate) fn set_flag(self, ui: Ui, flag: &'static str, set: bool, feedback: bool) {
        self.flags.update(|flags| {
            flags.retain(|known| known != flag);
            if set {
                flags.push(flag.to_owned());
            }
        });
        triage::set_flag(ui, vec![self.id], flag, set, feedback);
    }
}

/// The tooltip of Archive or Junk in each [`Availability`].
fn role_tooltip(role: Role, availability: Availability, account: &str, shortcut: &str) -> String {
    match availability {
        Availability::Ready => format!("{}  {shortcut}", role_action(role)),
        Availability::Missing => format!("{account} has no {} mailbox", role.label()),
        Availability::Here => format!("Already in {}", role.label()),
    }
}

fn role_action(role: Role) -> &'static str {
    match role {
        Role::Junk => "Mark as junk",
        _ => "Archive",
    }
}

/// The reader toolbar: answer, triage and mark the open message.
#[component]
pub(crate) fn MessageActions(
    open: OpenMessage,
    print: Callback<()>,
    /// "Create rule from this message…" with this sender and subject.
    #[prop(optional)]
    rule_seed: Option<(Option<String>, Option<String>)>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let in_window = crate::message_window::is_message_window();
    let targets = move || triage::selected_or(ui, Some(open.id));
    let toggle = move |flag: &'static str| open.set_flag(ui, flag, !open.has(flag), true);
    // The name of a button is its label; its hint adds the key (and is read as its description).
    let read_label = move || open.read_label();
    let flag_label = move || open.flag_label();
    view! {
        <div class="reader-toolbar" role="toolbar" aria-label="Message actions">
            <ReplyButtons id=open.id />
            <span class="toolbar-divider"></span>
            <div class="toolbar-group">
                <button
                    class="icon-button"
                    aria-label=read_label
                    data-tooltip=move || format!("{}  U", read_label())
                    data-shortcut="u"
                    data-message=open.id
                    aria-pressed=move || (!open.has(SEEN)).to_string()
                    on:click=move |_| toggle(SEEN)
                >
                    {move || if open.has(SEEN) { view! { <Icon icon=icondata::LuMailOpen /> } } else { view! { <Icon icon=icondata::LuMail /> } }}
                </button>
                <button
                    class="icon-button flag"
                    aria-label=flag_label
                    data-tooltip=move || format!("{}  S", flag_label())
                    data-shortcut="s"
                    data-message=open.id
                    aria-pressed=move || open.has(FLAGGED).to_string()
                    on:click=move |_| toggle(FLAGGED)
                >
                    <Icon icon=icondata::LuFlag />
                </button>
            </div>
            <span class="toolbar-divider"></span>
            <TriageButtons
                account=Signal::derive(move || Some(open.account.get_value()))
                mailbox=Signal::derive(move || Some(open.mailbox.get_value()))
                targets=Callback::new(move |()| targets())
            />
            <span class="spacer"></span>
            // A message window has no rules editor, and is the window of its own already.
            {rule_seed.filter(|_| !in_window).map(|(sender, subject)| view! {
                <crate::rules::CreateRuleButton account=open.account.get_value() sender subject />
            })}
            {(!in_window).then(|| view! { <OpenWindowButton id=open.id /> })}
            <SourceButton id=open.id />
            <SaveButton id=open.id />
            <PrintButton id=open.id print />
        </div>
    }
}

/// Opens the open message in a window of its own (⌘O on macOS, Ctrl+O elsewhere, presses it).
#[component]
fn OpenWindowButton(id: i64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <button
            class="icon-button"
            aria-label="Open in new window"
            data-tooltip=format!("Open in new window  {}", keys::label("Mod+O"))
            aria-keyshortcuts="Meta+O Control+O"
            data-shortcut="open-window"
            data-message=id
            on:click=move |_| crate::message_window::open(ui, id)
        >
            <Icon icon=icondata::LuAppWindow />
        </button>
    }
}

/// Saves the open message as an `.eml` file, as it is stored.
#[component]
fn SaveButton(id: i64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let save = move |_| {
        let subject = ui
            .list()
            .with_untracked(|list| list.rows.get(&id).and_then(|row| row.subject.clone()))
            .unwrap_or_default();
        crate::transfer::save_message(ui, id, subject);
    };
    view! {
        <button class="icon-button" aria-label="Save as .eml" data-tooltip="Save as .eml" on:click=save>
            <Icon icon=icondata::LuDownload />
        </button>
    }
}

/// Shows the open message as stored (headers and body) in a dialog, with Copy.
#[component]
fn SourceButton(id: i64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let shown = RwSignal::new(false);
    let source = RwSignal::new(None::<hermod_protocol::MessageSource>);
    let show = move |_| {
        source.set(None);
        shown.set(true);
        leptos::task::spawn_local(async move {
            match crate::transfer::message_source(id).await {
                Ok(text) => source.set(Some(text)),
                Err(error) => {
                    shown.set(false);
                    ui.report::<()>(Err(error));
                }
            }
        });
    };
    let copy = move |_| {
        let Some(text) = source.get_untracked().map(|source| source.text) else {
            return;
        };
        let Some(clipboard) = web_sys::window().map(|window| window.navigator().clipboard()) else {
            return;
        };
        let promise = clipboard.write_text(&text);
        leptos::task::spawn_local(async move {
            match wasm_bindgen_futures::JsFuture::from(promise).await {
                Ok(_) => ui.notify(NoticeKind::Success, "Source copied"),
                Err(_) => ui.notify(
                    NoticeKind::Info,
                    "The source could not be copied: the system did not allow it.",
                ),
            }
        });
    };
    view! {
        <button class="icon-button" aria-label="View source" data-tooltip="View source" on:click=show>
            <Icon icon=icondata::LuFileCode />
        </button>
        <Modal open=shown on_close=move || shown.set(false) class="source-dialog">
            <div class="dialog-body">
                <div class="dialog-header">
                    <div class="dialog-icon"><Icon icon=icondata::LuFileCode /></div>
                    <div>
                        <h3>"Message source"</h3>
                        <p>"The message as stored: headers and body."</p>
                    </div>
                </div>
                <pre class="source-view" tabindex="0" aria-label="Message source">
                    {move || source.get().map_or_else(|| "Loading…".to_owned(), |source| source.text)}
                </pre>
                {move || source.get().and_then(|source| {
                    let note = if source.partial {
                        "Only the start of this message is stored here (it is large or not downloaded); the source is incomplete."
                    } else if source.cut {
                        "Showing the first 2 MiB; save as .eml for the whole message."
                    } else {
                        return None;
                    };
                    Some(view! { <p class="hint">{note}</p> })
                })}
                <div class="dialog-actions">
                    <button type="button" disabled=move || source.with(Option::is_none) on:click=copy>"Copy"</button>
                    <button type="button" class="primary" autofocus on:click=move |_| shown.set(false)>"Close"</button>
                </div>
            </div>
        </Modal>
    }
}

/// Prints the open message (⌘P on macOS, Ctrl+P elsewhere, press it).
#[component]
fn PrintButton(id: i64, print: Callback<()>) -> impl IntoView {
    view! {
        <button
            class="icon-button"
            aria-label="Print"
            data-tooltip=format!("Print  {}", keys::label("Mod+P"))
            aria-keyshortcuts="Meta+P Control+P"
            data-shortcut="print"
            data-message=id
            on:click=move |_| print.run(())
        >
            <Icon icon=icondata::LuPrinter />
        </button>
    }
}

/// Reply, reply all and forward.
#[component]
fn ReplyButtons(id: i64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let reply = move |kind: ReplyKind| {
        leptos::task::spawn_local(async move {
            if let Some(draft) = ui.report(api::reply_draft(id, kind).await) {
                ui.compose.set(Some(draft));
            }
        });
    };
    view! {
        <div class="toolbar-group">
            <button class="icon-button" aria-label="Reply" data-tooltip="Reply  R" data-shortcut="r" data-message=id on:click=move |_| reply(ReplyKind::Reply)>
                <Icon icon=icondata::LuReply />
            </button>
            <button class="icon-button" aria-label="Reply all" data-tooltip=format!("Reply all  {}", keys::label("Shift+R")) data-shortcut="R" data-message=id on:click=move |_| reply(ReplyKind::ReplyAll)>
                <Icon icon=icondata::LuReplyAll />
            </button>
            <button class="icon-button" aria-label="Forward" data-tooltip="Forward  F" data-shortcut="f" data-message=id on:click=move |_| reply(ReplyKind::Forward)>
                <Icon icon=icondata::LuForward />
            </button>
        </div>
    }
}

/// Archive, Junk (or Not junk in Junk), Move and Delete for `targets`, mail of `account` in
/// `mailbox` (both unknown in a search); `mixed`: of several accounts, which cannot be moved
/// together.
#[component]
fn TriageButtons(
    account: Signal<Option<String>>,
    mailbox: Signal<Option<String>>,
    #[prop(optional)] mixed: Signal<bool>,
    targets: Callback<(), Vec<i64>>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let available = move |role: Role| {
        triage::availability(ui, account.get().as_deref(), mailbox.get().as_deref(), role)
    };
    let archive = move || available(Role::Archive);
    let junk = move || available(Role::Junk);
    let in_junk = move || junk() == Availability::Here;
    let tooltip = move |role: Role, shortcut: &str| {
        role_tooltip(
            role,
            available(role),
            &account.get().unwrap_or_default(),
            shortcut,
        )
    };
    let act = move |action: Triage| triage::request(ui, action, targets.run(()));
    view! {
        <div class="toolbar-group">
            <button
                class="icon-button"
                aria-label="Archive"
                data-tooltip=move || tooltip(Role::Archive, "E")
                data-shortcut="e"
                disabled=move || archive() != Availability::Ready
                on:click=move |_| act(Triage::Archive)
            >
                <Icon icon=icondata::LuArchive />
            </button>
            <button
                class="icon-button"
                aria-label="Move to mailbox"
                data-tooltip=move || if mixed.get() { triage::MIXED_ACCOUNTS } else { "Move to…  V" }
                data-shortcut="v"
                disabled=move || mixed.get()
                on:click=move |_| triage::request_move(ui, targets.run(()), account.get_untracked(), mailbox.get_untracked())
            >
                <Icon icon=icondata::LuFolderInput />
            </button>
            <button
                class="icon-button"
                aria-label=move || if in_junk() { "Not junk" } else { "Mark as junk" }
                data-tooltip=move || if in_junk() { "Not junk: back to Inbox  !".to_owned() } else { tooltip(Role::Junk, "!") }
                data-shortcut="!"
                disabled=move || junk() == Availability::Missing
                on:click=move |_| act(if in_junk() { Triage::NotJunk } else { Triage::Junk })
            >
                {move || if in_junk() { view! { <Icon icon=icondata::LuShieldCheck /> } } else { view! { <Icon icon=icondata::LuShieldAlert /> } }}
            </button>
        </div>
        <span class="toolbar-divider"></span>
        <div class="toolbar-group">
            <button
                class="icon-button danger"
                aria-label="Delete"
                data-tooltip=format!("Delete  {}", keys::label("Delete"))
                data-shortcut="Delete"
                on:click=move |_| act(Triage::Delete)
            >
                <Icon icon=icondata::LuTrash2 />
            </button>
        </div>
    }
}

/// Where the selected messages are, for the bulk actions.
fn selected_place(ui: Ui) -> Memo<triage::Place> {
    Memo::new(move |_| {
        let ids = ui.selection().with(|selection| {
            ui.list()
                .with(|ListData { order, .. }| selection.in_order(order))
        });
        triage::place_of(ui, &ids)
    })
}

/// Over the list while several messages are selected: the count and the bulk actions.
#[component]
pub(crate) fn BulkBar() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let count = move || ui.selection().with(crate::selection::Selection::len);
    let place = selected_place(ui);
    let targets = Callback::new(move |()| triage::selected_or(ui, None));
    view! {
        <Show when=move || { count() > 1 }>
            <div class="bulk-bar" role="toolbar" aria-label="Actions for the selected messages">
                <button
                    class="icon-button"
                    aria-label="Clear the selection"
                    data-tooltip="Clear the selection  Esc"
                    on:click=move |_| {
                        crate::message_list::clear_selection(ui);
                    }
                >
                    <Icon icon=icondata::LuX />
                </button>
                <span class="bulk-count tabular" aria-live="polite">{move || format!("{} selected", count())}</span>
                <span class="bulk-spacer"></span>
                <div class="toolbar-group">
                    <button class="icon-button" aria-label="Mark as read or unread" data-tooltip="Read / unread  U" data-shortcut="u"
                        on:click=move |_| triage::toggle_read(ui, targets.run(()))>
                        <Icon icon=icondata::LuMailOpen />
                    </button>
                    <button class="icon-button flag" aria-label="Flag" data-tooltip="Flag  S" data-shortcut="s"
                        on:click=move |_| triage::toggle_flag(ui, targets.run(()))>
                        <Icon icon=icondata::LuFlag />
                    </button>
                </div>
                <span class="toolbar-divider"></span>
                <TriageButtons
                    account=Signal::derive(move || place.with(|place| place.account.clone()))
                    mailbox=Signal::derive(move || place.with(|place| place.mailbox.clone()))
                    mixed=Signal::derive(move || place.with(|place| place.mixed))
                    targets
                />
            </div>
        </Show>
    }
}

/// The reader while several messages are selected: how many, which, and what to do.
#[component]
pub(crate) fn BulkSummary() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let count = move || ui.selection().with(crate::selection::Selection::len);
    let shown = move || {
        let ids = triage::selected_or(ui, None);
        ui.list().with(|ListData { rows, .. }| {
            ids.iter()
                .take(5)
                .filter_map(|id| rows.get(id))
                .map(|summary| {
                    let from = summary
                        .from
                        .as_deref()
                        .map_or_else(|| "(unknown sender)".to_owned(), crate::format::sender_name);
                    let subject = summary
                        .subject
                        .clone()
                        .unwrap_or_else(|| "(no subject)".to_owned());
                    view! {
                        <li class="bulk-card">
                            <span class="sender ellipsis">{from}</span>
                            <span class="subject ellipsis">{subject}</span>
                        </li>
                    }
                })
                .collect_view()
        })
    };
    let targets = move || triage::selected_or(ui, None);
    let place = selected_place(ui);
    let mixed = move || place.with(|place| place.mixed);
    view! {
        <div class="empty-state bulk-summary">
            <ul class="bulk-stack" aria-label="Selected messages">{shown}</ul>
            <h2 class="tabular">{move || format!("{} messages selected", count())}</h2>
            <p>"Actions apply to all of them, and one Undo takes them back."</p>
            <div class="bulk-summary-actions">
                <button on:click=move |_| triage::request(ui, Triage::Archive, targets())>
                    <Icon icon=icondata::LuArchive />"Archive"
                </button>
                <button
                    disabled=mixed
                    data-tooltip=move || mixed().then_some(triage::MIXED_ACCOUNTS)
                    on:click=move |_| {
                        let place = place.get_untracked();
                        triage::request_move(ui, targets(), place.account, place.mailbox);
                    }
                >
                    <Icon icon=icondata::LuFolderInput />"Move…"
                </button>
                <button class="danger-text" on:click=move |_| triage::request(ui, Triage::Delete, targets())>
                    <Icon icon=icondata::LuTrash2 />"Delete"
                </button>
            </div>
            <p class="bulk-hint"><kbd>"Esc"</kbd>" clears · "<kbd>{keys::label("Shift+J")}</kbd><kbd>{keys::label("Shift+K")}</kbd>" extend"</p>
        </div>
    }
}

/// The mailboxes to move the messages of the move request to: those of their account, or of
/// every account in a search.
#[component]
pub(crate) fn MoveDialog() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let close = move || ui.close_dialog(|dialog| matches!(dialog, Dialog::Move(_)));
    let open = move || {
        ui.dialog()
            .with(|dialog| matches!(dialog, Some(Dialog::Move(_))))
    };
    view! {
        <Modal open=Signal::derive(open) on_close=close>
            <MoveChoices />
        </Modal>
    }
}

#[component]
fn MoveChoices() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let Some(Dialog::Move(request)) = ui.dialog().get_untracked() else {
        return ().into_any();
    };
    let count = request.ids.len();
    let ids = StoredValue::new(request.ids);
    let accounts: Vec<String> = request.account.clone().map_or_else(
        || {
            ui.accounts.with_untracked(|accounts| {
                accounts.iter().map(|account| account.id.clone()).collect()
            })
        },
        |account| vec![account],
    );
    let several = accounts.len() > 1;
    let from = request.from;
    let move_to = move |mailbox: i64| {
        ui.dialog().set(None);
        triage::request(ui, Triage::Move(mailbox), ids.get_value());
    };
    let sections = accounts
        .into_iter()
        .map(|account| {
            let entries = ui.mailboxes.with_untracked(|all| {
                all.get(&account)
                    .map_or_default(|mailboxes| mailbox_tree(mailboxes))
                    .into_iter()
                    .filter_map(|entry| {
                        let mailbox = entry.mailbox?;
                        (from.as_deref() != Some(mailbox.name.as_str()) || several).then(|| {
                            let icon = mailbox_icon(&mailbox);
                            let id = mailbox.id;
                            let indent = format!("--depth: {}", entry.depth);
                            view! {
                                <li>
                                    <button class="entry" style=indent on:click=move |_| move_to(id)>
                                        <Icon icon />
                                        <span class="label ellipsis">{entry.label}</span>
                                    </button>
                                </li>
                            }
                        })
                    })
                    .collect_view()
            });
            view! {
                {several.then(|| view! { <li class="move-account" role="presentation">{account.clone()}</li> })}
                {entries}
            }
        })
        .collect_view();
    let title = if count == 1 {
        "Move message".to_owned()
    } else {
        format!("Move {count} messages")
    };
    let hint = if several {
        "Choose a mailbox in the messages' account.".to_owned()
    } else {
        format!(
            "Choose a mailbox in {}.",
            request.account.unwrap_or_default()
        )
    };
    view! {
        <div class="dialog-body">
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuFolderInput /></div>
                <div>
                    <h3>{title}</h3>
                    <p>{hint}</p>
                </div>
            </div>
            <ul class="move-list">{sections}</ul>
            <div class="dialog-actions">
                <button type="button" on:click=move |_| ui.dialog().set(None)>"Cancel"</button>
            </div>
        </div>
    }
    .into_any()
}

/// Asks before deleting for good what cannot be undone (local mail of a POP3 account in its
/// Trash, or any Trash with the undo window off), wherever the list found it.
#[component]
pub(crate) fn ConfirmDelete() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let close = move || ui.close_dialog(|dialog| matches!(dialog, Dialog::ConfirmDelete(..)));
    let count = move || {
        ui.dialog().with(|dialog| match dialog {
            Some(Dialog::ConfirmDelete(ids, _)) => ids.len(),
            _ => 0,
        })
    };
    let confirm = move |_| {
        if let Some(Dialog::ConfirmDelete(ids, outcome)) = ui.dialog().get_untracked() {
            ui.dialog().set(None);
            triage::run(ui, Triage::Delete, ids, outcome);
        }
    };
    view! {
        <Modal open=Signal::derive(move || count() > 0) on_close=close>
            <div class="dialog-body">
                <div class="dialog-header">
                    <div class="dialog-icon warning"><Icon icon=icondata::LuTrash2 /></div>
                    <div>
                        <h3>{move || if count() == 1 { "Delete this message for good?".to_owned() } else { format!("Delete {} messages for good?", count()) }}</h3>
                        <p>"Mail that is in Trash already is removed for good when deleted again; this cannot be undone."</p>
                    </div>
                </div>
                <div class="dialog-actions">
                    <button type="button" autofocus on:click=move |_| close()>"Cancel"</button>
                    <button type="button" class="danger-button" on:click=confirm>"Delete for good"</button>
                </div>
            </div>
        </Modal>
    }
}
