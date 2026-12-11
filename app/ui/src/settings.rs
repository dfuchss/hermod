//! The settings view, in place of the message list and reader: General preferences, the
//! accounts (edit, remove), the sender identities with their signatures, security and remote
//! images. Every change is saved at once (forms on their Save button).

use crate::dialog::Modal;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use crate::tauri::call;
use hermod_protocol::{
    AccountSecurity, AccountSummary, AutocryptChoice, DavAccountSummary, Density, GeneralSettings,
    Identity, NewAccount, NewDavAccount, PinnedKey, ProtectionScheme, RevocationChoice,
    SignaturePosition,
};
use leptos::prelude::*;
use serde::Serialize;
use std::cell::Cell;

/// Row height of the message list (`--row-h` in the stylesheet), by density.
const ROW_HEIGHT: i32 = 68;
const COMPACT_ROW_HEIGHT: i32 = 52;

thread_local! {
    static COMPACT: Cell<bool> = const { Cell::new(false) };
    /// The settings of the main window, for code outside the reactive tree (the demo).
    static CURRENT: Cell<Option<Settings>> = const { Cell::new(None) };
}

/// The height of a message list row for the chosen density. Read in a reactive context, it
/// tracks the setting, so the list lays out again as soon as the density changes.
pub(crate) fn row_height() -> i32 {
    let compact = Settings::current().map_or_else(
        || COMPACT.with(Cell::get),
        |settings| {
            settings
                .general
                .with(|general| general.density == Density::Compact)
        },
    );
    if compact {
        COMPACT_ROW_HEIGHT
    } else {
        ROW_HEIGHT
    }
}

/// Whether the settings view is open, and the General preferences the rest of the UI
/// follows (density, mark-read delay).
#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub open: RwSignal<bool>,
    pub general: RwSignal<GeneralSettings>,
}

impl Settings {
    /// Provides the settings and loads the preferences.
    pub(crate) fn provide() -> Self {
        let settings = Self {
            open: RwSignal::new(false),
            general: RwSignal::new(GeneralSettings::default()),
        };
        provide_context(settings);
        CURRENT.with(|current| current.set(Some(settings)));
        leptos::task::spawn_local(async move {
            if let Ok(general) = call::<GeneralSettings>("general_settings", ()).await {
                settings.general.set(general);
            }
        });
        Effect::new(move |_| {
            let compact = settings
                .general
                .with(|general| general.density == Density::Compact);
            COMPACT.with(|cell| cell.set(compact));
        });
        settings
    }

    /// The settings of the main window, once provided.
    pub(crate) fn current() -> Option<Self> {
        CURRENT.with(Cell::get)
    }

    /// The class of the app's root for the density.
    pub(crate) fn density_class(self) -> &'static str {
        match self.general.with(|general| general.density) {
            Density::Comfortable => "app",
            Density::Compact => "app compact",
        }
    }

    /// Seconds an opened message stays unread.
    pub(crate) fn mark_read_seconds(self) -> u32 {
        self.general
            .with_untracked(|general| general.mark_read_seconds)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    General,
    Accounts,
    Identities,
    Security,
    RemoteImages,
}

const SECTIONS: [(Section, &str); 5] = [
    (Section::General, "General"),
    (Section::Accounts, "Accounts"),
    (Section::Identities, "Identities & signatures"),
    (Section::Security, "Security"),
    (Section::RemoteImages, "Remote images"),
];

fn section_icon(section: Section) -> icondata::Icon {
    match section {
        Section::General => icondata::LuSlidersHorizontal,
        Section::Accounts => icondata::LuUsers,
        Section::Identities => icondata::LuSignature,
        Section::Security => icondata::LuShieldCheck,
        Section::RemoteImages => icondata::LuImage,
    }
}

/// The settings view.
#[component]
pub(crate) fn SettingsView() -> impl IntoView {
    let settings = expect_context::<Settings>();
    let section = RwSignal::new(Section::General);
    let tabs = SECTIONS
        .into_iter()
        .map(|(id, label)| {
            let active = move || section.get() == id;
            view! {
                <button class="entry" class:active=active aria-current=move || active().then_some("page") on:click=move |_| section.set(id)>
                    <Icon icon=section_icon(id) />
                    <span class="label">{label}</span>
                </button>
            }
        })
        .collect_view();
    view! {
        <section class="settings" aria-label="Settings">
            <nav class="settings-nav" aria-label="Settings sections">
                <h1>"Settings"</h1>
                {tabs}
            </nav>
            <div class="settings-content">
                <button class="icon-button settings-close" aria-label="Close settings" title="Close (Esc)" on:click=move |_| settings.open.set(false)>
                    <Icon icon=icondata::LuX />
                </button>
                {move || match section.get() {
                    Section::General => view! { <GeneralSection /> }.into_any(),
                    Section::Accounts => view! { <AccountsSection /> }.into_any(),
                    Section::Identities => view! { <IdentitiesSection /> }.into_any(),
                    Section::Security => view! { <SecuritySection /> }.into_any(),
                    Section::RemoteImages => view! {
                        <h2>"Remote images"</h2>
                        <crate::remote_images::RemoteImageList />
                    }.into_any(),
                }}
            </div>
        </section>
    }
}

