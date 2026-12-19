//! Message windows: one message read by itself, opened by a double-click in the list, Mod+O or
//! "Open in new window". The page shows the same reader as the main window's pane, with its
//! actions; a move or delete closes the window and the main window confirms it (with Undo).
//! What changes the message elsewhere (new flags, that it is gone, that it is back after an
//! undone move or delete) comes through the channel handed over in `message_window_start`: the
//! page may not listen to events.

use crate::api;
use crate::icon::Icon;
use crate::reader::Reader;
use crate::state::{ListData, NoticeKind, OpenMailbox, Ui};
use crate::toasts::{NewToast, ToastAction};
use hermod_protocol::{
    MessageSummary, MessageWindowNotice, MessageWindowStart, WindowAction, WindowContact,
};
use leptos::prelude::*;
use wasm_bindgen::JsValue;

/// Labels of message windows start with this (the backend's `message_window::LABEL_PREFIX`).
const LABEL_PREFIX: &str = "message-";

/// Whether this page is a message window.
pub(crate) fn is_message_window() -> bool {
    crate::tauri::window_label().is_some_and(|label| label.starts_with(LABEL_PREFIX))
}

crate::tauri::commands! {
    fn open_message_window(id: i64) -> ();

    fn set_title(title: &str) -> () = "message_window_title";

    /// Closes this window; `done`, the move or delete it made, is confirmed in the main window.
    fn close(done: Option<&WindowAction>) -> () = "close_message_window";

    /// Opens `contact` in the main window's contacts view and brings that window forward
    /// (this window's address menu: "Add to contacts…", "Edit contact").
    pub(crate) fn contact_in_main(contact: &WindowContact) -> () = "contact_from_window";
}

/// Opens message `id` in a window of its own (a draft: in a compose window), or brings the
/// window that shows it forward.
pub(crate) fn open(ui: Ui, id: i64) {
    leptos::task::spawn_local(async move {
        ui.report(open_message_window(id).await);
    });
}

async fn start(notices: &JsValue) -> Result<MessageWindowStart, String> {
    crate::tauri::call_with_channel("message_window_start", "notices", notices).await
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
        to: message.to.clone(),
        date: message.date.unwrap_or_default(),
        flags: message.flags.clone(),
        size: 0,
        has_attachments: !message.attachments.is_empty(),
        mailbox: None,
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

/// The flags of the window's message changed elsewhere.
fn patch_flags(ui: Ui, flags: Vec<String>) {
    let Some(id) = ui.message.get_untracked() else {
        return;
    };
    ui.list().update(|ListData { rows, .. }| {
        if let Some(row) = rows.get_mut(&id) {
            row.flags = flags;
        }
    });
}

/// Hands the backend the channel for what changes the message elsewhere, learns which message
/// this window shows (and whether it is gone already) and opens it. `gone`: the message is not
/// where the window opened it, as last heard.
fn start_page(ui: Ui, shown: RwSignal<Shown>, gone: RwSignal<bool>) {
    leptos::task::spawn_local(async move {
        // A notice is newer than what the start answered.
        let heard = StoredValue::new(false);
        let notices = crate::tauri::channel_of(move |notice: MessageWindowNotice| {
            heard.set_value(true);
            match notice {
                MessageWindowNotice::Gone => gone.set(true),
                MessageWindowNotice::Flags(flags) => patch_flags(ui, flags),
                MessageWindowNotice::Back(flags) => {
                    patch_flags(ui, flags);
                    gone.set(false);
                }
            }
        });
        let opened = match notices {
            Ok(notices) => start(&notices).await,
            Err(error) => Err(error),
        };
        let prepared = match opened {
            Ok(MessageWindowStart { message, gone: was }) => {
                if was && !heard.get_value() {
                    gone.set(true);
                }
                prepare(ui, message).await.map(|subject| (message, subject))
            }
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
    crate::message_drag::refuse_files();
    let shown = RwSignal::new(Shown::Opening);
    let gone = RwSignal::new(false);
    start_page(ui, shown, gone);
    view! {
        <div class=move || format!("{} message-app", settings.app_class())>
            {move || match (shown.get(), gone.get()) {
                (Shown::Reading, false) => view! { <Reader /> }.into_any(),
                // A move or delete made here closes the window anyway.
                (Shown::Reading | Shown::Failed(_), true) => {
                    view! { <PageState shown=Shown::Gone /> }.into_any()
                }
                (other, _) => view! { <PageState shown=other /> }.into_any(),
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
