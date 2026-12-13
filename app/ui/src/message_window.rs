//! Message windows: one message read by itself, opened by a double-click in the list, Mod+O or
//! "Open in new window". The page shows the same reader as the main window's pane, with its
//! actions; a move or delete closes the window and the main window confirms it (with Undo).
//! What changes the message elsewhere (new flags, or that it is gone) comes through the channel
//! handed over in `message_window_start`: the page may not listen to events.

use crate::api;
use crate::icon::Icon;
use crate::reader::Reader;
use crate::state::{ListData, NoticeKind, OpenMailbox, Ui};
use crate::toasts::{NewToast, ToastAction};
use hermod_protocol::{MessageSummary, MessageWindowNotice, WindowAction};
use leptos::prelude::*;
use serde::Serialize;
use wasm_bindgen::JsValue;

/// Labels of message windows start with this (the backend's `message_window::LABEL_PREFIX`).
const LABEL_PREFIX: &str = "message-";

/// Whether this page is a message window.
pub(crate) fn is_message_window() -> bool {
    crate::tauri::window_label().is_some_and(|label| label.starts_with(LABEL_PREFIX))
}

#[derive(Serialize)]
struct IdArgument {
    id: i64,
}

/// Opens message `id` in a window of its own (a draft: in a compose window), or brings the
/// window that shows it forward.
pub(crate) fn open(ui: Ui, id: i64) {
    leptos::task::spawn_local(async move {
        ui.report(crate::tauri::call::<()>("open_message_window", IdArgument { id }).await);
    });
}

async fn start(notices: &JsValue) -> Result<i64, String> {
    crate::tauri::call_with_channel("message_window_start", "notices", notices).await
}

#[derive(Serialize)]
struct TitleArgument<'a> {
    title: &'a str,
}

async fn set_title(title: &str) -> Result<(), String> {
    crate::tauri::call("message_window_title", TitleArgument { title }).await
}

#[derive(Serialize)]
struct CloseArgument<'a> {
    done: Option<&'a WindowAction>,
}

/// Closes this window; `done`, the move or delete it made, is confirmed in the main window.
async fn close(done: Option<&WindowAction>) -> Result<(), String> {
    crate::tauri::call("close_message_window", CloseArgument { done }).await
}

/// The message of this window was moved or deleted here: the window closes, the main window
/// confirms it. A window that does not close says so and stays.
pub(crate) fn removed(ui: Ui, done: WindowAction) {
    leptos::task::spawn_local(async move {
        if let Err(error) = close(Some(&done)).await {
            ui.toast(NewToast::new(NoticeKind::Success, done.text));
            ui.error(&error);
        }
    });
}

/// In the main window: a message window moved or deleted its message and closed. Confirmed
/// here, with Undo while the action is held, and the list loads again.
pub(crate) fn confirm(ui: Ui, done: WindowAction) {
    let WindowAction {
        text,
        action,
        ids,
        undoable,
    } = done;
    let toast = NewToast::new(NoticeKind::Success, text);
    let window = ui.backend().with_untracked(|backend| backend.undo_window);
    if undoable && !window.is_zero() {
        ui.toast_for(toast.with_action(ToastAction::Undo { action, ids }), window);
    } else {
        ui.toast(toast);
    }
    ui.changed_anywhere();
}

/// The row the window keeps for its message: the reader's actions read and patch the flags
/// there, as in the main window's list.
fn summary_of(message: &hermod_protocol::DisplayMessage) -> MessageSummary {
    MessageSummary {
        id: message.id,
        subject: message.subject.clone(),
        from: message.from.clone(),
        date: message.date.unwrap_or_default(),
        flags: message.flags.clone(),
        size: 0,
        has_attachments: !message.attachments.is_empty(),
    }
}