/// Saves the General preferences and keeps them for the rest of the UI.
fn save_general(ui: Ui, settings: Settings, change: impl FnOnce(&mut GeneralSettings)) {
    let mut general = settings.general.get_untracked();
    change(&mut general);
    settings.general.set(general);
    leptos::task::spawn_local(async move {
        #[derive(Serialize)]
        struct Arguments {
            settings: GeneralSettings,
        }
        ui.report(call::<()>("set_general_settings", Arguments { settings: general }).await);
    });
}

#[component]
fn GeneralSection() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let settings = expect_context::<Settings>();
    let general = settings.general;
    let number = |text: String| text.trim().parse::<u32>().ok();
    view! {
        <h2>"General"</h2>
        <div class="settings-group">
            <SettingRow label="Undo window" hint="How long moves, deletes and sent mail can be taken back; 0 sends at once.">
                <select on:change=move |event| if let Some(seconds) = number(event_target_value(&event)) {
                    save_general(ui, settings, |general| general.undo_seconds = u64::from(seconds));
                }>
                    {[0_u64, 5, 10, 20, 30].into_iter().map(|seconds| view! {
                        <option value=seconds.to_string() selected=move || general.with(|g| g.undo_seconds == seconds)>
                            {if seconds == 0 { "Off".to_owned() } else { format!("{seconds} seconds") }}
                        </option>
                    }).collect_view()}
                </select>
            </SettingRow>
            <SettingRow label="Mark as read" hint="When an opened message counts as read.">
                <select on:change=move |event| if let Some(seconds) = number(event_target_value(&event)) {
                    save_general(ui, settings, |general| general.mark_read_seconds = seconds);
                }>
                    {[0_u32, 2, 5, 10].into_iter().map(|seconds| view! {
                        <option value=seconds.to_string() selected=move || general.with(|g| g.mark_read_seconds == seconds)>
                            {if seconds == 0 { "When opened".to_owned() } else { format!("After {seconds} seconds") }}
                        </option>
                    }).collect_view()}
                </select>
            </SettingRow>
            <SettingRow label="Notifications" hint="A desktop notification for new mail in an inbox.">
                <input type="checkbox" class="switch" prop:checked=move || general.with(|g| g.notifications)
                    on:change=move |event| { let on = event_target_checked(&event); save_general(ui, settings, |g| g.notifications = on); } />
            </SettingRow>
            <SettingRow label="Show HTML" hint="Open mail with an HTML part as HTML; a sender's own choice still wins.">
                <input type="checkbox" class="switch" prop:checked=move || general.with(|g| g.html_by_default)
                    on:change=move |event| { let on = event_target_checked(&event); save_general(ui, settings, |g| g.html_by_default = on); } />
            </SettingRow>
            <GeneralChoices />
        </div>
    }
}

/// Density and signature position: two-way choices.
#[component]
fn GeneralChoices() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let settings = expect_context::<Settings>();
    let general = settings.general;
    let density = move |density: Density, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || general.with(|g| g.density == density).to_string()
                on:click=move |_| save_general(ui, settings, |g| g.density = density)>{label}</button>
        }
    };
    let position = move |position: SignaturePosition, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || general.with(|g| g.signature_position == position).to_string()
                on:click=move |_| save_general(ui, settings, |g| g.signature_position = position)>{label}</button>
        }
    };
    view! {
        <SettingRow label="Density" hint="How many messages the list shows at once.">
            <div class="segmented">
                {density(Density::Comfortable, "Comfortable")}
                {density(Density::Compact, "Compact")}
            </div>
        </SettingRow>
        <SettingRow label="Signature in replies" hint="Where the signature goes in a reply or forward.">
            <div class="segmented">
                {position(SignaturePosition::BelowQuote, "Below the quote")}
                {position(SignaturePosition::AboveQuote, "Above the quote")}
            </div>
        </SettingRow>
    }
}

