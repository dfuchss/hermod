//! Hermod UI: Leptos client-side rendering, built by Trunk. Three panes: accounts and mailboxes,
//! the message list, the reader; notices in the corner. Without an account, a welcome page.

// Leptos' `#[component]` generates `pub` props structs inside restricted modules.
#![allow(unreachable_pub)]
// Component props are taken by value, as `#[component]` requires.
#![allow(clippy::needless_pass_by_value)]

mod account_dialog;
mod actions;
mod agenda;
mod api;
mod authentication;
mod calendar_time;
mod compose;
mod dav_dialog;
mod demo;
mod dialog;
mod errors;
mod format;
mod invitation;
mod keys;
mod links;
mod message_list;
mod outbox;
mod password_dialog;
mod protection;
mod reader;
mod reading;
mod recipients;
mod roles;
mod security;
mod selection;
mod shortcuts;
mod sidebar;
mod state;
mod status;
mod tauri;
mod toasts;
mod tree;
mod triage;

use crate::account_dialog::AddAccountDialog;
use crate::compose::ComposeWindow;
use crate::message_list::MessageList;
use crate::password_dialog::PasswordDialog;
use crate::reader::Reader;
use crate::sidebar::Sidebar;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{EngineEvent, event};
use leptos::prelude::*;
use leptos_icons::Icon;

/// Listens for the backend events, then loads the accounts and the pending password requests
/// (events sent before the listeners were registered are missed).
fn connect(ui: Ui) {
    if !tauri::available() {
        ui.notify(
            NoticeKind::Error,
            "No backend: run Hermod as a desktop app.",
        );
        return;
    }
    leptos::task::spawn_local(async move {
        let listening = async {
            tauri::listen(event::ENGINE, move |engine_event: EngineEvent| {
                ui.on_engine_event(engine_event);
            })
            .await?;
            tauri::listen(event::PASSWORD_NEEDED, move |account: String| {
                ui.request_password(account);
            })
            .await?;
            tauri::listen(event::RESYNC, move |(): ()| {
                leptos::task::spawn_local(ui.resync());
            })
            .await?;
            tauri::listen(event::COMPOSE_REQUEST, move |(): ()| {
                leptos::task::spawn_local(ui.open_compose_requests());
            })
            .await
        };
        ui.report(listening.await);
        if let Some(requests) = ui.report(api::password_requests().await) {
            for account in requests {
                ui.request_password(account);
            }
        }
        if let Some(seconds) = ui.report(api::undo_seconds().await) {
            ui.backend()
                .update(|backend| backend.undo_window = std::time::Duration::from_secs(seconds));
        }
        ui.load_accounts().await;
        ui.load_pending().await;
        watch_pending(ui);
        // A link that started Hermod arrived before the listener.
        ui.open_compose_requests().await;
        demo::open_view(ui).await;
    });
}

/// While changes wait for the server, checks every few seconds whether they went out (a
/// replay after the undo window sends no event).
fn watch_pending(ui: Ui) {
    let _ = set_interval_with_handle(
        move || {
            if ui
                .backend()
                .with_untracked(|backend| !backend.pending.is_empty())
            {
                leptos::task::spawn_local(ui.load_pending());
            }
        },
        PENDING_CHECK,
    );
}

/// How often the pending count is checked while it is not zero.
const PENDING_CHECK: std::time::Duration = std::time::Duration::from_secs(5);

#[component]
fn SearchBox() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let typed = RwSignal::new(String::new());
    // Opening a mailbox clears the query; mirror that in the box.
    Effect::new(move |_| {
        if ui.query.with(String::is_empty) {
            typed.set(String::new());
        }
    });
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        ui.message.set(None);
        ui.query.set(typed.get_untracked());
    };
    view! {
        <form class="search" role="search" on:submit=submit>
            <Icon icon=icondata::LuSearch />
            <input
                id="search"
                type="search"
                placeholder="Search all mail"
                aria-label="Search all mail"
                bind:value=typed
                // Clearing the box (also with its × button) goes back to the mailbox.
                on:input=move |event| {
                    if event_target_value(&event).is_empty() {
                        ui.query.set(String::new());
                    }
                }
                // Escape leaves the search for the list.
                on:keydown=move |event| {
                    if event.key() == "Escape" {
                        typed.set(String::new());
                        ui.query.set(String::new());
                        if let Some(input) = event.target().and_then(|target| {
                            wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(target).ok()
                        }) {
                            let _ = input.blur();
                        }
                    }
                }
            />
            <kbd aria-hidden="true">"/"</kbd>
        </form>
    }
}

