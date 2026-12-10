//! The sidebar: the logo, the compose button, each account with its (collapsible) mailbox tree,
//! and a footer with the sync state and the buttons to add an account or sync.

use crate::api;
use crate::state::{NoticeKind, Ui};
use crate::status::{self, AccountStatus};
use crate::tree::{TreeEntry, mailbox_tree};
use hermod_protocol::{AccountSummary, MailboxSummary};
use icondata::Icon as IconData;
use leptos::prelude::*;
use leptos_icons::Icon;

/// The logo, copied into the page's assets by Trunk (index.html).
pub(crate) const LOGO: &str = "/assets/hermod-logo.png";

/// The icon of a mailbox: by its RFC 6154 special use, INBOX by name, else a folder.
pub(crate) fn mailbox_icon(mailbox: &MailboxSummary) -> IconData {
    if mailbox.name.eq_ignore_ascii_case("INBOX") {
        return icondata::LuInbox;
    }
    match mailbox.special_use.as_deref() {
        Some("\\Sent") => icondata::LuSend,
        Some("\\Drafts") => icondata::LuFilePen,
        Some("\\Trash") => icondata::LuTrash2,
        Some("\\Archive") => icondata::LuArchive,
        Some("\\Junk") => icondata::LuShieldAlert,
        Some("\\Flagged") => icondata::LuFlag,
        Some("\\All") => icondata::LuMails,
        _ => icondata::LuFolder,
    }
}

/// Where to make Hermod the program for `mailto:` links: no program can set that for the user.
const DEFAULT_MAIL_APP_HINT: &str = "To open mailto: links in Hermod, choose it as your mail app. \
    macOS: Apple Mail → Settings → Default email reader. \
    Windows: Settings → Apps → Default apps → Hermod. \
    Linux: xdg-mime default <Hermod's .desktop file> x-scheme-handler/mailto.";

#[component]
pub(crate) fn Sidebar() -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <nav class="sidebar" aria-label="Accounts and mailboxes">
            <div class="brand">
                <img src=LOGO alt="" />
                <span class="brand-name">"Hermod"</span>
            </div>
            <button
                class="primary compose-button"
                data-shortcut="c"
                on:click=move |_| ui.compose_new()
                disabled=move || ui.accounts.with(Vec::is_empty)
            >
                <Icon icon=icondata::LuSquarePen />
                "New message"
            </button>
            <div class="mailbox-nav">
                <CalendarEntry />
                <For
                    each=move || ui.accounts.get()
                    key=|account| account.id.clone()
                    children=move |account| view! { <Account account /> }
                />
            </div>
            <SidebarFooter />
        </nav>
    }
}

/// Opens the agenda; there once a DAV account has synced calendars.
#[component]
fn CalendarEntry() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let active = move || ui.calendar_open.get();
    view! {
        <Show when=move || ui.calendars.with(|calendars| !calendars.is_empty())>
            <button
                class="entry calendar-entry"
                class:active=active
                aria-current=move || active().then_some("page")
                data-shortcut="a"
                title="Calendar (A)"
                on:click=move |_| {
                    ui.message.set(None);
                    ui.calendar_open.set(true);
                }
            >
                <Icon icon=icondata::LuCalendarDays />
                <span class="label ellipsis">"Calendar"</span>
            </button>
        </Show>
    }
}

#[component]
fn Account(account: AccountSummary) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let id = account.id.clone();
    let mailboxes = Memo::new(move |_| ui.mailboxes.with(|all| all.get(&id).cloned()));
    let entries = Memo::new(move |_| {
        mailboxes.with(|mailboxes| mailboxes.as_deref().map_or_default(mailbox_tree))
    });
    let inbox_unread = move || {
        mailboxes.with(|mailboxes| {
            mailboxes
                .iter()
                .flatten()
                .find(|mailbox| mailbox.name.eq_ignore_ascii_case("INBOX"))
                .map_or(0, |inbox| inbox.unread_count)
        })
    };
    let expanded = RwSignal::new(true);
    let show_unread = move || !expanded.get() && inbox_unread() > 0;
    let pop3 = account.pop3;
    let tooltip = if pop3 {
        format!(
            "{}@{} (POP3: mail is downloaded; its folders are on this computer only)",
            account.username, account.host
        )
    } else {
        format!("{}@{}", account.username, account.host)
    };
    view! {
        <section class="account">
            <button
                class="account-header"
                title=tooltip
                aria-expanded=move || expanded.get().to_string()
                on:click=move |_| expanded.update(|open| *open = !*open)
            >
                <Icon icon=icondata::LuChevronDown />
                <span class="ellipsis">{account.id.clone()}</span>
                <Show when=move || pop3>
                    <span class="account-tag">"POP3"</span>
                </Show>
                // Collapsed, the account still shows its unread mail.
                <Show when=show_unread>
                    <span class="pill account-unread">{inbox_unread}</span>
                </Show>
            </button>
            <Show when=move || expanded.get()>
                <ul class="mailboxes">
                    {move || {
                        entries
                            .get()
                            .into_iter()
                            .map(|entry| view! { <li><Entry entry /></li> })
                            .collect_view()
                    }}
                </ul>
            </Show>
        </section>
    }
}

