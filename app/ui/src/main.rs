//! Hermod UI: Leptos client-side rendering, built by Trunk. Three panes: accounts and mailboxes,
//! the message list, the reader; notices in the corner. Without an account, a welcome page.

// Leptos' `#[component]` generates `pub` props structs inside restricted modules.
#![allow(unreachable_pub)]
// Component props are taken by value, as `#[component]` requires.
#![allow(clippy::needless_pass_by_value)]

mod account_dialog;
mod account_edit;
mod actions;
mod address_menu;
mod agenda;
mod api;
mod authentication;
mod calendar_time;
mod compose;
mod compose_api;
mod conflicts;
mod contact_editor;
mod contact_photos;
mod contacts;
mod data_location;
mod dates;
mod dav_api;
mod dav_collections;
mod dav_dialog;
mod demo;
mod desktop_entry;
mod dialog;
mod discovery;
mod download;
mod drafts;
mod errors;
mod event_editor;
mod event_fields;
mod event_move;
mod folders;
mod format;
mod help;
mod icon;
mod identity_picker;
mod intro;
mod invitation;
mod invitation_calendar;
mod key_setup;
mod keys;
mod links;
mod mail_app;
mod message_list;
mod message_window;
mod move_dialog;
mod outbox;
mod password_dialog;
mod printing;
mod protection;
mod reader;
mod reading;
mod recipients;
mod redirect_dialog;
mod remote_images;
mod roles;
mod row_menu;
mod rule_editor;
mod rule_form;
mod rules;
mod search;
mod search_suggestions;
mod security;
mod selection;
mod settings;
mod shortcuts;
mod sidebar;
mod sidebar_split;
mod signatures;
mod split;
mod state;
mod status;
mod storage;
mod tauri;
mod technical_text;
mod toasts;
mod tooltip;
mod transfer;
mod tree;
mod triage;

use crate::account_dialog::AddAccountDialog;
use crate::icon::Icon;
use crate::password_dialog::PasswordDialog;
use crate::reader::Reader;
use crate::redirect_dialog::RedirectDialog;
use crate::sidebar::Sidebar;
use crate::state::{NoticeKind, Screen, Ui};
use gloo_timers::future::TimeoutFuture;
use hermod_protocol::{DiscoveryProgress, EngineEvent, event};
use leptos::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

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
        ui.report(listen(ui).await);
        if let Some(requests) = ui.report(api::password_requests().await) {
            for account in requests {
                ui.request_password(account);
            }
        }
        if let Some(states) = ui.report(api::connection_states().await) {
            ui.known_connections(states);
        }
        if let Some(seconds) = ui.report(api::undo_seconds().await) {
            ui.backend()
                .update(|backend| backend.undo_window = std::time::Duration::from_secs(seconds));
        }
        ui.load_accounts().await;
        ui.load_pending().await;
        watch_pending(ui);
        key_setup::notify_expiring_keys(ui).await;
        demo::open_view(ui).await;
    });
}

/// Registers the listeners for the backend events.
async fn listen(ui: Ui) -> Result<(), String> {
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
    tauri::listen(event::DISCOVERY, move |progress: DiscoveryProgress| {
        ui.discovery_progress().set(Some(progress));
    })
    .await?;
    tauri::listen(event::MAIL_CHANGED, move |(): ()| ui.changed_anywhere()).await?;
    tauri::listen(
        event::WINDOW_ACTION,
        move |done: hermod_protocol::WindowAction| {
            message_window::confirm(ui, done);
        },
    )
    .await?;
    tauri::listen(
        event::WINDOW_CONTACT,
        move |contact: hermod_protocol::WindowContact| {
            address_menu::show_contact(ui, contact);
        },
    )
    .await?;
    compose::listen(ui).await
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

/// The title of the list: the open mailbox with its counts, or the search; then a mailbox's
/// sort control.
#[component]
fn ListTitle() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let title = move || {
        let query = ui.query.get();
        if !query.trim().is_empty() {
            return ("Search".to_owned(), String::new());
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
            <crate::message_list::FilterHint />
            <crate::message_list::ListControls />
        </div>
    }
}

/// The first start: no account yet. Adding one, or importing the settings exported by
/// another Hermod, leads on to the mail.
#[component]
fn Welcome() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let transfers = expect_context::<transfer::Transfers>();
    view! {
        <main class="welcome">
            <img src=sidebar::LOGO alt="Hermod" />
            <h1>"Welcome to Hermod"</h1>
            <p>
                "Your mail, fast and calm. Add an IMAP account to start, or import the settings "
                "of another Hermod: Hermod keeps a copy on this computer, so you can read and "
                "search even when you are offline."
            </p>
            <div class="welcome-actions">
                <button class="primary" on:click=move |_| ui.adding_account().set(true)>
                    <Icon icon=icondata::LuUserPlus />
                    "Add account"
                </button>
                <button type="button" on:click=move |_| transfer::import_settings(ui, transfers)>
                    <Icon icon=icondata::LuFileInput />
                    "Import settings…"
                </button>
            </div>
            <p class="welcome-note">
                <Icon icon=icondata::LuLock />
                "Passwords go to your system keychain; remote images are never loaded."
            </p>
        </main>
    }
}

