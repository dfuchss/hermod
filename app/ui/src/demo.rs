//! Demo mode (`HERMOD_DEMO=1` in a build with the backend's `demo` feature): once the demo
//! mailboxes are synced, opens the view named by `HERMOD_DEMO_VIEW`, for reproducible
//! screenshots. Does nothing in the real app.

use crate::api;
use crate::state::Ui;
use gloo_timers::future::TimeoutFuture;
use hermod_protocol::ComposeDraft;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

/// How often and how long to wait for the first sync.
const SYNC_POLLS: u32 = 50;
const POLL_MILLISECONDS: u32 = 100;

/// Opens the demo view, if the backend runs the demo.
pub(crate) async fn open_view(ui: Ui) {
    let Ok(Some(view)) = api::demo_view().await else {
        return;
    };
    match view.as_str() {
        "compose" => {
            wait_for_messages(ui).await;
            ui.compose_new();
            ui.compose.update(|draft| {
                if let Some(draft) = draft {
                    *draft = ComposeDraft {
                        to: "Mara Lindqvist <mara@larkspur.example>".to_owned(),
                        subject: "Re: Atlas: revised floor plan for the north wing".to_owned(),
                        body_markdown: COMPOSE_TEXT.to_owned(),
                        ..draft.clone()
                    };
                }
            });
        }
        "add-account" => ui.adding_account.set(true),
        "outbox" => {
            wait_for_messages(ui).await;
            select_first(ui).await;
            let Some(account) = ui.accounts.with_untracked(|accounts| {
                accounts
                    .iter()
                    .find(|account| account.sender.is_some())
                    .map(|account| account.id.clone())
            }) else {
                return;
            };
            let draft = ComposeDraft {
                account,
                to: "Tobias Okafor <t.okafor@larkspur.example>".to_owned(),
                subject: "Fire escape widths for the north wing".to_owned(),
                body_markdown: COMPOSE_TEXT.to_owned(),
                ..ComposeDraft::default()
            };
            ui.report(api::send_message(&draft).await);
        }
        "html" => {
            wait_for_messages(ui).await;
            open_mailbox(ui, "Personal");
            select_first(ui).await;
            TimeoutFuture::new(400).await;
            click("button[data-view=\"html\"]");
        }
        "inbox" | "reader" => {
            wait_for_messages(ui).await;
            select_first(ui).await;
        }
        _ => {}
    }
}

const COMPOSE_TEXT: &str = "Hi Mara,\n\nthanks for revision 4, the stair core works much better \
    two metres east. I checked the fire escape widths against the new layout:\n\n\
    - **North stair:** 1.20 m, fine\n- **East stair:** 1.10 m, needs 10 cm more\n\n\
    I will send Tobias the numbers this afternoon.\n\nBest,\nRobin";

/// Waits until a mailbox with messages is open (the first sync filled the store).
async fn wait_for_messages(ui: Ui) {
    for _ in 0..SYNC_POLLS {
        if ui
            .mailbox
            .with_untracked(|open| open.as_ref().is_some_and(|open| open.message_count > 0))
        {
            return;
        }
        TimeoutFuture::new(POLL_MILLISECONDS).await;
    }
}

fn open_mailbox(ui: Ui, account: &str) {
    let inbox = ui.mailboxes.with_untracked(|all| {
        all.get(account)
            .and_then(|mailboxes| mailboxes.iter().find(|mailbox| mailbox.name == "INBOX"))
            .cloned()
    });
    if let Some(inbox) = inbox {
        ui.open_mailbox(&inbox);
    }
}

/// Selects the first message as the `j` key does.
async fn select_first(ui: Ui) {
    TimeoutFuture::new(600).await;
    if ui.message.with_untracked(Option::is_none) {
        press("j");
    }
}

fn press(key: &str) {
    let init = web_sys::KeyboardEventInit::new();
    init.set_key(key);
    init.set_bubbles(true);
    if let (Some(window), Ok(event)) = (
        web_sys::window(),
        web_sys::KeyboardEvent::new_with_keyboard_event_init_dict("keydown", &init),
    ) {
        let _ = window.dispatch_event(&event);
    }
}

fn click(selector: &str) {
    let button = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector(selector).ok().flatten())
        .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok());
    if let Some(button) = button {
        button.click();
    }
}
