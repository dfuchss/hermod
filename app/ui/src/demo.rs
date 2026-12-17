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
        "compose" => compose_reply(ui).await,
        "add-account" | "add-pop3" | "discover" | "discover-warning" | "discover-oauth" => {
            open_add_account(ui, &view).await;
        }
        "pop3" => open_pop3_inbox(ui).await,
        "signed" | "unverified" | "tampered" | "encrypted" | "locked" => {
            open_subject(ui, security_example(&view)).await;
        }
        "compose-encrypted" | "key-changed" => compose_encrypted(ui).await,
        "outbox" => send_refused(ui).await,
        "calendar" | "list" | "week" | "month" => open_calendar(ui, &view).await,
        "invitation" => open_subject(ui, "Invitation: Atlas").await,
        "html" => open_html(ui).await,
        "inbox" | "reader" => {
            wait_for_messages(ui).await;
            select_first(ui).await;
        }
        "bulk" | "undo" | "shortcuts" | "settings" | "rules" | "search" => {
            open_settings_or_search(ui, &view).await;
        }
        _ => {}
    }
}

/// Opens the settings view (`settings`), or searches unread mail with filter chips
/// (`search`); the other views are triage views.
async fn open_settings_or_search(ui: Ui, view: &str) {
    if !matches!(view, "settings" | "rules" | "search") {
        open_triage_view(ui, view).await;
        return;
    }
    wait_for_messages(ui).await;
    if view == "search" {
        ui.query.set("is:unread after:2020-01-01".to_owned());
    } else if let Some(settings) = crate::settings::Settings::current() {
        settings.rules_first.set(view == "rules");
        ui.show(crate::state::Screen::Settings);
    }
}

/// Sends a message the demo's SMTP server refuses, so the outbox shows it.
async fn send_refused(ui: Ui) {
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

const COMPOSE_TEXT: &str = "Hi Mara,\n\nthanks for revision 4, the stair core works much better \
    two metres east. I checked the fire escape widths against the new layout:\n\n\
    - **North stair:** 1.20 m, fine\n- **East stair:** 1.10 m, needs 10 cm more\n\n\
    I will send Tobias the numbers this afternoon.\n\nBest,\nRobin";

/// Opens an encrypted draft to recipients with every key state; for `key-changed`, the
/// compose window opens the dialog for the changed key ([`in_compose_window`]).
async fn compose_encrypted(ui: Ui) {
    wait_for_messages(ui).await;
    ui.compose_new();
    ui.compose.update(|draft| {
        if let Some(draft) = draft {
            *draft = ComposeDraft {
                to: "Mara Lindqvist <mara@larkspur.example>, Tobias Okafor <tobias@larkspur.example>"
                    .to_owned(),
                cc: "Ines Moreau <ines.moreau@ferrowpike.example>".to_owned(),
                bcc: "teo.marsh@ferrowpike.example, sam@harbor.example".to_owned(),
                subject: "Harbor tender: our final figures".to_owned(),
                body_markdown: COMPOSE_TEXT.to_owned(),
                sign: true,
                encrypt: true,
                ..draft.clone()
            };
        }
    });
}

/// In a compose window of the demo: the `key-changed` view opens the review of the changed
/// key.
pub(crate) async fn in_compose_window() {
    if let Ok(Some(view)) = api::demo_view().await
        && view == "key-changed"
    {
        TimeoutFuture::new(1500).await;
        click(".key-row.changed .key-action");
    }
}

/// The subject of the demo message that shows a signature or encryption state.
fn security_example(view: &str) -> &'static str {
    match view {
        "signed" => "Atlas: site meeting moved to Friday",
        "unverified" => "Re: Load calculations for level 3",
        "tampered" => "Scheduled maintenance this Saturday",
        "locked" => "Board: salary bands for next year",
        _ => "Encrypted: tender figures",
    }
}

/// Opens the Work INBOX message whose subject starts with `subject`.
async fn open_subject(ui: Ui, subject: &str) {
    wait_for_messages(ui).await;
    let inbox = ui.mailboxes.with_untracked(|all| {
        all.get("Work")
            .and_then(|mailboxes| mailboxes.iter().find(|mailbox| mailbox.name == "INBOX"))
            .map(|mailbox| mailbox.id)
    });
    let Some(inbox) = inbox else {
        return;
    };
    let Ok(messages) = api::list_messages(inbox, 0, 100).await else {
        return;
    };
    let found = messages.into_iter().find(|message| {
        message
            .subject
            .as_deref()
            .is_some_and(|text| text.starts_with(subject))
    });
    if let Some(message) = found {
        TimeoutFuture::new(400).await;
        ui.message.set(Some(message.id));
        TimeoutFuture::new(600).await;
        click(".security-badges [aria-expanded]");
    }
}