/// The title of the list: the open mailbox with its counts, or the search.
#[component]
fn ListTitle() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let title = move || {
        let query = ui.query.get();
        if !query.trim().is_empty() {
            return ("Search".to_owned(), format!("“{}”", query.trim()));
        }
        let Some(open) = ui.mailbox.get() else {
            return (String::new(), String::new());
        };
        ui.mailboxes.with(|all| {
            let mailbox = all.get(&open.account).and_then(|mailboxes| {
                mailboxes
                    .iter()
                    .find(|mailbox| open.is(&mailbox.account, &mailbox.name))
            });
            let name = match mailbox {
                Some(mailbox) if mailbox.name.eq_ignore_ascii_case("INBOX") => "Inbox".to_owned(),
                Some(mailbox) => tree::leaf_name(mailbox),
                None => open.name.clone(),
            };
            let unread = mailbox.map_or(0, |mailbox| mailbox.unread_count);
            let subtitle = if unread > 0 {
                format!("{} · {unread} unread", open.account)
            } else {
                open.account.clone()
            };
            (name, subtitle)
        })
    };
    view! {
        <div class="list-title">
            {move || {
                let (name, subtitle) = title();
                view! {
                    <h1 class="ellipsis">{name}</h1>
                    <span class="list-subtitle tabular">{subtitle}</span>
                }
            }}
        </div>
    }
}

/// The first start: no account yet.
#[component]
fn Welcome() -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <main class="welcome">
            <img src=sidebar::LOGO alt="Hermod" />
            <h1>"Welcome to Hermod"</h1>
            <p>
                "Your mail, fast and calm. Add an IMAP account to start: Hermod keeps a copy "
                "on this computer, so you can read and search even when you are offline."
            </p>
            <div class="welcome-actions">
                <button class="primary" on:click=move |_| ui.adding_account.set(true)>
                    <Icon icon=icondata::LuUserPlus />
                    "Add account"
                </button>
            </div>
            <p class="welcome-note">
                <Icon icon=icondata::LuLock />
                "Passwords go to your system keychain; remote images are never loaded."
            </p>
        </main>
    }
}

#[component]
fn App() -> impl IntoView {
    let ui = Ui::new();
    provide_context(ui);
    connect(ui);
    shortcuts::handle(ui);
    let welcome = move || ui.accounts_loaded.get() && ui.accounts.with(Vec::is_empty);
    view! {
        <div class="app">
            <Show
                when=welcome
                fallback=move || {
                    view! {
                        <main class="panes">
                            <Sidebar />
                            <Show
                                when=move || ui.calendar_open.get()
                                fallback=|| {
                                    view! {
                                        <section class="list-pane" aria-label="Message list">
                                            <header class="list-header">
                                                <SearchBox />
                                                <ListTitle />
                                                <actions::BulkBar />
                                                <outbox::FailedMailBanners />
                                            </header>
                                            <MessageList />
                                        </section>
                                        <Reader />
                                    }
                                }
                            >
                                <agenda::Agenda />
                            </Show>
                        </main>
                    }
                }
            >
                <Welcome />
            </Show>
            <toasts::Toasts />
            <actions::MoveDialog />
            <actions::ConfirmDelete />
            <shortcuts::ShortcutsOverlay />
            <AddAccountDialog />
            <PasswordDialog />
            <ComposeWindow />
        </div>
    }
}

fn main() {
    mount_to_body(App);
}