thread_local! {
    /// The last number given to a setting row, for its ids.
    static ROWS: Cell<u32> = const { Cell::new(0) };
}

/// The ids of a new setting row's label and hint.
fn row_ids() -> (String, String) {
    let number = ROWS.with(|rows| {
        rows.set(rows.get() + 1);
        rows.get()
    });
    (
        format!("setting-{number}-label"),
        format!("setting-{number}-hint"),
    )
}

/// Names the row's control by its label and describes it by its hint, unless it is named
/// already: a screen reader otherwise announces a bare "popup button" or "checkbox".
fn label_control(control: &web_sys::HtmlElement, label: &str, hint: &str) {
    let Ok(Some(field)) = control.query_selector("input, select, textarea") else {
        return;
    };
    if field.has_attribute("aria-label") || field.has_attribute("aria-labelledby") {
        return;
    }
    let _ = field.set_attribute("aria-labelledby", label);
    let _ = field.set_attribute("aria-describedby", hint);
}

#[component]
fn SettingRow(label: &'static str, hint: &'static str, children: Children) -> impl IntoView {
    let (label_id, hint_id) = row_ids();
    let control = NodeRef::<leptos::html::Div>::new();
    let ids = (label_id.clone(), hint_id.clone());
    Effect::new(move |_| {
        if let Some(control) = control.get() {
            label_control(&control, &ids.0, &ids.1);
        }
    });
    view! {
        <div class="setting-row">
            <div class="setting-text">
                <span class="setting-label" id=label_id>{label}</span>
                <span class="hint" id=hint_id>{hint}</span>
            </div>
            <div class="setting-control" node_ref=control>{children()}</div>
        </div>
    }
}

#[derive(Serialize)]
struct AccountArgument<'a> {
    account: &'a str,
}

#[derive(Serialize)]
struct NewAccountArgument<'a> {
    account: &'a NewAccount,
}

#[derive(Serialize)]
struct NewDavArgument<'a> {
    account: &'a NewDavAccount,
}

#[derive(Serialize)]
struct IdArgument<'a> {
    id: &'a str,
}

/// What the accounts section edits or removes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AccountTask {
    Edit(NewAccount),
    EditDav(NewDavAccount),
    Remove(String),
}

#[component]
fn AccountsSection() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let task = RwSignal::new(None::<AccountTask>);
    let dav = LocalResource::new(|| call::<Vec<DavAccountSummary>>("list_dav_accounts", ()));
    let edit = move |account: String| {
        leptos::task::spawn_local(async move {
            let form =
                call::<NewAccount>("account_form", AccountArgument { account: &account }).await;
            if let Some(form) = ui.report(form) {
                task.set(Some(AccountTask::Edit(form)));
            }
        });
    };
    let mail_rows = move || {
        ui.accounts.get().into_iter().map(|account| {
            let (id, remove_id) = (account.id.clone(), account.id.clone());
            view! {
                <AccountRow title=account.id.clone() detail=account_detail(&account)>
                    <button type="button" on:click=move |_| edit(id.clone())>"Edit"</button>
                    <button type="button" class="danger-text" on:click=move |_| task.set(Some(AccountTask::Remove(remove_id.clone())))>"Remove"</button>
                </AccountRow>
            }
        }).collect_view()
    };
    let dav_rows = move || {
        dav.get().and_then(Result::ok).unwrap_or_default().into_iter().map(|account| {
            let (form, remove_id) = (dav_form(&account), account.id.clone());
            view! {
                <AccountRow title=account.id.clone() detail=format!("Contacts & calendars · {}", account.url)>
                    <button type="button" on:click=move |_| task.set(Some(AccountTask::EditDav(form.clone())))>"Edit"</button>
                    <button type="button" class="danger-text" on:click=move |_| task.set(Some(AccountTask::Remove(remove_id.clone())))>"Remove"</button>
                </AccountRow>
            }
        }).collect_view()
    };
    view! {
        <h2>"Accounts"</h2>
        <div class="settings-group">{mail_rows}{dav_rows}</div>
        <button type="button" class="settings-add" on:click=move |_| ui.adding_account().set(true)>
            <Icon icon=icondata::LuUserPlus />"Add account"
        </button>
        <AccountLookup />
        <AccountTaskDialog task dav />
    }
}

