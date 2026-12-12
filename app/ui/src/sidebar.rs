//! The sidebar: the logo, the compose button, each account with its (collapsible) mailbox tree,
//! and a footer with the sync state and the buttons to add an account or sync.

use crate::api;
use crate::folders::{self, FolderActions, FolderMenu};
use crate::icon::Icon;
use crate::state::{Connection, NoticeKind, Ui};
use crate::status::{self, AccountStatus};
use crate::tree::{TreeEntry, mailbox_tree};
use hermod_protocol::{AccountSummary, ConnectionState, DavAccountSummary, MailboxSummary};
use icondata::Icon as IconData;
use leptos::prelude::*;

/// The logo, copied into the page's assets by Trunk (index.html).
pub(crate) const LOGO: &str = "/assets/hermod-logo.png";

/// The sidebar's 30 px logo at 1x, 2x and 3x, scaled down from the icon beforehand: `WebKit`
/// shrinks the large logo without mipmaps, which looks pixelated at scale 1.
const SMALL_LOGO: &str = "/assets/hermod-logo-30.png";
const SMALL_LOGO_SET: &str =
    "/assets/hermod-logo-30.png 1x, /assets/hermod-logo-60.png 2x, /assets/hermod-logo-90.png 3x";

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
    provide_context(FolderActions::new());
    view! {
        <nav class="sidebar" aria-label="Accounts and mailboxes">
            <div class="brand">
                <img src=SMALL_LOGO srcset=SMALL_LOGO_SET width="30" height="30" alt="" />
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
            <InsecureNotice />
            <div class="mailbox-nav">
                <CalendarEntry />
                <ContactsEntry />
                <For
                    each=move || ui.accounts.get()
                    key=|account| account.id.clone()
                    children=move |account| view! { <Account account /> }
                />
            </div>
            <SidebarFooter />
            <FolderMenu />
        </nav>
    }
}

/// What an insecure local test connection is.
const INSECURE_HINT: &str = "Insecure local test connection: the accounts file lets this \
    account reach its servers without TLS, on this computer only (local test servers).";

/// A warning above the accounts while any account (mail or DAV) is an insecure local test
/// connection; there is no way to set one up in the app.
#[component]
fn InsecureNotice() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let dav = LocalResource::new(|| {
        crate::tauri::call::<Vec<DavAccountSummary>>("list_dav_accounts", ())
    });
    let names = move || {
        let mut names: Vec<String> = ui.accounts.with(|accounts| {
            accounts
                .iter()
                .filter(|account| account.insecure_local_test)
                .map(|account| account.id.clone())
                .collect()
        });
        if let Some(Ok(accounts)) = dav.get() {
            names.extend(
                accounts
                    .into_iter()
                    .filter(|account| account.insecure_local_test)
                    .map(|account| account.id),
            );
        }
        names
    };
    move || {
        let names = names();
        (!names.is_empty()).then(|| {
            view! {
                <div class="insecure-notice" role="status" title=INSECURE_HINT>
                    <Icon icon=icondata::LuShieldOff />
                    <span>"Insecure local test connection: " {names.join(", ")}</span>
                </div>
            }
        })
    }
}

/// Opens the agenda; there once a DAV account has synced calendars.
#[component]
fn CalendarEntry() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let active = move || ui.calendar_open().get();
    view! {
        <Show when=move || ui.calendars().with(|calendars| !calendars.is_empty())>
            <button
                class="entry calendar-entry"
                class:active=active
                aria-current=move || active().then_some("page")
                data-shortcut="a"
                title="Calendar (A)"
                on:click=move |_| {
                    ui.message.set(None);
                    ui.contacts_open().set(false);
                    ui.calendar_open().set(true);
                }
            >
                <Icon icon=icondata::LuCalendarDays />
                <span class="label ellipsis">"Calendar"</span>
            </button>
        </Show>
    }
}

/// Opens the contacts; there once a DAV account has synced address books.
#[component]
fn ContactsEntry() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let active = move || ui.contacts_open().get();
    view! {
        <Show when=move || ui.address_books().with(|books| !books.is_empty())>
            <button
                class="entry calendar-entry"
                class:active=active
                aria-current=move || active().then_some("page")
                data-shortcut="p"
                title="Contacts (P)"
                on:click=move |_| {
                    ui.message.set(None);
                    ui.calendar_open().set(false);
                    ui.contacts_open().set(true);
                }
            >
                <Icon icon=icondata::LuContact />
                <span class="label ellipsis">"Contacts"</span>
            </button>
        </Show>
    }
}

