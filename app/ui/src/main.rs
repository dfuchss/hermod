//! Hermod UI: Leptos client-side rendering, built by Trunk. Three panes: accounts and mailboxes,
//! the message list, the reader; a status line below.

// Leptos' `#[component]` generates `pub` props structs inside restricted modules.
#![allow(unreachable_pub)]
// Component props are taken by value, as `#[component]` requires.
#![allow(clippy::needless_pass_by_value)]

mod account_dialog;
mod api;
mod compose;
mod dialog;
mod format;
mod links;
mod message_list;
mod password_dialog;
mod reader;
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
use crate::state::Ui;
use hermod_protocol::{EngineEvent, event};
use leptos::prelude::*;

/// Listens for the backend events, then loads the accounts and the pending password requests
/// (events sent before the listeners were registered are missed).
fn connect(ui: Ui) {
    if !tauri::available() {
        ui.notice
            .set(Some("No backend: run Hermod as a desktop app.".to_owned()));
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
            .await
        };
        ui.report(listening.await);
        if let Some(requests) = ui.report(api::password_requests().await) {
            for account in requests {
                ui.request_password(account);
            }
        }
        ui.load_accounts().await;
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
        <form class="search" on:submit=submit>
            <input
                type="search"
                placeholder="Search all mail (Enter)"
                bind:value=typed
                // Clearing the box (also with its × button) goes back to the mailbox.
                on:input=move |event| {
                    if event_target_value(&event).is_empty() {
                        ui.query.set(String::new());
                    }
                }
            />
        </form>
    }
}

#[component]
fn StatusLine() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let sync_text = move || {
        ui.sync.with(|sync| {
            sync.iter()
                .map(|(account, status)| status::describe(account, status))
                .collect::<Vec<_>>()
                .join(" · ")
        })
    };
    view! {
        <footer class="status">
            <span class="ellipsis">{sync_text}</span>
            <span class="spacer"></span>
            {move || {
                ui.notice
                    .get()
                    .map(|notice| {
                        let tooltip = notice.clone();
                        view! {
                            <span class="notice ellipsis" title=tooltip>{notice}</span>
                            <button class="ghost" on:click=move |_| ui.notice.set(None)>"×"</button>
                        }
                    })
            }}
        </footer>
    }
}

#[component]
fn App() -> impl IntoView {
    let ui = Ui::new();
    provide_context(ui);
    connect(ui);
    view! {
        <div class="app">
            <main class="panes">
                <Sidebar/>
                <section class="list-pane">
                    <SearchBox/>
                    <MessageList/>
                </section>
                <Reader/>
            </main>
            <StatusLine/>
            <AddAccountDialog/>
            <PasswordDialog/>
            <ComposeWindow/>
        </div>
    }
}

fn main() {
    mount_to_body(App);
}
