//! The settings view, in place of the message list and reader: General preferences, the
//! accounts (edit, remove), the sender identities, the named signatures, rules, storage
//! (`storage.rs`), security and remote images. Every change is saved at once (forms on their Save button).

use crate::account_edit::{EditAccount, EditDavAccount, run_account_change};
use crate::dav_collections::DavCollectionLists;
use crate::dialog::Modal;
use crate::icon::Icon;
use crate::key_setup::{KeyBackup, KeySetupDialog, SmimeImport, key_summary};
use crate::signatures::SignatureSelect;
use crate::state::{NoticeKind, Ui};
use crate::tauri::call;
use crate::technical_text::technical_text;
use hermod_protocol::{
    AccountSecurity, AccountSummary, AutocryptMode, CalendarView, DavAccountSummary, Density,
    GeneralSettings, Identity, MailLayout, MessageSort, MoveDirection, NewAccount, NewDavAccount,
    OwnKey, OwnKeys, PinnedKey, ProtectionScheme, RemovalProgress, RemovalStep, RevocationChoice,
    Signature, SignaturePosition,
};
use leptos::prelude::*;
use std::cell::Cell;
use std::rc::Rc;
use wasm_bindgen::JsCast;

/// Row height of the message list (`--row-h` in the stylesheet), by layout and density: two
/// lines beside the reader, one line above it.
const ROW_HEIGHT: i32 = 68;
const COMPACT_ROW_HEIGHT: i32 = 52;
const LINE_ROW_HEIGHT: i32 = 36;
const COMPACT_LINE_ROW_HEIGHT: i32 = 28;

thread_local! {
    /// The mail layout saves: whether one is on its way, and the latest wanted after it.
    static LAYOUT_SAVES: std::cell::RefCell<LayoutSaves> = std::cell::RefCell::default();
    /// The row height of the last settings seen, for code outside the reactive tree.
    static ROW: Cell<i32> = const { Cell::new(LINE_ROW_HEIGHT) };
    /// The settings of the main window, for code outside the reactive tree (the demo).
    static CURRENT: Cell<Option<Settings>> = const { Cell::new(None) };
}

/// The row height `general` asks for.
fn row_height_of(general: &GeneralSettings) -> i32 {
    match (general.mail_layout, general.density) {
        (MailLayout::Columns, Density::Comfortable) => ROW_HEIGHT,
        (MailLayout::Columns, Density::Compact) => COMPACT_ROW_HEIGHT,
        (MailLayout::Stacked, Density::Comfortable) => LINE_ROW_HEIGHT,
        (MailLayout::Stacked, Density::Compact) => COMPACT_LINE_ROW_HEIGHT,
    }
}

/// The height of a message list row for the chosen layout and density. Read in a reactive
/// context, it tracks the settings, so the list lays out again as soon as either changes.
pub(crate) fn row_height() -> i32 {
    Settings::current().map_or_else(
        || ROW.with(Cell::get),
        |settings| settings.general.with(row_height_of),
    )
}

/// The General preferences the rest of the UI follows (density, mark-read delay, the intro).
/// Whether the settings are shown is [`Ui::screen`].
#[derive(Clone, Copy)]
pub(crate) struct Settings {
    /// The preferences were read from the backend (before that, `general` holds defaults).
    pub loaded: RwSignal<bool>,
    /// The view opens on the Rules section (the demo's `rules` view).
    pub rules_first: RwSignal<bool>,
    pub general: RwSignal<GeneralSettings>,
}

impl Settings {
    /// Provides the settings and loads the preferences.
    pub(crate) fn provide() -> Self {
        let settings = Self {
            loaded: RwSignal::new(false),
            rules_first: RwSignal::new(false),
            general: RwSignal::new(GeneralSettings::default()),
        };
        provide_context(settings);
        CURRENT.with(|current| current.set(Some(settings)));
        leptos::task::spawn_local(settings.reload());
        Effect::new(move |_| {
            let height = settings.general.with(row_height_of);
            ROW.with(|cell| cell.set(height));
        });
        settings
    }

    /// Reads the preferences from the backend: at the start, and after an import took over
    /// other ones (else the next change would save the old ones back over them).
    pub(crate) async fn reload(self) {
        if let Ok(general) = call::<GeneralSettings>("general_settings", ()).await {
            let _ = self.general.try_set(general);
            let _ = self.loaded.try_set(true);
        }
    }

    /// The settings of the main window, once provided.
    pub(crate) fn current() -> Option<Self> {
        CURRENT.with(Cell::get)
    }

    /// The class of the app's root for the density and the mail layout.
    pub(crate) fn app_class(self) -> &'static str {
        self.general
            .with(|general| match (general.density, general.mail_layout) {
                (Density::Comfortable, MailLayout::Columns) => "app",
                (Density::Compact, MailLayout::Columns) => "app compact",
                (Density::Comfortable, MailLayout::Stacked) => "app stacked",
                (Density::Compact, MailLayout::Stacked) => "app compact stacked",
            })
    }

    /// Whether the message list sits above the reader.
    pub(crate) fn stacked(self) -> bool {
        self.general
            .with(|general| general.mail_layout == MailLayout::Stacked)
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
    Signatures,
    Rules,
    Storage,
    Security,
    RemoteImages,
}

const SECTIONS: [(Section, &str); 8] = [
    (Section::General, "General"),
    (Section::Accounts, "Accounts"),
    (Section::Identities, "Identities"),
    (Section::Signatures, "Signatures"),
    (Section::Rules, "Rules"),
    (Section::Storage, "Storage"),
    (Section::Security, "Security"),
    (Section::RemoteImages, "Remote images"),
];