/// How adding an account finds server settings.
#[component]
fn AccountLookup() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let settings = expect_context::<Settings>();
    let general = settings.general;
    view! {
        <h3 class="settings-subheading">"Adding accounts"</h3>
        <div class="settings-group">
            <SettingRow
                label="Look up settings in Thunderbird's provider database"
                hint="When your domain publishes no settings, Hermod asks Mozilla's database for them. Mozilla learns the domain, never your address."
            >
                <input type="checkbox" class="switch" aria-label="Look up settings in Thunderbird's provider database"
                    prop:checked=move || general.with(|g| g.provider_database)
                    on:change=move |event| { let on = event_target_checked(&event); save_general(ui, settings, |g| g.provider_database = on); } />
            </SettingRow>
        </div>
    }
}

fn account_detail(account: &AccountSummary) -> String {
    let kind = if account.pop3 { "POP3" } else { "IMAP" };
    match &account.sender {
        Some(sender) => format!("{kind} · {} · {sender}", account.host),
        None => format!("{kind} · {} · reading only", account.host),
    }
}

fn dav_form(account: &DavAccountSummary) -> NewDavAccount {
    NewDavAccount {
        id: account.id.clone(),
        url: account.url.clone(),
        username: account.username.clone(),
        password: String::new(),
        contacts: account.sync_contacts,
        calendars: account.sync_calendars,
    }
}

#[component]
fn AccountRow(title: String, detail: String, children: Children) -> impl IntoView {
    view! {
        <div class="setting-row account-row">
            <div class="setting-text">
                <span class="setting-label">{title}</span>
                <span class="hint ellipsis">{detail}</span>
            </div>
            <div class="setting-control row-buttons">{children()}</div>
        </div>
    }
}

#[component]
fn AccountTaskDialog(
    task: RwSignal<Option<AccountTask>>,
    dav: LocalResource<Result<Vec<DavAccountSummary>, String>>,
) -> impl IntoView {
    let open = Signal::derive(move || task.with(Option::is_some));
    let done = move || {
        task.set(None);
        dav.refetch();
    };
    view! {
        <Modal open on_close=move || task.set(None)>
            {move || match task.get() {
                Some(AccountTask::Edit(form)) => view! { <EditAccount form done /> }.into_any(),
                Some(AccountTask::EditDav(form)) => view! { <EditDavAccount form done /> }.into_any(),
                Some(AccountTask::Remove(id)) => view! { <RemoveAccount id done /> }.into_any(),
                None => ().into_any(),
            }}
        </Modal>
    }
}

/// Runs an account change; reloads the accounts and closes the dialog, or shows the error.
fn run_account_change(
    ui: Ui,
    error: RwSignal<Option<String>>,
    done: impl Fn() + Copy + 'static,
    change: impl std::future::Future<Output = Result<(), String>> + 'static,
) {
    leptos::task::spawn_local(async move {
        match change.await {
            Ok(()) => {
                ui.load_accounts().await;
                ui.notify(NoticeKind::Info, "Account saved");
                done();
            }
            Err(message) => error.set(Some(message)),
        }
    });
}

#[component]
fn EditAccount(form: NewAccount, done: impl Fn() + Copy + Send + Sync + 'static) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let error = RwSignal::new(None::<String>);
    let original = StoredValue::new(form.clone());
    let fields = [
        RwSignal::new(form.host),
        RwSignal::new(form.port.to_string()),
        RwSignal::new(form.username),
        RwSignal::new(String::new()),
        RwSignal::new(form.display_name),
        RwSignal::new(form.email),
        RwSignal::new(form.smtp_host),
        RwSignal::new(form.smtp_port.to_string()),
    ];
    let [
        host,
        port,
        username,
        password,
        display_name,
        email,
        smtp_host,
        smtp_port,
    ] = fields;
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let mut account = original.get_value();
        let (Ok(port), Ok(smtp_port)) = (
            port.get_untracked().trim().parse(),
            smtp_port.get_untracked().trim().parse(),
        ) else {
            error.set(Some("Ports are numbers, e.g. 993".to_owned()));
            return;
        };
        account.host = host.get_untracked();
        account.port = port;
        account.username = username.get_untracked();
        account.password = password.get_untracked();
        account.display_name = display_name.get_untracked();
        account.email = email.get_untracked();
        account.smtp_host = smtp_host.get_untracked();
        account.smtp_port = smtp_port;
        run_account_change(ui, error, done, async move {
            call::<hermod_protocol::AddedAccount>(
                "update_account",
                NewAccountArgument { account: &account },
            )
            .await
            .map(drop)
        });
    };
    view! {
        <form class="dialog-body form" on:submit=submit>
            <DialogHeading icon=icondata::LuUserPen title=format!("Edit {}", form.id) text="A new server or user name syncs the account anew; its drafts and outgoing mail stay." />
            <div class="row-fields">
                <label>"Server" <input required bind:value=host /></label>
                <label>"Port" <input required inputmode="numeric" bind:value=port /></label>
            </div>
            <label>"User name" <input required autocomplete="username" bind:value=username /></label>
            <label>"Password" <input type="password" autocomplete="current-password" placeholder="Unchanged" bind:value=password /></label>
            <div class="row-fields equal">
                <label>"Your name" <input bind:value=display_name /></label>
                <label>"Email address" <input type="email" bind:value=email /></label>
            </div>
            <div class="row-fields">
                <label>"SMTP server" <input bind:value=smtp_host /></label>
                <label>"Port" <input inputmode="numeric" bind:value=smtp_port /></label>
            </div>
            <FormFooter error done action="Save" />
        </form>
    }
}