#[component]
fn Account(account: AccountSummary) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let actions = expect_context::<FolderActions>();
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
    let connection_id = account.id.clone();
    let connection = Memo::new(move |_| {
        ui.backend()
            .with(|backend| backend.connections.get(&connection_id).copied())
    });
    let pending_id = account.id.clone();
    let pending = Memo::new(move |_| {
        ui.backend()
            .with(|backend| backend.pending.get(&pending_id).copied().unwrap_or(0))
    });
    let pop3 = account.pop3;
    let insecure = account.insecure_local_test;
    let tooltip = if pop3 {
        format!(
            "{}@{} (POP3: mail is downloaded; its folders are on this computer only)",
            account.username, account.host
        )
    } else {
        format!("{}@{}", account.username, account.host)
    };
    let menu_account = account.id.clone();
    view! {
        <section class="account">
            <button
                class="account-header"
                title=tooltip
                aria-haspopup="menu"
                on:contextmenu={
                    let account = menu_account.clone();
                    move |event| actions.open_menu(&event, account.clone(), None)
                }
                on:keydown=move |event| actions.open_menu_from_key(&event, menu_account.clone(), None)
                aria-expanded=move || expanded.get().to_string()
                on:click=move |_| expanded.update(|open| *open = !*open)
            >
                <Icon icon=icondata::LuChevronDown />
                {move || {
                    let (class, label) = connection_badge(connection.get());
                    view! { <span class=format!("connection-dot {class}") role="img" aria-label=label title=label></span> }
                }}
                <span class="ellipsis">{account.id.clone()}</span>
                <Show when=move || { pending.get() > 0 }>
                    <span
                        class="pill pending-pill tabular"
                        title=move || pending_text(pending.get())
                        aria-label=move || pending_text(pending.get())
                    >
                        <Icon icon=icondata::LuCloudUpload />
                        {move || pending.get()}
                    </span>
                </Show>
                <Show when=move || pop3>
                    <span class="account-tag">"POP3"</span>
                </Show>
                <Show when=move || insecure>
                    <span class="account-tag insecure" title=INSECURE_HINT>"NO TLS"</span>
                </Show>
                // Collapsed, the account still shows its unread mail.
                <Show when=show_unread>
                    <span class="pill account-unread">{inbox_unread}</span>
                </Show>
            </button>
            <ConnectionAlert account=account.id.clone() connection />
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

/// Fetches a folder the download options leave out, opened in the list, and lists it again.
fn sync_folder(ui: Ui, mailbox: i64, account: String) {
    leptos::task::spawn_local(async move {
        if ui.report(api::sync_folder(mailbox).await).is_some() {
            ui.load_mailboxes(&account, true).await;
        }
    });
}

/// The dot before an account: its class and what it says.
fn connection_badge(connection: Option<Connection>) -> (&'static str, &'static str) {
    match connection.map(|connection| connection.state) {
        None => ("unknown", "Not connected yet"),
        Some(ConnectionState::Online) => ("online", "Online"),
        Some(ConnectionState::Connecting) => ("connecting", "Connecting…"),
        Some(ConnectionState::Offline) => ("offline", "Offline"),
        Some(ConnectionState::AuthFailed) => ("auth-failed", "Password rejected"),
    }
}

/// "3 changes wait for the server".
fn pending_text(count: usize) -> String {
    if count == 1 {
        "1 change or outgoing message waits for the server".to_owned()
    } else {
        format!("{count} changes and outgoing messages wait for the server")
    }
}

/// When an offline account is tried again: "in 30 s", "in 2 min".
fn retry_text(seconds: Option<u64>) -> String {
    match seconds {
        None => "Hermod tries again later".to_owned(),
        Some(seconds) if seconds < 90 => format!("Tries again in {seconds} s"),
        Some(seconds) => format!("Tries again in {} min", seconds.div_ceil(60)),
    }
}

/// Under an account that is offline or whose password was rejected: why, and what to do.
#[component]
fn ConnectionAlert(account: String, connection: Memo<Option<Connection>>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let account = StoredValue::new(account);
    move || {
        match connection.get() {
        Some(Connection {
            state: ConnectionState::AuthFailed,
            ..
        }) => Some(
            view! {
                <div class="account-alert auth-failed" role="status">
                    <Icon icon=icondata::LuKeyRound />
                    <span class="ellipsis">"Password rejected"</span>
                    <button class="link-button" on:click=move |_| ui.request_password(account.get_value())>
                        "Enter password"
                    </button>
                </div>
            }
            .into_any(),
        ),
        Some(Connection {
            state: ConnectionState::Offline,
            retry_seconds,
        }) => Some(
            view! {
                <div class="account-alert offline" role="status" title=retry_text(retry_seconds)>
                    <Icon icon=icondata::LuWifiOff />
                    <span class="ellipsis">"Offline · changes wait"</span>
                    <button
                        class="link-button"
                        on:click=move |_| {
                            leptos::task::spawn_local(async move {
                                ui.report(api::sync_now().await);
                            });
                        }
                    >
                        "Retry"
                    </button>
                </div>
            }
            .into_any(),
        ),
        _ => None,
    }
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
            let actions = expect_context::<FolderActions>();
            let over = RwSignal::new(false);
            let id = mailbox.id;
            let menu_mailbox = mailbox.clone();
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
            let synced = mailbox.synced;
            let account_id = mailbox.account.clone();
            let title = if synced {
                format!("{} · {} messages", entry.label, mailbox.message_count)
            } else {
                format!("{} · not synced: opening it fetches it once", entry.label)
            };
            view! {
                <button
                    class="entry"
                    class:unsynced=!synced
                    class:active=is_open.clone()
                    class:drop-over=move || over.get()
                    aria-current=move || is_open().then_some("page")
                    style=indent
                    title=title
                    on:click=move |_| {
                        ui.choose_mailbox(&mailbox);
                        if !synced {
                            sync_folder(ui, id, account_id.clone());
                        }
                    }
                    aria-haspopup="menu"
                    on:contextmenu={
                        let mailbox = menu_mailbox.clone();
                        move |event| {
                            actions.open_menu(&event, mailbox.account.clone(), Some(mailbox.clone()));
                        }
                    }
                    on:keydown=move |event| {
                        actions
                            .open_menu_from_key(&event, menu_mailbox.account.clone(), Some(menu_mailbox.clone()));
                    }
                    on:dragover=move |event| {
                        if folders::dragging() {
                            event.prevent_default();
                            over.set(true);
                        }
                    }
                    on:dragleave=move |_| over.set(false)
                    on:drop=move |event| {
                        event.prevent_default();
                        over.set(false);
                        folders::drop_messages(ui, id);
                    }
                >
                    <Icon icon />
                    <span class="label ellipsis">{entry.label}</span>
                    {(!synced)
                        .then(|| {
                            view! {
                                <span class="unsynced-mark">
                                    <Icon icon=icondata::LuCloud />
                                </span>
                            }
                        })}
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
    let settings = expect_context::<crate::settings::Settings>();
    let sync_now = move |_| {
        leptos::task::spawn_local(async move {
            ui.report(api::sync_now().await);
        });
    };
    let info = LocalResource::new(api::app_info);
    let summary = move || {
        ui.sync().with(|sync| {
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
                let waiting = ui.password_postponed().get();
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
                aria-label="Keyboard shortcuts"
                data-tooltip="Keyboard shortcuts  ?"
                on:click=move |_| ui.dialog().set(Some(crate::state::Dialog::Shortcuts))
            >
                <Icon icon=icondata::LuKeyboard />
            </button>
            <button
                class="icon-button tooltip-above"
                aria-label="Add account"
                data-tooltip="Add account"
                on:click=move |_| ui.adding_account().set(true)
            >
                <Icon icon=icondata::LuUserPlus />
            </button>
            <button
                class="icon-button tooltip-above"
                class:active=move || settings.open.get()
                aria-label="Settings"
                data-tooltip=format!("Settings  {}", crate::keys::label("Mod+,"))
                on:click=move |_| settings.open.update(|open| *open = !*open)
            >
                <Icon icon=icondata::LuSettings />
            </button>
        </footer>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_and_pending_texts() {
        assert_eq!(connection_badge(None).0, "unknown");
        let rejected = Connection {
            state: ConnectionState::AuthFailed,
            retry_seconds: None,
        };
        assert_eq!(
            connection_badge(Some(rejected)),
            ("auth-failed", "Password rejected")
        );
        assert_eq!(retry_text(Some(30)), "Tries again in 30 s");
        assert_eq!(retry_text(Some(600)), "Tries again in 10 min");
        assert!(pending_text(1).starts_with("1 change "));
        assert!(pending_text(3).starts_with("3 changes "));
    }
}