#[component]
fn Entry(entry: TreeEntry) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let indent = format!("--depth: {}", entry.depth);
    match entry.mailbox {
        None => view! {
            <div class="entry parent" style=indent>
                <Icon icon=icondata::LuFolder />
                <span class="label ellipsis">{entry.label}</span>
            </div>
        }
        .into_any(),
        Some(mailbox) => {
            let account = mailbox.account.clone();
            let name = mailbox.name.clone();
            let is_open = move || {
                ui.query.with(String::is_empty)
                    && ui
                        .mailbox
                        .with(|open| open.as_ref().is_some_and(|open| open.is(&account, &name)))
            };
            let icon = mailbox_icon(&mailbox);
            let unread = mailbox.unread_count;
            let title = format!("{} · {} messages", entry.label, mailbox.message_count);
            view! {
                <button
                    class="entry"
                    class:active=is_open.clone()
                    aria-current=move || is_open().then_some("page")
                    style=indent
                    title=title
                    on:click=move |_| ui.open_mailbox(&mailbox)
                >
                    <Icon icon />
                    <span class="label ellipsis">{entry.label}</span>
                    {(unread > 0)
                        .then(|| {
                            view! {
                                <span class="pill" aria-label=format!("{unread} unread")>
                                    {unread}
                                </span>
                            }
                        })}
                </button>
            }
            .into_any()
        }
    }
}

/// One line on the sync state of all accounts; the details per account are its tooltip.
#[component]
fn SidebarFooter() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let sync_now = move |_| {
        leptos::task::spawn_local(async move {
            ui.report(api::sync_now().await);
        });
    };
    let info = LocalResource::new(api::app_info);
    let summary = move || {
        ui.sync.with(|sync| {
            let details = sync
                .iter()
                .map(|(account, status)| status::describe(account, status))
                .collect::<Vec<_>>()
                .join("\n");
            let failed = sync
                .iter()
                .find(|(_, status)| matches!(status, AccountStatus::Failed(_)));
            let syncing = sync
                .values()
                .any(|status| matches!(status, AccountStatus::Syncing(_)));
            let (class, icon, text) = if let Some((account, _)) = failed {
                (
                    "failed",
                    icondata::LuCircleAlert,
                    format!("{account}: sync failed"),
                )
            } else if syncing {
                (
                    "syncing spinning",
                    icondata::LuRefreshCw,
                    "Syncing…".to_owned(),
                )
            } else if sync.is_empty() {
                // No sync reported since the window opened: show the version instead.
                ("", icondata::LuMail, String::new())
            } else {
                ("ok", icondata::LuCircleCheck, "Up to date".to_owned())
            };
            (format!("sync-indicator {class}"), icon, text, details)
        })
    };
    let version = move || {
        info.get()
            .and_then(Result::ok)
            .map_or_default(|info| format!("{} {}", info.name, info.version))
    };
    view! {
        <footer class="sidebar-footer">
            {move || {
                let waiting = ui.password_postponed.get();
                (!waiting.is_empty()).then(|| {
                    let label = format!("Enter the password of {}", waiting.join(", "));
                    view! {
                        <button
                            class="icon-button tooltip-above password-needed"
                            aria-label=label.clone()
                            data-tooltip=label
                            on:click=move |_| ui.resume_password_requests()
                        >
                            <Icon icon=icondata::LuKeyRound />
                        </button>
                    }
                })
            }}
            {move || {
                let (class, icon, text, details) = summary();
                let text = if text.is_empty() { version() } else { text };
                let tooltip = if details.is_empty() { version() } else { format!("{details}\n{}", version()) };
                view! {
                    <div class=class role="status" title=tooltip>
                        <Icon icon />
                        <span class="ellipsis">{text}</span>
                    </div>
                }
            }}
            <button
                class="icon-button tooltip-above"
                aria-label="Sync now"
                data-tooltip="Sync now"
                on:click=sync_now
                disabled=move || ui.accounts.with(Vec::is_empty)
            >
                <Icon icon=icondata::LuRefreshCw />
            </button>
            <button
                class="icon-button tooltip-above"
                aria-label="Default mail app"
                data-tooltip="Use Hermod for mailto: links"
                on:click=move |_| ui.notify(NoticeKind::Info, DEFAULT_MAIL_APP_HINT)
            >
                <Icon icon=icondata::LuMailCheck />
            </button>
            <button
                class="icon-button tooltip-above"
                aria-label="Add account"
                data-tooltip="Add account"
                on:click=move |_| ui.adding_account.set(true)
            >
                <Icon icon=icondata::LuUserPlus />
            </button>
        </footer>
    }
}