#[component]
fn EditDavAccount(
    form: NewDavAccount,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let error = RwSignal::new(None::<String>);
    let original = StoredValue::new(form.clone());
    let url = RwSignal::new(form.url);
    let username = RwSignal::new(form.username);
    let password = RwSignal::new(String::new());
    let contacts = RwSignal::new(form.contacts);
    let calendars = RwSignal::new(form.calendars);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let account = NewDavAccount {
            url: url.get_untracked(),
            username: username.get_untracked(),
            password: password.get_untracked(),
            contacts: contacts.get_untracked(),
            calendars: calendars.get_untracked(),
            ..original.get_value()
        };
        run_account_change(ui, error, done, async move {
            let saved = call::<hermod_protocol::AddedDavAccount>(
                "update_dav_account",
                NewDavArgument { account: &account },
            )
            .await
            .map(drop);
            ui.load_calendars().await;
            saved
        });
    };
    view! {
        <form class="dialog-body form" on:submit=submit>
            <DialogHeading icon=icondata::LuCalendarCog title=format!("Edit {}", form.id) text="Address books or calendars switched off are removed from this computer." />
            <label>"Server URL" <input required type="url" bind:value=url /></label>
            <label>"User name" <input required bind:value=username /></label>
            <label>"Password" <input type="password" placeholder="Unchanged" bind:value=password /></label>
            <label class="check"><input type="checkbox" bind:checked=contacts />"Sync address books"</label>
            <label class="check"><input type="checkbox" bind:checked=calendars />"Sync calendars"</label>
            <FormFooter error done action="Save" />
        </form>
    }
}

#[component]
fn RemoveAccount(id: String, done: impl Fn() + Copy + Send + Sync + 'static) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let error = RwSignal::new(None::<String>);
    let target = StoredValue::new(id.clone());
    let confirm = move |_| {
        run_account_change(ui, error, done, async move {
            let id = target.get_value();
            let removed = call::<()>("remove_account", IdArgument { id: &id }).await;
            ui.load_calendars().await;
            removed
        });
    };
    view! {
        <div class="dialog-body">
            <DialogHeading icon=icondata::LuTrash2 warning=true title=format!("Remove {id}?")
                text="Everything Hermod keeps of it on this computer is deleted: its mail, drafts, outgoing mail and password. The mail on the server is not touched." />
            {move || error.get().map(|message| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{message}</p> })}
            <div class="dialog-actions">
                <button type="button" autofocus on:click=move |_| done()>"Cancel"</button>
                <button type="button" class="danger-button" on:click=confirm>"Remove account"</button>
            </div>
        </div>
    }
}

#[component]
fn DialogHeading(
    icon: icondata::Icon,
    #[prop(into)] title: String,
    text: &'static str,
    #[prop(optional)] warning: bool,
) -> impl IntoView {
    view! {
        <div class="dialog-header">
            <div class="dialog-icon" class:warning=warning><Icon icon /></div>
            <div>
                <h3>{title}</h3>
                <p>{text}</p>
            </div>
        </div>
    }
}

#[component]
fn FormFooter(
    error: RwSignal<Option<String>>,
    done: impl Fn() + Copy + Send + Sync + 'static,
    action: &'static str,
) -> impl IntoView {
    view! {
        {move || error.get().map(|message| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{message}</p> })}
        <div class="dialog-actions">
            <button type="button" on:click=move |_| done()>"Cancel"</button>
            <button type="submit" class="primary">{action}</button>
        </div>
    }
}

