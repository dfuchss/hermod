//! Accounts with their mailbox trees, and the buttons to compose, add an account or sync.

use crate::api;
use crate::state::Ui;
use crate::tree::{TreeEntry, mailbox_tree};
use hermod_protocol::AccountSummary;
use leptos::prelude::*;

#[component]
pub(crate) fn Sidebar() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let sync_now = move |_| {
        leptos::task::spawn_local(async move {
            ui.report(api::sync_now().await);
        });
    };
    let info = LocalResource::new(api::app_info);
    view! {
        <nav class="sidebar">
            <div class="sidebar-actions">
                <button
                    class="primary"
                    on:click=move |_| ui.compose_new()
                    disabled=move || ui.accounts.with(Vec::is_empty)
                >
                    "Compose"
                </button>
                <button on:click=move |_| ui.adding_account.set(true)>"Add account"</button>
                <button on:click=sync_now disabled=move || ui.accounts.with(Vec::is_empty)>
                    "Sync"
                </button>
            </div>
            <For
                each=move || ui.accounts.get()
                key=|account| account.id.clone()
                children=move |account| view! { <Account account/> }
            />
            <p class="version muted">
                {move || {
                    info.get()
                        .and_then(Result::ok)
                        .map(|info| format!("{} {}", info.name, info.version))
                }}
            </p>
        </nav>
    }
}

#[component]
fn Account(account: AccountSummary) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let id = account.id.clone();
    let entries = Memo::new(move |_| {
        ui.mailboxes
            .with(|all| all.get(&id).map(|mailboxes| mailbox_tree(mailboxes)))
            .unwrap_or_default()
    });
    view! {
        <section class="account">
            <h4 title=format!("{}@{}", account.username, account.host)>{account.id.clone()}</h4>
            {move || entries.get().into_iter().map(|entry| view! { <Entry entry/> }).collect_view()}
        </section>
    }
}

#[component]
fn Entry(entry: TreeEntry) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let indent = format!("--depth: {}", entry.depth);
    match entry.mailbox {
        None => {
            view! { <div class="entry parent muted" style=indent>{entry.label}</div> }.into_any()
        }
        Some(mailbox) => {
            let account = mailbox.account.clone();
            let name = mailbox.name.clone();
            let is_open = move || {
                ui.query.with(String::is_empty)
                    && ui
                        .mailbox
                        .with(|open| open.as_ref().is_some_and(|open| open.is(&account, &name)))
            };
            let count = mailbox.message_count;
            view! {
                <button
                    class="entry"
                    class:active=is_open
                    style=indent
                    on:click=move |_| ui.open_mailbox(&mailbox)
                >
                    <span class="ellipsis">{entry.label}</span>
                    <span class="count muted">{count}</span>
                </button>
            }
            .into_any()
        }
    }
}
