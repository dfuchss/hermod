//! The sidebar: the logo, the compose button, each account with its (collapsible) mailbox tree,
//! and a footer with the sync state, Sync now, the switches between mail, calendar and
//! contacts, Help and Settings.

use crate::api;
use crate::folders::{FolderActions, FolderMenu};
use crate::icon::Icon;
use crate::message_drag::{self, DropTarget};
use crate::state::{Connection, Screen, Ui};
use crate::status::{self, AccountStatus};
use crate::tree::{Row, collapse_key, mailbox_tree, visible_rows};
use hermod_protocol::{AccountSummary, ConnectionState, DavAccountSummary, MailboxSummary};
use icondata::Icon as IconData;
use leptos::prelude::*;
use std::collections::HashSet;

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

#[component]
pub(crate) fn Sidebar() -> impl IntoView {
    let ui = expect_context::<Ui>();
    provide_context(FolderActions::new());
    provide_context(Collapsed::load());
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
    let collapsed = expect_context::<Collapsed>();
    let account_id = StoredValue::new(account.id.clone());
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
    let menu_account = account.id.clone();
    view! {
        <section class="account">
            <button
                class="account-header"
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
                        let account = account_id.get_value();
                        collapsed
                            .0
                            .with(|set| visible_rows(&account, entries.get(), set))
                            .into_iter()
                            .map(|row| view! { <li><Entry row account=account.clone() /></li> })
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

/// The folders the user collapsed, by `collapse_key`; kept in the webview's local storage so
/// they stay collapsed after a restart.
#[derive(Clone, Copy)]
struct Collapsed(RwSignal<HashSet<String>>);

const COLLAPSED_FOLDERS: &str = "hermod.collapsed-folders";

fn storage() -> Option<web_sys::Storage> {
    web_sys::window().and_then(|window| window.local_storage().ok().flatten())
}

impl Collapsed {
    fn load() -> Self {
        let keys: HashSet<String> = storage()
            .and_then(|storage| storage.get_item(COLLAPSED_FOLDERS).ok().flatten())
            .map_or_default(|text| text.split('\n').map(str::to_owned).collect());
        Self(RwSignal::new(keys))
    }

    fn toggle(self, key: &str, collapse: bool) {
        self.0.update(|keys| {
            if collapse {
                keys.insert(key.to_owned());
            } else {
                keys.remove(key);
            }
        });
        if let Some(storage) = storage() {
            let mut keys: Vec<String> = self.0.with(|keys| keys.iter().cloned().collect());
            keys.sort();
            let _ = storage.set_item(COLLAPSED_FOLDERS, &keys.join("\n"));
        }
    }
}

/// The unread count of a row: its own, or with the folders inside while they are hidden.
fn row_unread(row: &Row) -> u64 {
    if row.collapsed {
        row.unread_inside
    } else {
        row.entry
            .mailbox
            .as_ref()
            .map_or(0, |mailbox| mailbox.unread_count)
    }
}

/// The chevron of a folder with folders inside; a click on it does not choose the folder.
#[component]
fn Twisty(collapsed: bool, on_toggle: impl Fn() + 'static) -> impl IntoView {
    view! {
        <span
            class="twisty"
            class:collapsed=collapsed
            title=if collapsed { "Expand" } else { "Collapse" }
            on:click=move |event| {
                event.stop_propagation();
                on_toggle();
            }
        >
            <Icon icon=icondata::LuChevronDown />
        </span>
    }
}

/// Left collapses and right expands a folder with folders inside, as in a tree.
fn arrow_toggle(event: &web_sys::KeyboardEvent, row: &Row, toggle: impl Fn(bool)) {
    if !row.has_children {
        return;
    }
    match event.key().as_str() {
        "ArrowLeft" if !row.collapsed => toggle(true),
        "ArrowRight" if row.collapsed => toggle(false),
        _ => return,
    }
    event.prevent_default();
}

#[component]
fn Entry(row: Row, account: String) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let collapsed = expect_context::<Collapsed>();
    let indent = format!("--depth: {}", row.entry.depth);
    let key = collapse_key(&account, &row.entry);
    let toggle = {
        let key = key.clone();
        move |collapse: bool| collapsed.toggle(&key, collapse)
    };
    let unread = row_unread(&row);
    let expanded = row.has_children.then(|| (!row.collapsed).to_string());
    let twisty = row.has_children.then(|| {
        let toggle = toggle.clone();
        let is_collapsed = row.collapsed;
        view! { <Twisty collapsed=is_collapsed on_toggle=move || toggle(!is_collapsed) /> }
    });
    let pill = (unread > 0).then(|| {
        view! {
            <span class="pill" aria-label=format!("{unread} unread")>
                {unread}
            </span>
        }
    });
    let entry = row.entry.clone();
    match entry.mailbox {
        None => {
            let is_collapsed = row.collapsed;
            view! {
                <button
                    class="entry parent"
                    style=indent
                    aria-expanded=expanded
                    on:click={
                        let toggle = toggle.clone();
                        move |_| toggle(!is_collapsed)
                    }
                    on:keydown=move |event| arrow_toggle(&event, &row, &toggle)
                >
                    <Icon icon=icondata::LuFolder />
                    <span class="label ellipsis">{entry.label}</span>
                    {pill}
                    {twisty}
                </button>
            }
            .into_any()
        }
        Some(mailbox) => {
            let actions = expect_context::<FolderActions>();
            let target = expect_context::<DropTarget>();
            let id = mailbox.id;
            let menu_mailbox = mailbox.clone();
            let account = mailbox.account.clone();
            let name = mailbox.name.clone();
            let is_open = {
                let (account, name) = (account.clone(), name.clone());
                move || {
                    ui.query.with(String::is_empty)
                        && ui
                            .mailbox
                            .with(|open| open.as_ref().is_some_and(|open| open.is(&account, &name)))
                }
            };
            // Messages dragged here from the list: from this folder, or another account's, they
            // cannot move here.
            let drag_over = move |event: web_sys::DragEvent| {
                let here = ui.query.with_untracked(String::is_empty)
                    && ui.mailbox.with_untracked(|open| {
                        open.as_ref().is_some_and(|open| open.is(&account, &name))
                    });
                message_drag::over(&event, target, id, &account, here);
            };
            let icon = mailbox_icon(&mailbox);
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
                    class:drop-over=move || target.is(id)
                    aria-current=move || is_open().then_some("page")
                    aria-expanded=expanded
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
                        arrow_toggle(&event, &row, &toggle);
                        actions
                            .open_menu_from_key(&event, menu_mailbox.account.clone(), Some(menu_mailbox.clone()));
                    }
                    on:dragenter=drag_over.clone()
                    on:dragover=drag_over
                    on:dragleave=move |_| message_drag::leave(target, id)
                    on:drop=move |event| message_drag::drop_on(ui, &event, target, id)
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
                    {pill}
                    {twisty}
                </button>
            }
            .into_any()
        }
    }
}