/// A picker of the accounts that can send (identities) or of every mail account.
#[component]
fn AccountPicker(chosen: RwSignal<String>, sending_only: bool) -> impl IntoView {
    let ui = expect_context::<Ui>();
    Effect::new(move |_| {
        if chosen.with(String::is_empty)
            && let Some(first) = ui.accounts.with(|accounts| {
                accounts
                    .iter()
                    .find(|account| !sending_only || account.sender.is_some())
                    .map(|account| account.id.clone())
            })
        {
            chosen.set(first);
        }
    });
    view! {
        <label class="settings-account">
            "Account"
            <select on:change=move |event| chosen.set(event_target_value(&event))>
                {move || ui.accounts.get().into_iter()
                    .filter(|account| !sending_only || account.sender.is_some())
                    .map(|account| {
                        let id = account.id.clone();
                        view! { <option value=id.clone() selected=move || chosen.with(|c| *c == id)>{account.id.clone()}</option> }
                    })
                    .collect_view()}
            </select>
        </label>
    }
}

#[component]
fn IdentitiesSection() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let account = RwSignal::new(String::new());
    let rows = RwSignal::new(Vec::<Identity>::new());
    Effect::new(move |_| {
        let id = account.get();
        let identities = ui.accounts.with(|accounts| {
            accounts
                .iter()
                .find(|summary| summary.id == id)
                .map(|summary| summary.identities.clone())
        });
        rows.set(identities.unwrap_or_default());
    });
    let error = RwSignal::new(None::<String>);
    let save = move |_| {
        let (id, identities) = (account.get_untracked(), rows.get_untracked());
        leptos::task::spawn_local(async move {
            #[derive(Serialize)]
            struct Arguments<'a> {
                account: &'a str,
                identities: &'a [Identity],
            }
            match call::<()>(
                "set_identities",
                Arguments {
                    account: &id,
                    identities: &identities,
                },
            )
            .await
            {
                Ok(()) => {
                    error.set(None);
                    ui.load_accounts().await;
                    ui.notify(NoticeKind::Info, "Identities saved");
                }
                Err(message) => error.set(Some(message)),
            }
        });
    };
    view! {
        <h2>"Identities & signatures"</h2>
        <p class="hint">"The addresses an account sends from. A reply comes from the address the mail was sent to; new mail from the default. Signatures are Markdown and, in signed or encrypted mail, protected with the rest."</p>
        <AccountPicker chosen=account sending_only=true />
        <div class="identity-list">
            {move || (0..rows.with(Vec::len)).map(|index| view! { <IdentityCard rows index /> }).collect_view()}
        </div>
        {move || error.get().map(|message| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{message}</p> })}
        <div class="settings-actions">
            <button type="button" on:click=move |_| rows.update(|rows| rows.push(Identity::default()))>
                <Icon icon=icondata::LuPlus />"Add address"
            </button>
            <button type="button" class="primary" on:click=save disabled=move || account.with(String::is_empty)>"Save identities"</button>
        </div>
    }
}

#[component]
fn IdentityCard(rows: RwSignal<Vec<Identity>>, index: usize) -> impl IntoView {
    let field = move |read: fn(&Identity) -> String| {
        move || rows.with(|rows| rows.get(index).map_or_default(read))
    };
    let edit = move |write: fn(&mut Identity, String)| {
        move |event: leptos::ev::Event| {
            let value = event_target_value(&event);
            rows.update(|rows| {
                if let Some(identity) = rows.get_mut(index) {
                    write(identity, value);
                }
            });
        }
    };
    let make_default = move |_| {
        rows.update(|rows| {
            for (at, identity) in rows.iter_mut().enumerate() {
                identity.default = at == index;
            }
        });
    };
    let is_default =
        move || rows.with(|rows| rows.get(index).is_some_and(|identity| identity.default));
    view! {
        <div class="identity-card form">
            <div class="row-fields equal">
                <label>"Name" <input prop:value=field(|i| i.name.clone().unwrap_or_default()) on:input=edit(|i, v| i.name = Some(v)) /></label>
                <label>"Email address" <input type="email" required prop:value=field(|i| i.email.clone()) on:input=edit(|i, v| i.email = v) /></label>
            </div>
            <label>"Signature"
                <textarea rows="3" placeholder="Ada Lovelace · Analytical Engines Ltd." prop:value=field(|i| i.signature.clone().unwrap_or_default()) on:input=edit(|i, v| i.signature = Some(v))></textarea>
            </label>
            <div class="identity-footer">
                <label class="check"><input type="radio" name="identity-default" prop:checked=is_default on:change=make_default />"Default for new mail"</label>
                <button type="button" class="danger-text" on:click=move |_| rows.update(|rows| { if index < rows.len() { rows.remove(index); } })>"Remove"</button>
            </div>
        </div>
    }
}