/// The mail panes, the agenda, the contacts or the settings, by [`Ui::screen`]. One view
/// picks among them, so switching never mounts the mail panes on the way (a message list
/// mounted only to be dropped again).
#[component]
fn Workspace() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let screen = Memo::new(move |_| ui.screen().get());
    move || match screen.get() {
        Screen::Settings => view! { <settings::SettingsView /> }.into_any(),
        Screen::Contacts => view! { <contacts::Contacts /> }.into_any(),
        Screen::Calendar => view! { <agenda::Agenda /> }.into_any(),
        Screen::Mail => view! {
            <split::MailPanes>
                <section class="list-pane" aria-label="Message list">
                    <header class="list-header">
                        <search::SearchBox />
                        <ListTitle />
                        <actions::BulkBar />
                        <outbox::FailedMailBanners />
                    </header>
                    <drafts::MailList />
                </section>
                <split::Splitter />
                <Reader />
            </split::MailPanes>
        }
        .into_any(),
    }
}

#[component]
fn App() -> impl IntoView {
    let ui = Ui::new();
    provide_context(ui);
    let settings = settings::Settings::provide();
    printing::Printing::provide();
    rules::Rules::provide();
    transfer::Transfers::provide();
    help::Help::provide();
    row_menu::RowMenus::provide();
    intro::Intro::provide();
    connect(ui);
    shortcuts::handle(ui);
    tooltip::install();
    let sidebar_split = sidebar_split::SidebarSplit::provide();
    let welcome = move || ui.accounts_loaded.get() && ui.accounts.with(Vec::is_empty);
    view! {
        <div class=move || settings.app_class()>
            <Show
                when=welcome
                fallback=move || {
                    view! {
                        <main class="panes" style=move || sidebar_split.style(settings)>
                            <Sidebar />
                            <sidebar_split::SidebarSplitter />
                            <Workspace />
                        </main>
                    }
                }
            >
                <Welcome />
            </Show>
            <toasts::Toasts />
            <row_menu::RowMenuView />
            <actions::MoveDialog />
            <rule_editor::RuleEditorDialog />
            <actions::ConfirmDelete />
            <shortcuts::ShortcutsOverlay />
            <help::AboutDialog />
            <intro::IntroWizard />
            <AddAccountDialog />
            <PasswordDialog />
            <RedirectDialog />
            <transfer::TransferDialog />
            <compose::ComposeOpener />
        </div>
        <printing::PrintView />
    }
}

/// How long a window waits for the regional format before it renders with the defaults.
const REGIONAL_WAIT_MS: u32 = 2_000;

/// Mounts the window's app, the compose window's, a message window's or the main one, unless it is mounted already.
fn mount_once(mounted: &Cell<bool>) {
    if mounted.replace(true) {
        return;
    }
    if compose::is_compose_window() {
        mount_to_body(compose::ComposeApp);
    } else if message_window::is_message_window() {
        mount_to_body(message_window::MessageWindowApp);
    } else {
        mount_to_body(App);
    }
}

fn main() {
    // A panic ends the wasm instance with "unreachable"; say why in the console.
    std::panic::set_hook(Box::new(|panic| {
        web_sys::console::error_1(&format!("Hermod UI panicked: {panic}").into());
    }));
    // Every window is its own instance of this module: each one asks for the system's regional
    // format before its first render, so no date is written in the web view's own locale. A
    // backend that does not answer in time gets the window with the defaults instead.
    let mounted = Rc::new(Cell::new(false));
    if !tauri::available() {
        mount_once(&mounted);
        return;
    }
    let waiting = Rc::clone(&mounted);
    wasm_bindgen_futures::spawn_local(async move {
        TimeoutFuture::new(REGIONAL_WAIT_MS).await;
        if !waiting.get() {
            web_sys::console::error_1(
                &"Hermod UI: no regional format in time, dates use the defaults".into(),
            );
            mount_once(&waiting);
        }
    });
    wasm_bindgen_futures::spawn_local(async move {
        let info = api::app_info().await;
        // Too late: the dates shown keep one format.
        if mounted.get() {
            return;
        }
        match info {
            Ok(info) => dates::set_regional(&info.regional),
            Err(error) => web_sys::console::error_1(
                &format!("Hermod UI: no regional format, dates use the defaults: {error}").into(),
            ),
        }
        mount_once(&mounted);
    });
}
