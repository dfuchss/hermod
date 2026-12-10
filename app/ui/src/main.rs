//! Hermod UI: Leptos client-side rendering, built by Trunk. Three panes: accounts and mailboxes,
//! the message list, the reader; notices in the corner. Without an account, a welcome page.

// Leptos' `#[component]` generates `pub` props structs inside restricted modules.
#![allow(unreachable_pub)]
// Component props are taken by value, as `#[component]` requires.
#![allow(clippy::needless_pass_by_value)]

mod account_dialog;
mod agenda;
mod api;
mod authentication;
mod calendar_time;
mod compose;
mod dav_dialog;
mod demo;
mod dialog;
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
mod security;
mod sidebar;
mod state;
mod status;
mod tauri;
mod tree;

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
        ui.load_accounts().await;
        // A link that started Hermod arrived before the listener.
        ui.open_compose_requests().await;
        demo::open_view(ui).await;
    });
}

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

/// Notices in the corner: failures stay until closed, confirmations and hints fade out.
#[component]
fn Toasts() -> impl IntoView {
    let ui = expect_context::<Ui>();
    Effect::new(move |_| {
        let Some(notice) = ui.notice.get() else {
            return;
        };
        if notice.kind != NoticeKind::Error {
            set_timeout(
                move || {
                    if ui.notice.get_untracked().as_ref() == Some(&notice) {
                        ui.notice.set(None);
                    }
                },
                NOTICE_DURATION,
            );
        }
    });
    view! {
        <div class="toasts" role="status" aria-live="polite">
            {move || {
                ui.notice
                    .get()
                    .map(|notice| {
                        let (class, icon) = match notice.kind {
                            NoticeKind::Error => ("toast error", icondata::LuCircleAlert),
                            NoticeKind::Success => ("toast success", icondata::LuCircleCheck),
                            NoticeKind::Info => ("toast info", icondata::LuInfo),
                        };
                        view! {
                            <div class=class>
                                <Icon icon />
                                <span class="toast-text">{notice.text}</span>
                                <button
                                    class="icon-button"
                                    aria-label="Dismiss"
                                    on:click=move |_| ui.notice.set(None)
                                >
                                    <Icon icon=icondata::LuX />
                                </button>
                            </div>
                        }
                    })
            }}
        </div>
    }
}

/// How long confirmations and hints stay.
const NOTICE_DURATION: std::time::Duration = std::time::Duration::from_secs(5);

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

/// App-wide keys: `c` compose, `r` reply, Delete/Backspace delete, `/` search, `a` the
/// calendar. They press the buttons that carry the same action (`data-shortcut`).
fn handle_shortcuts() {
    let _keys = window_event_listener(leptos::ev::keydown, move |event| {
        if !keys::is_plain_shortcut(&event) {
            return;
        }
        let handled = match event.key().as_str() {
            "c" => keys::click_shortcut("c"),
            "r" => keys::click_shortcut("r"),
            "a" => keys::click_shortcut("a"),
            "Delete" | "Backspace" => keys::click_shortcut("Delete"),
            "/" => keys::focus("#search"),
            _ => false,
        };
        if handled {
            event.prevent_default();
        }
    });
}

#[component]
fn App() -> impl IntoView {
    let ui = Ui::new();
    provide_context(ui);
    connect(ui);
    handle_shortcuts();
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
            <Toasts />
            <AddAccountDialog />
            <PasswordDialog />
            <ComposeWindow />
        </div>
    }
}

fn main() {
    mount_to_body(App);
}