#[component]
fn SecuritySection() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let account = RwSignal::new(String::new());
    let security = RwSignal::new(None::<AccountSecurity>);
    Effect::new(move |_| {
        let id = account.get();
        if id.is_empty() {
            return;
        }
        leptos::task::spawn_local(async move {
            let loaded =
                call::<AccountSecurity>("account_security", AccountArgument { account: &id }).await;
            security.set(ui.report(loaded));
        });
    });
    view! {
        <h2>"Security"</h2>
        <AccountPicker chosen=account sending_only=false />
        <Show when=move || security.with(Option::is_some)>
            <SecurityControls account security />
        </Show>
        <PinnedKeys />
    }
}

/// Changes the security settings of `account` and saves them.
fn save_security(
    ui: Ui,
    account: RwSignal<String>,
    security: RwSignal<Option<AccountSecurity>>,
    change: impl FnOnce(&mut AccountSecurity),
) {
    let Some(mut changed) = security.get_untracked() else {
        return;
    };
    change(&mut changed);
    security.set(Some(changed.clone()));
    let id = account.get_untracked();
    leptos::task::spawn_local(async move {
        #[derive(Serialize)]
        struct Arguments<'a> {
            account: &'a str,
            security: AccountSecurity,
        }
        let arguments = Arguments {
            account: &id,
            security: changed,
        };
        ui.report(call::<()>("set_account_security", arguments).await);
    });
}

#[component]
fn SecurityControls(
    account: RwSignal<String>,
    security: RwSignal<Option<AccountSecurity>>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let set = move |change: fn(&mut AccountSecurity, bool), on: bool| {
        save_security(ui, account, security, |s| change(s, on));
    };
    let read = move |get: fn(&AccountSecurity) -> bool| {
        move || security.with(|s| s.as_ref().is_some_and(get))
    };
    let scheme = move |scheme: ProtectionScheme| {
        view! {
            <button type="button" aria-pressed=move || security.with(|s| s.as_ref().is_some_and(|s| s.scheme == scheme)).to_string()
                on:click=move |_| save_security(ui, account, security, |s| s.scheme = scheme)>{scheme.label()}</button>
        }
    };
    let autocrypt = move |event| {
        let choice = match event_target_value(&event).as_str() {
            "off" => AutocryptChoice::Off,
            "mutual" => AutocryptChoice::Mutual,
            _ => AutocryptChoice::On,
        };
        save_security(ui, account, security, |s| s.autocrypt = choice);
    };
    let is_autocrypt = move |choice: AutocryptChoice| {
        security.with(|s| s.as_ref().is_some_and(|s| s.autocrypt == choice))
    };
    view! {
        <div class="settings-group">
            <SettingRow label="Protection scheme" hint="Used for new mail when the recipients' keys do not decide it.">
                <div class="segmented">{scheme(ProtectionScheme::OpenPgp)}{scheme(ProtectionScheme::Smime)}</div>
            </SettingRow>
            <SettingRow label="Sign new mail" hint="New messages start signed.">
                <input type="checkbox" class="switch" prop:checked=read(|s| s.sign_by_default)
                    on:change=move |event| set(|s, on| s.sign_by_default = on, event_target_checked(&event)) />
            </SettingRow>
            <SettingRow label="Encrypt new mail" hint="New messages start encrypted.">
                <input type="checkbox" class="switch" prop:checked=read(|s| s.encrypt_by_default)
                    on:change=move |event| set(|s, on| s.encrypt_by_default = on, event_target_checked(&event)) />
            </SettingRow>
            <SettingRow label="Autocrypt" hint="Send your key along and use the keys others send.">
                <select on:change=autocrypt>
                    <option value="off" selected=move || is_autocrypt(AutocryptChoice::Off)>"Off"</option>
                    <option value="on" selected=move || is_autocrypt(AutocryptChoice::On)>"On"</option>
                    <option value="mutual" selected=move || is_autocrypt(AutocryptChoice::Mutual)>"On, prefer encryption"</option>
                </select>
            </SettingRow>
            <SettingRow label="Check DKIM" hint="Verify the sending domain of received mail (asks DNS).">
                <input type="checkbox" class="switch" prop:checked=read(|s| s.check_dkim)
                    on:change=move |event| set(|s, on| s.check_dkim = on, event_target_checked(&event)) />
            </SettingRow>
            <SettingRow label="Certificate revocation" hint="Online checks ask the certificate authority, which learns whose mail you read.">
                <input type="checkbox" class="switch" prop:checked=read(|s| s.revocation == RevocationChoice::Online)
                    on:change=move |event| set(|s, on| s.revocation = if on { RevocationChoice::Online } else { RevocationChoice::Offline }, event_target_checked(&event)) />
            </SettingRow>
        </div>
    }
}