fn section_icon(section: Section) -> icondata::Icon {
    match section {
        Section::General => icondata::LuSlidersHorizontal,
        Section::Accounts => icondata::LuUsers,
        Section::Identities => icondata::LuAtSign,
        Section::Signatures => icondata::LuSignature,
        Section::Rules => icondata::LuListFilter,
        Section::Storage => icondata::LuHardDrive,
        Section::Security => icondata::LuShieldCheck,
        Section::RemoteImages => icondata::LuImage,
    }
}

/// The settings view.
#[component]
pub(crate) fn SettingsView() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let settings = expect_context::<Settings>();
    let first = if settings.rules_first.get_untracked() {
        Section::Rules
    } else {
        Section::General
    };
    let section = RwSignal::new(first);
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
                <button class="icon-button settings-close" aria-label="Close settings" title="Close (Esc)" on:click=move |_| ui.close_settings()>
                    <Icon icon=icondata::LuX />
                </button>
                {move || match section.get() {
                    Section::General => view! { <GeneralSection /> }.into_any(),
                    Section::Accounts => view! { <AccountsSection /> }.into_any(),
                    Section::Identities => view! { <IdentitiesSection /> }.into_any(),
                    Section::Signatures => view! { <crate::signatures::SignaturesSection /> }.into_any(),
                    Section::Rules => view! { <crate::rules::RulesSection /> }.into_any(),
                    Section::Storage => view! { <crate::storage::StorageSection /> }.into_any(),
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
pub(crate) fn save_general(ui: Ui, settings: Settings, change: impl FnOnce(&mut GeneralSettings)) {
    let mut general = settings.general.get_untracked();
    change(&mut general);
    settings.general.set(general);
    leptos::task::spawn_local(async move {
        ui.report(set_general_settings(general).await);
    });
}

/// The mail layout, the list height above the reader, the sidebar width and the order of the
/// message list, as `set_mail_layout` saves them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MailLayoutSave {
    layout: MailLayout,
    list_height: Option<u32>,
    sidebar_width: Option<u32>,
    message_sort: MessageSort,
}

/// One save at a time: a save asked for while one is on its way waits, and only the latest
/// of those is sent, so the file never ends with an older value. A failed save puts back what
/// the file holds, so the screen never shows a layout that is not saved (and the same choice
/// is tried again when made again).
#[derive(Default)]
struct LayoutSaves {
    busy: bool,
    pending: Option<MailLayoutSave>,
    /// What the file holds, as far as known: the last save that went through, or the values
    /// read before the first one.
    saved: Option<MailLayoutSave>,
}

impl LayoutSaves {
    /// Takes `wanted` in (`before`: the values shown until now); true if it is to be sent now.
    fn ask(&mut self, wanted: MailLayoutSave, before: MailLayoutSave) -> bool {
        self.saved.get_or_insert(before);
        if self.busy {
            self.pending = Some(wanted);
            false
        } else {
            self.busy = true;
            true
        }
    }

    /// The save of `sent` finished (`ok`: it went through): the one to send next, and the
    /// values to show again if it failed and nothing newer follows.
    fn done(
        &mut self,
        sent: MailLayoutSave,
        ok: bool,
    ) -> (Option<MailLayoutSave>, Option<MailLayoutSave>) {
        if ok {
            self.saved = Some(sent);
        }
        let next = self.pending.take();
        self.busy = next.is_some();
        let restore = if ok || next.is_some() {
            None
        } else {
            self.saved
        };
        (next, restore)
    }
}

impl MailLayoutSave {
    fn of(general: &GeneralSettings) -> Self {
        Self {
            layout: general.mail_layout,
            list_height: general.stacked_list_height,
            sidebar_width: general.sidebar_width,
            message_sort: general.message_sort,
        }
    }
}

/// Changes the mail layout, the list height, the sidebar width or the order of the message
/// list and saves just those (never the rest of the General preferences, which may have
/// changed elsewhere since they were read). Nothing is written when nothing changed.
pub(crate) fn save_layout(ui: Ui, settings: Settings, change: impl FnOnce(&mut GeneralSettings)) {
    let before = settings.general.get_untracked();
    let mut general = before;
    change(&mut general);
    if general == before {
        return;
    }
    settings.general.set(general);
    let wanted = MailLayoutSave::of(&general);
    let first =
        LAYOUT_SAVES.with(|saves| saves.borrow_mut().ask(wanted, MailLayoutSave::of(&before)));
    if !first {
        return;
    }
    leptos::task::spawn_local(async move {
        let mut next = Some(wanted);
        while let Some(save) = next {
            let saved = set_mail_layout(
                save.layout,
                save.list_height,
                save.sidebar_width,
                save.message_sort,
            )
            .await;
            let ok = ui.report(saved).is_some();
            let (following, restore) = LAYOUT_SAVES.with(|saves| saves.borrow_mut().done(save, ok));
            if let Some(restore) = restore {
                settings.general.update(|general| {
                    general.mail_layout = restore.layout;
                    general.stacked_list_height = restore.list_height;
                    general.sidebar_width = restore.sidebar_width;
                    general.message_sort = restore.message_sort;
                });
            }
            next = following;
        }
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
                    {move || with_current(&[0, 5, 10, 20, 30], general.with(|g| g.undo_seconds)).into_iter().map(|seconds| view! {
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
                    {move || with_current(&[0, 2, 5, 10], general.with(|g| g.mark_read_seconds)).into_iter().map(|seconds| view! {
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
            <SettingRow label="Event reminders" hint="A desktop notification when a reminder of a calendar event is due.">
                <input type="checkbox" class="switch" prop:checked=move || general.with(|g| g.reminders)
                    on:change=move |event| { let on = event_target_checked(&event); save_general(ui, settings, |g| g.reminders = on); } />
            </SettingRow>
            <SettingRow label="Show HTML" hint="Open mail with an HTML part as HTML; a sender's own choice still wins.">
                <input type="checkbox" class="switch" prop:checked=move || general.with(|g| g.html_by_default)
                    on:change=move |event| { let on = event_target_checked(&event); save_general(ui, settings, |g| g.html_by_default = on); } />
            </SettingRow>
            <GeneralChoices />
            <crate::desktop_entry::DesktopEntryRow />
            <crate::mail_app::MailAppRow />
        </div>
    }
}

/// The `offered` choices with the `current` one among them, in order: a value set in the
/// accounts file by hand is shown (and kept) rather than none.
fn with_current<T: Copy + Ord>(offered: &[T], current: T) -> Vec<T> {
    let mut choices = offered.to_vec();
    if !choices.contains(&current) {
        choices.push(current);
        choices.sort_unstable();
    }
    choices
}

/// Density, mail layout, All unread, calendar view and signature position: choices of a few.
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
    let layout = move |choice: MailLayout, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || general.with(|g| g.mail_layout == choice).to_string()
                on:click=move |_| save_layout(ui, settings, |g| g.mail_layout = choice)>{label}</button>
        }
    };
    let calendar_view = move |choice: CalendarView, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || general.with(|g| g.calendar_view == choice).to_string()
                on:click=move |_| save_general(ui, settings, |g| g.calendar_view = choice)>{label}</button>
        }
    };
    view! {
        <SettingRow label="Density" hint="How many messages the list shows at once.">
            <div class="segmented">
                {density(Density::Comfortable, "Comfortable")}
                {density(Density::Compact, "Compact")}
            </div>
        </SettingRow>
        <SettingRow label="Mail layout" hint="The message list above the message or beside it.">
            <div class="segmented">
                {layout(MailLayout::Stacked, "List above message")}
                {layout(MailLayout::Columns, "Columns")}
            </div>
        </SettingRow>
        <crate::all_unread::AllUnreadSettings />
        <SettingRow label="Calendar view" hint="What the calendar shows when it opens.">
            <div class="segmented">
                {calendar_view(CalendarView::List, "List")}
                {calendar_view(CalendarView::Week, "Week")}
                {calendar_view(CalendarView::Month, "Month")}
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
pub(crate) fn SettingRow(
    label: &'static str,
    hint: &'static str,
    children: Children,
) -> impl IntoView {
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

crate::tauri::commands! {
    fn set_general_settings(settings: GeneralSettings) -> ();

    fn set_mail_layout(
        layout: MailLayout,
        list_height: Option<u32>,
        sidebar_width: Option<u32>,
        message_sort: MessageSort,
    ) -> ();

    fn account_form(account: &str) -> NewAccount;

    fn remove_account(id: &str) -> ();

    /// How far removing the account is (None before it starts and once it is over).
    fn removal_progress(id: &str) -> Option<RemovalProgress>;

    fn save_account_place(account: &str, direction: MoveDirection) -> () = "move_account";

    fn set_identities(account: &str, identities: &[Identity]) -> ();

    fn account_security(account: &str) -> AccountSecurity;

    fn set_account_security(account: &str, security: AccountSecurity) -> ();

    fn own_keys(account: &str) -> OwnKeys;

    fn forget_pinned_key(scheme: ProtectionScheme, address: &str) -> ();
}

/// What the accounts section edits or removes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AccountTask {
    Edit(NewAccount),
    /// With whether it is an insecure local test connection.
    EditDav(NewDavAccount, bool),
    Remove(String),
}

#[component]
fn AccountsSection() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let transfers = expect_context::<crate::transfer::Transfers>();
    let task = RwSignal::new(None::<AccountTask>);
    // Loaded again when an account is added or its sync found its collections anew: added
    // calendars show here without leaving the page.
    let dav = LocalResource::new(move || {
        ui.dav_accounts_revision().track();
        call::<Vec<DavAccountSummary>>("list_dav_accounts", ())
    });
    let edit = move |account: String| {
        leptos::task::spawn_local(async move {
            if let Some(form) = ui.report(account_form(&account).await) {
                task.set(Some(AccountTask::Edit(form)));
            }
        });
    };
    let mail_rows = move || {
        let last = ui.accounts.with(Vec::len).saturating_sub(1);
        ui.accounts.get().into_iter().enumerate().map(|(index, account)| {
            let (id, remove_id) = (account.id.clone(), account.id.clone());
            let (up_id, down_id) = (account.id.clone(), account.id.clone());
            view! {
                <AccountRow title=account.id.clone() detail=account_detail(&account)>
                    <button type="button" class="icon-button" id=move_button_id(&account.id, MoveDirection::Up)
                        aria-label=format!("Move {} up", account.id) disabled=index == 0
                        on:click=move |_| move_account(ui, up_id.clone(), MoveDirection::Up)>
                        <Icon icon=icondata::LuArrowUp />
                    </button>
                    <button type="button" class="icon-button" id=move_button_id(&account.id, MoveDirection::Down)
                        aria-label=format!("Move {} down", account.id) disabled=index == last
                        on:click=move |_| move_account(ui, down_id.clone(), MoveDirection::Down)>
                        <Icon icon=icondata::LuArrowDown />
                    </button>
                    <button type="button" on:click=move |_| edit(id.clone())>"Edit"</button>
                    <button type="button" class="danger-text" on:click=move |_| task.set(Some(AccountTask::Remove(remove_id.clone())))>"Remove"</button>
                </AccountRow>
            }
        }).collect_view()
    };
    let dav_rows = move || {
        dav.get().and_then(Result::ok).unwrap_or_default().into_iter().map(|account| {
            let (form, remove_id) = (dav_form(&account), account.id.clone());
            let insecure = account.insecure_local_test;
            view! {
                <AccountRow title=account.id.clone() detail=format!("Contacts & calendars · {}", account.url)>
                    <button type="button" on:click=move |_| task.set(Some(AccountTask::EditDav(form.clone(), insecure)))>"Edit"</button>
                    <button type="button" class="danger-text" on:click=move |_| task.set(Some(AccountTask::Remove(remove_id.clone())))>"Remove"</button>
                </AccountRow>
            }
        }).collect_view()
    };
    view! {
        <h2>"Accounts"</h2>
        <div class="settings-group">{mail_rows}{dav_rows}</div>
        <div class="settings-actions">
            <button type="button" class="settings-add" on:click=move |_| ui.adding_account().set(true)>
                <Icon icon=icondata::LuUserPlus />"Add account"
            </button>
            <span class="settings-transfer">
                <button type="button" on:click=move |_| crate::transfer::import_settings(ui, transfers)>
                    <Icon icon=icondata::LuFileInput />"Import settings…"
                </button>
                <button type="button" on:click=move |_| crate::transfer::export_settings(ui)>
                    <Icon icon=icondata::LuFileOutput />"Export settings…"
                </button>
            </span>
        </div>
        <DavCollectionLists dav />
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

fn move_button_id(account: &str, direction: MoveDirection) -> String {
    let way = if direction == MoveDirection::Up {
        "up"
    } else {
        "down"
    };
    format!("move-account-{way}-{account}")
}

/// Moves the mail account one place; the list is read again at once (the sidebar, the
/// compose window's From list and every other list of accounts follow it). The keyboard
/// focus stays with the account's button, or goes to the other one when this one has reached
/// an end of the list and is disabled.
fn move_account(ui: Ui, account: String, direction: MoveDirection) {
    leptos::task::spawn_local(async move {
        if ui
            .report(save_account_place(&account, direction).await)
            .is_none()
        {
            return;
        }
        if let Some(accounts) = ui.report(crate::api::list_accounts().await) {
            ui.accounts.set(accounts);
        }
        leptos::task::tick().await;
        let other = if direction == MoveDirection::Up {
            MoveDirection::Down
        } else {
            MoveDirection::Up
        };
        let button = |direction| {
            document()
                .get_element_by_id(&move_button_id(&account, direction))
                .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok())
                .filter(|button| !button.has_attribute("disabled"))
        };
        if let Some(button) = button(direction).or_else(|| button(other)) {
            let _ = button.focus();
        }
    });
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
        invitations_by: account.invitations_by,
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
                Some(AccountTask::EditDav(form, insecure)) => view! { <EditDavAccount form insecure done /> }.into_any(),
                Some(AccountTask::Remove(id)) => view! { <RemoveAccount id done /> }.into_any(),
                None => ().into_any(),
            }}
        </Modal>
    }
}

#[component]
fn RemoveAccount(id: String, done: impl Fn() + Copy + Send + Sync + 'static) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let error = RwSignal::new(None::<String>);
    let target = StoredValue::new(id.clone());
    let removing = RwSignal::new(false);
    let progress = RwSignal::new(None::<RemovalProgress>);
    let confirm = move |_| {
        removing.set(true);
        error.set(None);
        let finished = Rc::new(Cell::new(false));
        follow_removal(target.get_value(), progress, Rc::clone(&finished));
        let message = format!("Removed {}", target.get_value());
        run_account_change(ui, error, done, message, async move {
            let id = target.get_value();
            let removed = remove_account(&id).await;
            finished.set(true);
            let _ = removing.try_set(false);
            ui.load_calendars().await;
            removed
        });
    };
    let title = id.clone();
    view! {
        <div class="dialog-body" aria-busy=move || removing.get().to_string()>
            <DialogHeading icon=icondata::LuTrash2 warning=true title=format!("Remove {id}?")
                text="Everything Hermod keeps of it on this computer is deleted: its mail, drafts, outgoing mail and password. The mail on the server is not touched. A large account takes a while." />
            {move || error.get().map(|message| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{message}</p> })}
            {move || removing.get().then(|| {
                let (text, bar) = removal_status(&title, progress.get());
                view! {
                    <p class="hint" aria-live="polite">{text}</p>
                    <progress class="transfer-progress"
                        max=bar.map(|(_, total)| total.max(1).to_string())
                        value=bar.map(|(done, _)| done.to_string())></progress>
                }
            })}
            <div class="dialog-actions">
                <button type="button" autofocus disabled=move || removing.get() on:click=move |_| done()>"Cancel"</button>
                <button type="button" class="danger-button" disabled=move || removing.get() on:click=confirm>
                    {move || if removing.get() { "Removing…" } else { "Remove account" }}
                </button>
            </div>
        </div>
    }
}

/// How often the removal's progress is asked for.
const REMOVAL_POLL_MILLISECONDS: u32 = 250;

/// Polls the progress of removing account `id` into `progress` until `finished`.
fn follow_removal(
    id: String,
    progress: RwSignal<Option<RemovalProgress>>,
    finished: Rc<Cell<bool>>,
) {
    leptos::task::spawn_local(async move {
        while !finished.get() {
            gloo_timers::future::TimeoutFuture::new(REMOVAL_POLL_MILLISECONDS).await;
            if let Ok(Some(now)) = removal_progress(&id).await
                && !finished.get()
            {
                let _ = progress.try_set(Some(now));
            }
        }
    });
}

/// What the removal dialog says of the removal of `account`, and the bar's (done, total) if
/// the step counts (else the bar just moves).
fn removal_status(
    account: &str,
    progress: Option<RemovalProgress>,
) -> (String, Option<(u64, u64)>) {
    let Some(progress) = progress else {
        return (format!("Removing {account}…"), None);
    };
    let counted = (progress.done, progress.total);
    match progress.step {
        RemovalStep::Messages => (
            format!(
                "Removing {account}… {} of {} messages",
                progress.done, progress.total
            ),
            Some(counted),
        ),
        RemovalStep::Records => (format!("Removing {account}… its other data"), None),
        RemovalStep::Blobs => (
            format!(
                "Removing {account}… {} of {} message files",
                progress.done, progress.total
            ),
            Some(counted),
        ),
        RemovalStep::Password => (format!("Removing {account}… its password"), None),
    }
}

#[component]
pub(crate) fn DialogHeading(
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
pub(crate) fn FormFooter(
    error: RwSignal<Option<String>>,
    done: impl Fn() + Copy + Send + Sync + 'static,
    action: &'static str,
    /// The action waits for something (a confirmation) while this is true.
    #[prop(optional, into)]
    disabled: Option<Signal<bool>>,
) -> impl IntoView {
    view! {
        {move || error.get().map(|message| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{message}</p> })}
        <div class="dialog-actions">
            <button type="button" on:click=move |_| done()>"Cancel"</button>
            <button type="submit" class="primary" disabled=move || disabled.is_some_and(|disabled| disabled.get())>{action}</button>
        </div>
    }
}

/// A picker of the accounts that can send (identities) or of every mail account.
#[component]
pub(crate) fn AccountPicker(chosen: RwSignal<String>, sending_only: bool) -> impl IntoView {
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
    let signatures = RwSignal::new(Vec::<Signature>::new());
    leptos::task::spawn_local(async move {
        if let Some(loaded) = ui.report(crate::signatures::load().await) {
            signatures.set(loaded);
        }
    });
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
            match set_identities(&id, &identities).await {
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
        <h2>"Identities"</h2>
        <p class="hint">"The addresses an account sends from. A reply comes from the address the mail was sent to; new mail from the default. Each address has a signature for new mail and one for replies and forwards (set them up under Signatures); in signed or encrypted mail they are protected with the rest."</p>
        <AccountPicker chosen=account sending_only=true />
        <div class="identity-list">
            {move || (0..rows.with(Vec::len)).map(|index| view! { <IdentityCard rows index signatures=signatures.into() /> }).collect_view()}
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
fn IdentityCard(
    rows: RwSignal<Vec<Identity>>,
    index: usize,
    signatures: Signal<Vec<Signature>>,
) -> impl IntoView {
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
    let choice = move |read: fn(&Identity) -> Option<String>| {
        Signal::derive(move || rows.with(|rows| rows.get(index).and_then(read)))
    };
    let choose = move |write: fn(&mut Identity, Option<String>)| {
        Callback::new(move |id: Option<String>| {
            rows.update(|rows| {
                if let Some(identity) = rows.get_mut(index) {
                    write(identity, id);
                }
            });
        })
    };
    view! {
        <div class="identity-card form">
            <div class="row-fields equal">
                <label>"Name" <input prop:value=field(|i| i.name.clone().unwrap_or_default()) on:input=edit(|i, v| i.name = Some(v)) /></label>
                <label>"Email address" <input {..technical_text()} type="email" required prop:value=field(|i| i.email.clone()) on:input=edit(|i, v| i.email = v) /></label>
            </div>
            <div class="row-fields equal">
                <SignatureSelect label="Signature for new mail" signatures
                    chosen=choice(|i| i.new_mail_signature.clone())
                    on_choose=choose(|i, id| i.new_mail_signature = id) />
                <SignatureSelect label="Signature for replies" signatures
                    chosen=choice(|i| i.reply_signature.clone())
                    on_choose=choose(|i, id| i.reply_signature = id) />
            </div>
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
            security.set(ui.report(account_security(&id).await));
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

/// Saves the security settings `security` of `account`; false if the backend refused them.
async fn send_security(ui: Ui, account: &str, security: AccountSecurity) -> bool {
    ui.report(set_account_security(account, security).await)
        .is_some()
}

/// The security saves of the section: one at a time, so an older one never lands after a
/// newer one (each sends all the account's settings), and only the latest change waits.
#[derive(Default)]
struct SaveQueue {
    busy: bool,
    pending: Option<(String, AccountSecurity)>,
}

/// The account and its loaded security settings, for the controls of the Security section.
#[derive(Clone, Copy)]
struct SecurityState {
    ui: Ui,
    account: RwSignal<String>,
    security: RwSignal<Option<AccountSecurity>>,
    queue: StoredValue<SaveQueue>,
}

impl SecurityState {
    /// Changes the security settings of the chosen account and saves them; if the backend
    /// refuses them (a malformed fingerprint, say), the saved ones are shown again.
    fn save(self, change: impl FnOnce(&mut AccountSecurity)) {
        let Some(mut changed) = self.security.get_untracked() else {
            return;
        };
        change(&mut changed);
        self.security.set(Some(changed.clone()));
        let request = (self.account.get_untracked(), changed);
        let queued = self.queue.try_update_value(|queue| {
            if queue.busy {
                queue.pending = Some(request.clone());
            }
            std::mem::replace(&mut queue.busy, true)
        });
        if queued != Some(false) {
            return;
        }
        leptos::task::spawn_local(async move {
            let (mut id, mut security) = request;
            loop {
                let saved = send_security(self.ui, &id, security).await;
                let next = self
                    .queue
                    .try_update_value(|queue| {
                        let next = queue.pending.take();
                        queue.busy = next.is_some();
                        next
                    })
                    .flatten();
                if let Some(request) = next {
                    (id, security) = request;
                    continue;
                }
                if !saved {
                    self.show_saved(&id).await;
                }
                break;
            }
        });
    }

    /// Shows the saved settings of `id` again, if it is still the chosen account.
    async fn show_saved(self, id: &str) {
        if let Ok(saved) = account_security(id).await
            && self.account.try_get_untracked().as_deref() == Some(id)
        {
            let _ = self.security.try_set(Some(saved));
        }
    }

    /// Whether the loaded settings say so.
    fn reads(self, get: fn(&AccountSecurity) -> bool) -> impl Fn() -> bool + Copy {
        move || self.security.with(|s| s.as_ref().is_some_and(get))
    }

    /// A switch for a yes-or-no setting.
    fn switch(
        self,
        get: fn(&AccountSecurity) -> bool,
        set: fn(&mut AccountSecurity, bool),
    ) -> impl IntoView {
        view! {
            <input type="checkbox" class="switch" prop:checked=self.reads(get)
                on:change=move |event| { let on = event_target_checked(&event); self.save(|s| set(s, on)); } />
        }
    }

    /// A text field for an optional text setting, saved when it is left (or Enter is pressed).
    fn text(
        self,
        placeholder: &'static str,
        get: fn(&AccountSecurity) -> Option<String>,
        set: fn(&mut AccountSecurity, Option<String>),
    ) -> impl IntoView {
        view! {
            <input {..technical_text()} class="mono setting-text-input" placeholder=placeholder autocomplete="off"
                prop:value=move || self.security.with(|s| s.as_ref().and_then(get).unwrap_or_default())
                on:change=move |event| {
                    let typed = event_target_value(&event);
                    let value = (!typed.trim().is_empty()).then(|| typed.trim().to_owned());
                    self.save(|s| set(s, value));
                } />
        }
    }
}

#[component]
fn SecurityControls(
    account: RwSignal<String>,
    security: RwSignal<Option<AccountSecurity>>,
) -> impl IntoView {
    let state = SecurityState {
        ui: expect_context::<Ui>(),
        account,
        security,
        queue: StoredValue::new(SaveQueue::default()),
    };
    let scheme = move |scheme: ProtectionScheme| {
        view! {
            <button type="button" aria-pressed=move || security.with(|s| s.as_ref().is_some_and(|s| s.scheme == scheme)).to_string()
                on:click=move |_| state.save(|s| s.scheme = scheme)>{scheme.label()}</button>
        }
    };
    view! {
        <div class="settings-group">
            <SettingRow label="Protection scheme" hint="Used for new mail when the recipients' keys do not decide it.">
                <div class="segmented">{scheme(ProtectionScheme::OpenPgp)}{scheme(ProtectionScheme::Smime)}</div>
            </SettingRow>
        </div>
        <OpenPgpControls state />
        <SmimeControls state />
        <ReceivedMailControls state />
    }
}

#[component]
fn OpenPgpControls(state: SecurityState) -> impl IntoView {
    let autocrypt = move |event| {
        let choice = match event_target_value(&event).as_str() {
            "off" => AutocryptMode::Off,
            "mutual" => AutocryptMode::Mutual,
            _ => AutocryptMode::On,
        };
        state.save(|s| s.autocrypt = choice);
    };
    let is_autocrypt = move |choice: AutocryptMode| {
        state
            .security
            .with(|s| s.as_ref().is_some_and(|s| s.autocrypt == choice))
    };
    view! {
        <h3 class="settings-subheading">"OpenPGP"</h3>
        <div class="settings-group">
            <OwnKeyRows state />
            <SettingRow label="Sign with OpenPGP" hint="New OpenPGP messages start signed.">
                {state.switch(|s| s.openpgp.sign, |s, on| s.openpgp.sign = on)}
            </SettingRow>
            <SettingRow label="Encrypt with OpenPGP" hint="New OpenPGP messages start encrypted.">
                {state.switch(|s| s.openpgp.encrypt, |s, on| s.openpgp.encrypt = on)}
            </SettingRow>
            <SettingRow label="Autocrypt" hint="Send your key along and use the keys others send.">
                <select on:change=autocrypt>
                    <option value="off" selected=move || is_autocrypt(AutocryptMode::Off)>"Off"</option>
                    <option value="on" selected=move || is_autocrypt(AutocryptMode::On)>"On"</option>
                    <option value="mutual" selected=move || is_autocrypt(AutocryptMode::Mutual)>"On, prefer encryption"</option>
                </select>
            </SettingRow>
        </div>
    }
}

/// The key in use among `keys`: the configured one, else the only one.
fn effective_key(keys: Vec<OwnKey>, configured: Option<&str>) -> Option<OwnKey> {
    match configured {
        Some(configured) => keys
            .into_iter()
            .find(|key| key.fingerprint.eq_ignore_ascii_case(configured)),
        None if keys.len() == 1 => keys.into_iter().next(),
        None => None,
    }
}

/// The own `OpenPGP` key: a picker of the usable secret keys, the setup, the backup and the
/// expiry warning; the fingerprint field stays as an advanced fallback.
#[component]
fn OwnKeyRows(state: SecurityState) -> impl IntoView {
    let setting_up = RwSignal::new(false);
    let own = LocalResource::new(move || {
        let account = state.account.get();
        async move { own_keys(&account).await.ok() }
    });
    let keys = move || own.get().flatten().map_or_default(|own| own.keys);
    let configured = move || {
        state
            .security
            .with(|s| s.as_ref().and_then(|s| s.signing_key.clone()))
    };
    let effective = Signal::derive(move || effective_key(keys(), configured().as_deref()));
    let pick = move |event| {
        let value = event_target_value(&event);
        state.save(|s| s.signing_key = (!value.is_empty()).then_some(value));
    };
    let done = move || {
        own.refetch();
        let id = state.account.get_untracked();
        leptos::task::spawn_local(async move { state.show_saved(&id).await });
    };
    let unlisted = move || {
        configured().filter(|configured| {
            !keys()
                .iter()
                .any(|key| key.fingerprint.eq_ignore_ascii_case(configured))
        })
    };
    let options = move || {
        let chosen = configured();
        keys().into_iter().map(|key| {
            let selected = chosen.as_deref().is_some_and(|chosen| chosen.eq_ignore_ascii_case(&key.fingerprint));
            view! { <option value=key.fingerprint.clone() selected=selected>{key_summary(&key)}</option> }
        }).collect_view()
    };
    let warning = move || {
        effective.get().filter(|key| key.expiring_soon).map(|key| view! {
        <p class="form-error key-expiry" role="status"><Icon icon=icondata::LuTriangleAlert />
            {format!("Your key expires on {}. Extend it with GnuPG (gpg --quick-set-expire), or set up a new one.", key.expires.map_or_default(crate::format::day))}</p>
    })
    };
    view! {
        <SettingRow label="Own OpenPGP key" hint="The secret key that signs your mail; Automatic: the only one for the sender address.">
            <select class="own-key-picker" on:change=pick>
                <option value="" selected=move || configured().is_none()>"Automatic"</option>
                {options}
                {move || unlisted().map(|fingerprint| view! { <option value=fingerprint.clone() selected=true>{format!("{} (not usable here)", group_fingerprint(&fingerprint))}</option> })}
            </select>
        </SettingRow>
        {warning}
        <SettingRow label="Key setup" hint="Create a key, import one, or choose among yours.">
            <button type="button" on:click=move |_| setting_up.set(true)>"Set up OpenPGP key…"</button>
        </SettingRow>
        <SettingRow label="Backup" hint="Save your public key to share, or your secret key to keep safe.">
            <KeyBackup account=Signal::derive(move || state.account.get()) fingerprint=Signal::derive(move || effective.get().map(|key| key.fingerprint)) />
        </SettingRow>
        <details class="advanced-key">
            <summary>"Advanced: key by fingerprint"</summary>
            <SettingRow label="Key fingerprint" hint="Fingerprint of the key that signs; empty: automatic.">
                {state.text("Automatic", |s| s.signing_key.clone(), |s, key| s.signing_key = key)}
            </SettingRow>
        </details>
        <KeySetupDialog open=setting_up account=Signal::derive(move || state.account.get()) done />
    }
}

#[component]
fn SmimeControls(state: SecurityState) -> impl IntoView {
    view! {
        <h3 class="settings-subheading">"S/MIME"</h3>
        <div class="settings-group">
            <SettingRow label="Import a certificate" hint="A .p12 or .pfx file with your certificate and secret key; GnuPG asks for its passphrase.">
                <SmimeImport />
            </SettingRow>
            <SettingRow label="Own S/MIME certificate" hint="Fingerprint of the certificate that signs; empty: the only one for the sender address.">
                {state.text("Automatic", |s| s.smime_certificate.clone(), |s, certificate| s.smime_certificate = certificate)}
            </SettingRow>
            <SettingRow label="Sign with S/MIME" hint="New S/MIME messages start signed.">
                {state.switch(|s| s.smime.sign, |s, on| s.smime.sign = on)}
            </SettingRow>
            <SettingRow label="Encrypt with S/MIME" hint="New S/MIME messages start encrypted.">
                {state.switch(|s| s.smime.encrypt, |s, on| s.smime.encrypt = on)}
            </SettingRow>
            <SettingRow label="Certificate revocation" hint="Online checks ask the certificate authority, which learns whose mail you read.">
                {state.switch(
                    |s| s.revocation == RevocationChoice::Online,
                    |s, on| s.revocation = if on { RevocationChoice::Online } else { RevocationChoice::Offline },
                )}
            </SettingRow>
        </div>
    }
}

#[component]
fn ReceivedMailControls(state: SecurityState) -> impl IntoView {
    view! {
        <h3 class="settings-subheading">"Received mail"</h3>
        <div class="settings-group">
            <SettingRow label="Check DKIM" hint="Verify the sending domain of received mail (asks DNS).">
                {state.switch(|s| s.check_dkim, |s, on| s.check_dkim = on)}
            </SettingRow>
            <SettingRow label="Own server's authserv-id" hint="Only Authentication-Results your own server adds under this name are shown, e.g. mx.example.org; empty: none.">
                {state.text("None", |s| s.authserv_id.clone(), |s, id| s.authserv_id = id)}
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
            ui.report(forget_pinned_key(pin.scheme, &pin.address).await);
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
    fn the_removal_dialog_names_the_step_and_counts() {
        let progress = |step, done, total| Some(RemovalProgress { step, done, total });
        assert_eq!(
            removal_status("work", None),
            ("Removing work…".to_owned(), None)
        );
        assert_eq!(
            removal_status("work", progress(RemovalStep::Messages, 4000, 40000)),
            (
                "Removing work… 4000 of 40000 messages".to_owned(),
                Some((4000, 40000))
            )
        );
        assert_eq!(
            removal_status("work", progress(RemovalStep::Blobs, 2, 9)),
            (
                "Removing work… 2 of 9 message files".to_owned(),
                Some((2, 9))
            )
        );
        assert_eq!(
            removal_status("work", progress(RemovalStep::Password, 0, 0)).1,
            None
        );
    }

    #[test]
    fn every_setting_row_gets_its_own_label_and_hint() {
        let (first_label, first_hint) = row_ids();
        let (second_label, _) = row_ids();
        assert_ne!(first_label, second_label);
        assert_ne!(first_label, first_hint);
    }

    #[test]
    fn a_hand_set_value_is_among_the_choices() {
        assert_eq!(with_current(&[0_u64, 5, 10], 10), [0, 5, 10]);
        assert_eq!(with_current(&[0_u64, 5, 10], 7), [0, 5, 7, 10]);
        assert_eq!(with_current(&[0_u32, 2], 90), [0, 2, 90]);
    }

    #[test]
    fn the_key_in_use_is_the_configured_or_the_only_one() {
        let key = |fingerprint: &str| OwnKey {
            fingerprint: fingerprint.to_owned(),
            ..OwnKey::default()
        };
        let both = || vec![key("AA"), key("BB")];
        assert_eq!(effective_key(both(), Some("bb")), Some(key("BB")));
        assert_eq!(effective_key(both(), None), None);
        assert_eq!(effective_key(vec![key("AA")], None), Some(key("AA")));
        assert_eq!(effective_key(both(), Some("CC")), None);
    }

    #[test]
    fn fingerprints_are_grouped_and_rows_follow_the_density() {
        assert_eq!(group_fingerprint("ABCD1234EF"), "ABCD 1234 EF");
        assert_eq!(row_height(), LINE_ROW_HEIGHT);
        ROW.with(|row| row.set(COMPACT_LINE_ROW_HEIGHT));
        assert_eq!(row_height(), COMPACT_LINE_ROW_HEIGHT);
        ROW.with(|row| row.set(LINE_ROW_HEIGHT));
    }

    #[test]
    fn layout_saves_go_one_at_a_time_and_only_the_latest_waits() {
        let save = |height| MailLayoutSave {
            layout: MailLayout::Stacked,
            list_height: Some(height),
            sidebar_width: None,
            message_sort: MessageSort::default(),
        };
        let mut saves = LayoutSaves::default();
        assert!(saves.ask(save(300), save(200)));
        assert!(!saves.ask(save(310), save(300)));
        assert!(!saves.ask(save(320), save(310)));
        assert_eq!(saves.done(save(300), true), (Some(save(320)), None));
        assert!(!saves.ask(save(330), save(320)), "still busy with 320");
        assert_eq!(saves.done(save(320), true), (Some(save(330)), None));
        assert_eq!(saves.done(save(330), true), (None, None));
        assert!(saves.ask(save(340), save(330)), "idle again");
    }

    #[test]
    fn a_failed_layout_save_shows_what_the_file_holds_again() {
        let save = |height| MailLayoutSave {
            layout: MailLayout::Stacked,
            list_height: Some(height),
            sidebar_width: Some(250),
            message_sort: MessageSort::default(),
        };
        let mut saves = LayoutSaves::default();
        assert!(saves.ask(save(300), save(200)));
        assert_eq!(saves.done(save(300), false), (None, Some(save(200))));
        // A newer choice waiting is sent rather than the old one put back.
        assert!(saves.ask(save(300), save(200)));
        assert!(!saves.ask(save(310), save(300)));
        assert_eq!(saves.done(save(300), false), (Some(save(310)), None));
        assert_eq!(saves.done(save(310), true), (None, None));
        assert!(saves.ask(save(320), save(310)));
        assert_eq!(saves.done(save(320), false), (None, Some(save(310))));
    }

    #[test]
    fn rows_are_one_line_above_the_reader() {
        let mut general = GeneralSettings::default();
        assert_eq!(general.mail_layout, MailLayout::Stacked);
        assert_eq!(row_height_of(&general), LINE_ROW_HEIGHT);
        general.mail_layout = MailLayout::Columns;
        assert_eq!(row_height_of(&general), ROW_HEIGHT);
        general.density = Density::Compact;
        assert_eq!(row_height_of(&general), COMPACT_ROW_HEIGHT);
        general.mail_layout = MailLayout::Stacked;
        assert_eq!(row_height_of(&general), COMPACT_LINE_ROW_HEIGHT);
    }

    #[test]
    fn row_height_follows_the_density_signal_at_once() {
        let settings = Settings {
            loaded: RwSignal::new(false),
            rules_first: RwSignal::new(false),
            general: RwSignal::new(GeneralSettings::default()),
        };
        CURRENT.with(|current| current.set(Some(settings)));
        let height = Memo::new(move |_| row_height());
        assert_eq!(height.get_untracked(), LINE_ROW_HEIGHT);
        settings
            .general
            .update(|general| general.density = Density::Compact);
        assert_eq!(height.get_untracked(), COMPACT_LINE_ROW_HEIGHT);
        settings
            .general
            .update(|general| general.mail_layout = MailLayout::Columns);
        assert_eq!(height.get_untracked(), COMPACT_ROW_HEIGHT);
        CURRENT.with(|current| current.set(None));
    }
}