/// The footer: the sync state with Sync now (and a password that waits), then the switches
/// between mail, calendar and contacts, Help and Settings.
#[component]
fn SidebarFooter() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let sync_now = move |_| {
        leptos::task::spawn_local(async move {
            ui.report(api::sync_now().await);
        });
    };
    view! {
        <footer class="sidebar-footer" class:mail-only=move || !has_other_screens(ui)>
            <div class="footer-row">
                <SyncStatus />
                <PasswordWaiting />
                <button
                    class="icon-button tooltip-above"
                    aria-label="Sync now"
                    data-tooltip="Sync now"
                    on:click=sync_now
                    disabled=move || ui.accounts.with(Vec::is_empty)
                >
                    <Icon icon=icondata::LuRefreshCw />
                </button>
            </div>
            <div class="footer-row">
                <ScreenSwitch />
                <crate::help::HelpButton />
                <button
                    class="icon-button tooltip-above"
                    class:active=move || ui.screen().get() == Screen::Settings
                    aria-label="Settings"
                    aria-pressed=move || (ui.screen().get() == Screen::Settings).to_string()
                    data-tooltip=format!("Settings  {}", crate::keys::label("Mod+,"))
                    on:click=move |_| ui.toggle_settings()
                >
                    <Icon icon=icondata::LuSettings />
                </button>
            </div>
        </footer>
    }
}

/// The key of an account whose password request the user put off ("Later").
#[component]
fn PasswordWaiting() -> impl IntoView {
    let ui = expect_context::<Ui>();
    move || {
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
    }
}

/// Whether calendars or contacts exist, so that there is more than mail to switch to.
fn has_other_screens(ui: Ui) -> bool {
    ui.calendars().with(|calendars| !calendars.is_empty()) || has_contacts(ui)
}

/// Whether there is something for the Contacts screen: an address book of a DAV account, a
/// contact in Local, or the screen is open (Local is always there, but empty it alone keeps the
/// footer to mail).
fn has_contacts(ui: Ui) -> bool {
    ui.screen().get() == Screen::Contacts
        || ui.address_books().with(|books| {
            books
                .iter()
                .any(|book| !book.local || book.contact_count > 0)
        })
}

/// Switches between mail, calendar and contacts: calendar once a DAV account synced calendars,
/// contacts once there are any (see `has_contacts`), so the switches are there only then.
#[component]
fn ScreenSwitch() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let calendar = move || ui.calendars().with(|calendars| !calendars.is_empty());
    let contacts = move || has_contacts(ui);
    let switch = move |screen: Screen, icon: IconData, label: &'static str, key: &'static str| {
        let active = move || ui.screen().get() == screen;
        let tooltip = format!("{label}  {}", crate::keys::label(key));
        view! {
            <button
                class:active=active
                aria-current=move || active().then_some("page")
                aria-label=label
                data-tooltip=tooltip
                on:click=move |_| ui.show(screen)
            >
                <Icon icon />
            </button>
        }
    };
    view! {
        <Show when=move || has_other_screens(ui)>
            <div class="screen-switch" role="group" aria-label="Mail, calendar and contacts">
                {switch(Screen::Mail, icondata::LuMail, "Mail", "Mod+1")}
                <Show when=calendar>{switch(Screen::Calendar, icondata::LuCalendarDays, "Calendar", "Mod+2")}</Show>
                <Show when=contacts>{switch(Screen::Contacts, icondata::LuContact, "Contacts", "Mod+3")}</Show>
            </div>
        </Show>
    }
}

/// One line on the sync state of all accounts; the details per account are its tooltip.
#[component]
fn SyncStatus() -> impl IntoView {
    let ui = expect_context::<Ui>();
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
    move || {
        let (class, icon, text, details) = summary();
        let text = if text.is_empty() { version() } else { text };
        let tooltip = if details.is_empty() {
            version()
        } else {
            format!("{details}\n{}", version())
        };
        view! {
            <div class=class role="status" title=tooltip>
                <Icon icon />
                <span class="ellipsis">{text}</span>
            </div>
        }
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