/// Loads the message's account and mailboxes (for the triage buttons and the move dialog) and
/// the calendars, opens its mailbox as the window's and keeps its row; returns the subject.
async fn prepare(ui: Ui, id: i64) -> Result<String, String> {
    if let Some(accounts) = ui.report(api::list_accounts().await) {
        ui.accounts.set(accounts);
    }
    let message = api::get_message(id).await?;
    // An invitation is answered into one of these.
    ui.load_calendars().await;
    if let Some(mailboxes) = ui.report(api::list_mailboxes(&message.account).await) {
        let open = mailboxes
            .iter()
            .find(|mailbox| mailbox.name == message.mailbox)
            .map(OpenMailbox::of);
        ui.mailboxes.update(|all| {
            all.insert(message.account.clone(), mailboxes);
        });
        ui.mailbox.set(open);
    }
    ui.list().set(ListData {
        order: vec![id],
        rows: std::iter::once((id, summary_of(&message))).collect(),
        revision: 0,
    });
    Ok(message.subject.unwrap_or_else(|| "(no subject)".to_owned()))
}

/// What the page shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shown {
    Opening,
    Reading,
    /// Moved or deleted elsewhere.
    Gone,
    Failed(String),
}

/// Hands the backend the channel for what changes the message elsewhere, learns which message
/// this window shows and opens it.
fn start_page(ui: Ui, shown: RwSignal<Shown>) {
    leptos::task::spawn_local(async move {
        let notices = crate::tauri::channel_of(move |notice: MessageWindowNotice| match notice {
            MessageWindowNotice::Gone => {
                // A move or delete made here closes the window anyway.
                if shown.get_untracked() == Shown::Reading {
                    shown.set(Shown::Gone);
                }
            }
            MessageWindowNotice::Flags(flags) => {
                let Some(id) = ui.message.get_untracked() else {
                    return;
                };
                ui.list().update(|ListData { rows, .. }| {
                    if let Some(row) = rows.get_mut(&id) {
                        row.flags = flags;
                    }
                });
            }
        });
        let opened = match notices {
            Ok(notices) => start(&notices).await,
            Err(error) => Err(error),
        };
        let prepared = match opened {
            Ok(id) => prepare(ui, id).await.map(|subject| (id, subject)),
            Err(error) => Err(error),
        };
        match prepared {
            Ok((id, subject)) => {
                // Not worth an error: the window keeps its first title.
                let _ = set_title(&subject).await;
                ui.message.set(Some(id));
                shown.set(Shown::Reading);
            }
            Err(error) => shown.set(Shown::Failed(crate::errors::readable(&error).text)),
        }
    });
}

/// The page of a message window.
#[component]
pub(crate) fn MessageWindowApp() -> impl IntoView {
    let ui = Ui::new();
    provide_context(ui);
    let settings = crate::settings::Settings::provide();
    crate::printing::Printing::provide();
    crate::tooltip::install();
    crate::shortcuts::handle(ui);
    let shown = RwSignal::new(Shown::Opening);
    start_page(ui, shown);
    view! {
        <div class=move || format!("{} message-app", settings.app_class())>
            {move || match shown.get() {
                Shown::Reading => view! { <Reader /> }.into_any(),
                other => view! { <PageState shown=other /> }.into_any(),
            }}
            <crate::toasts::Toasts />
            <crate::actions::MoveDialog />
            <crate::actions::ConfirmDelete />
            <crate::compose::ComposeOpener />
        </div>
        <crate::printing::PrintView />
    }
}

/// The window without its message: opening, gone or failed.
#[component]
fn PageState(shown: Shown) -> impl IntoView {
    let close_now = move |_| {
        leptos::task::spawn_local(async move {
            let _ = close(None).await;
        });
    };
    match shown {
        Shown::Opening | Shown::Reading => view! {
            <div class="compose-state" aria-busy="true">
                <span class="compose-spinner"></span>
                "Opening…"
            </div>
        }
        .into_any(),
        Shown::Gone => view! {
            <div class="compose-state message-gone" role="alert">
                <Icon icon=icondata::LuMailX />
                <h2>"This message is no longer here"</h2>
                <p>"It was moved or deleted in another window or on the server."</p>
                <button class="primary" autofocus on:click=close_now>"Close"</button>
            </div>
        }
        .into_any(),
        Shown::Failed(message) => view! {
            <div class="compose-state" role="alert">
                <Icon icon=icondata::LuCircleAlert />
                <p>{format!("This message could not be opened: {message}")}</p>
                <button class="primary" on:click=close_now>"Close"</button>
            </div>
        }
        .into_any(),
    }
}