#[component]
fn PinnedKeys() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let pins = LocalResource::new(|| call::<Vec<PinnedKey>>("pinned_keys", ()));
    let forgetting = RwSignal::new(None::<PinnedKey>);
    let rows = move || {
        pins.get().and_then(Result::ok).unwrap_or_default().into_iter().map(|pin| {
            let shown = pin.clone();
            view! {
                <div class="setting-row pin-row">
                    <div class="setting-text">
                        <span class="setting-label">{pin.address.clone()}</span>
                        <span class="hint mono ellipsis">{format!("{} · {}", pin.scheme.label(), group_fingerprint(&pin.fingerprint))}</span>
                    </div>
                    <button type="button" on:click=move |_| forgetting.set(Some(shown.clone()))>"Forget pin"</button>
                </div>
            }
        }).collect_view()
    };
    let forget = move |_| {
        let Some(pin) = forgetting.get_untracked() else {
            return;
        };
        leptos::task::spawn_local(async move {
            #[derive(Serialize)]
            struct Arguments<'a> {
                scheme: ProtectionScheme,
                address: &'a str,
            }
            ui.report(
                call::<()>(
                    "forget_pinned_key",
                    Arguments {
                        scheme: pin.scheme,
                        address: &pin.address,
                    },
                )
                .await,
            );
            forgetting.set(None);
            pins.refetch();
        });
    };
    view! {
        <h3 class="settings-subheading">"Pinned recipient keys"</h3>
        <p class="hint">"The key first used for an address is pinned: a different one is flagged before mail is encrypted to it."</p>
        <div class="settings-group">
            <Show when=move || pins.get().and_then(Result::ok).is_some_and(|pins| !pins.is_empty())
                fallback=|| view! { <p class="hint empty-hint">"No pinned keys yet."</p> }>
                {rows}
            </Show>
        </div>
        <Modal open=Signal::derive(move || forgetting.with(Option::is_some)) on_close=move || forgetting.set(None)>
            <div class="dialog-body">
                <DialogHeading icon=icondata::LuKeyRound warning=true title="Forget this pin?"
                    text="The next key used for this address is trusted without a warning, even one an attacker slipped in. Only forget a pin after checking the new key with its owner." />
                <div class="dialog-actions">
                    <button type="button" autofocus on:click=move |_| forgetting.set(None)>"Cancel"</button>
                    <button type="button" class="danger-button" on:click=forget>"Forget pin"</button>
                </div>
            </div>
        </Modal>
    }
}

/// A fingerprint in groups of four: `ABCD 1234 …`.
fn group_fingerprint(fingerprint: &str) -> String {
    fingerprint
        .chars()
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|chunk| chunk.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_row_gets_its_own_label_and_hint() {
        let (first_label, first_hint) = row_ids();
        let (second_label, _) = row_ids();
        assert_ne!(first_label, second_label);
        assert_ne!(first_label, first_hint);
    }

    #[test]
    fn fingerprints_are_grouped_and_rows_follow_the_density() {
        assert_eq!(group_fingerprint("ABCD1234EF"), "ABCD 1234 EF");
        assert_eq!(row_height(), ROW_HEIGHT);
        COMPACT.with(|compact| compact.set(true));
        assert_eq!(row_height(), COMPACT_ROW_HEIGHT);
        COMPACT.with(|compact| compact.set(false));
    }

    #[test]
    fn row_height_follows_the_density_signal_at_once() {
        let settings = Settings {
            open: RwSignal::new(false),
            general: RwSignal::new(GeneralSettings::default()),
        };
        CURRENT.with(|current| current.set(Some(settings)));
        let height = Memo::new(move |_| row_height());
        assert_eq!(height.get_untracked(), ROW_HEIGHT);
        settings
            .general
            .update(|general| general.density = Density::Compact);
        assert_eq!(height.get_untracked(), COMPACT_ROW_HEIGHT);
        CURRENT.with(|current| current.set(None));
    }
}