/// The add-account dialog: its address step (`add-account`), the form typed in by hand set
/// to POP3 (`add-pop3`), or a search for settings.
async fn open_add_account(ui: Ui, view: &str) {
    match view {
        "add-account" => ui.adding_account().set(true),
        "add-pop3" => add_pop3(ui).await,
        _ => discover(ui, view).await,
    }
}

/// The add-account dialog's form, typed in by hand, set to POP3.
async fn add_pop3(ui: Ui) {
    ui.adding_account().set(true);
    TimeoutFuture::new(300).await;
    click(".manual-entry");
    TimeoutFuture::new(300).await;
    click("button[data-protocol=\"pop3\"]");
}

/// The add-account dialog searching settings for a demo address (see the backend's
/// `demo_discovery`): found ones, ones on a foreign server, or an `OAuth2`-only provider.
async fn discover(ui: Ui, view: &str) {
    let address = match view {
        "discover-warning" => "robin@hosted.example",
        "discover-oauth" => "robin@oauth.example",
        _ => "robin@fjordmail.example",
    };
    ui.adding_account().set(true);
    TimeoutFuture::new(300).await;
    let input = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector(".email-step input").ok().flatten())
        .and_then(|element| element.dyn_into::<web_sys::HtmlInputElement>().ok());
    if let Some(input) = input {
        input.set_value(address);
        if let Ok(event) = web_sys::Event::new("input") {
            let _ = input.dispatch_event(&event);
        }
    }
    click(".email-step button[type=\"submit\"]");
}

/// The first Personal message in its HTML view.
async fn open_html(ui: Ui) {
    wait_for_messages(ui).await;
    open_mailbox(ui, "Personal");
    select_first(ui).await;
    TimeoutFuture::new(400).await;
    click("button[data-view=\"html\"]");
}

/// Opens the compose window with a reply to Mara.
async fn compose_reply(ui: Ui) {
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

/// Opens the agenda once the calendars are synced: `calendar` in its default view (the week,
/// unless the settings say otherwise), `list`, `week` and `month` in that view.
async fn open_calendar(ui: Ui, view: &str) {
    wait_for_messages(ui).await;
    for _ in 0..SYNC_POLLS {
        if ui
            .calendars()
            .with_untracked(|calendars| !calendars.is_empty())
        {
            break;
        }
        TimeoutFuture::new(POLL_MILLISECONDS).await;
        ui.load_calendars().await;
    }
    ui.show(crate::state::Screen::Calendar);
    if view != "calendar" {
        TimeoutFuture::new(300).await;
        press(match view {
            "list" => "l",
            "month" => "m",
            _ => "w",
        });
    }
}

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
        ui.choose_mailbox(&inbox);
    }
}

/// Opens the POP3 account's local Inbox and its first message.
async fn open_pop3_inbox(ui: Ui) {
    wait_for_messages(ui).await;
    // The first poll of the POP3 account may still run.
    TimeoutFuture::new(800).await;
    open_mailbox(ui, "Club");
    select_first(ui).await;
}

/// Three messages selected (`bulk`), the first one archived with its Undo toast (`undo`), or
/// the shortcut overlay (`shortcuts`).
async fn open_triage_view(ui: Ui, view: &str) {
    wait_for_messages(ui).await;
    if view == "shortcuts" {
        ui.dialog().set(Some(crate::state::Dialog::Shortcuts));
        return;
    }
    select_first(ui).await;
    if view == "bulk" {
        press_shifted("J");
        press_shifted("J");
    } else {
        TimeoutFuture::new(300).await;
        press("e");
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
    dispatch_key(key, false);
}

/// A key with Shift, as `J` extends the selection.
fn press_shifted(key: &str) {
    dispatch_key(key, true);
}

fn dispatch_key(key: &str, shift: bool) {
    let init = web_sys::KeyboardEventInit::new();
    init.set_key(key);
    init.set_shift_key(shift);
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
