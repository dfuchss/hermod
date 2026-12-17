//! The address books and calendars of a DAV account in Settings → Accounts: a switch each to
//! sync it or not. Every one the server lists is shown, also those switched off, so they can be
//! switched on again. Off, Hermod deletes its contacts or events here (the engine refuses while
//! changes to them wait for the server, and the error says so); on, it is synced afresh. A
//! synced, writable one can be the default for new contacts or events (one of each kind); the
//! functions at the end pick where something new goes, falling back as before there were
//! defaults when none is set or it is off, read-only or gone. The Local address book (on this
//! device only) is listed after them and can be the default address book too.
//!
//! A synced calendar also has the user's own settings, kept in Hermod only (never sent to the
//! server): a name and a colour shown instead of the server's (each with a way back to the
//! server's), and read-only in Hermod, which keeps everything new out of it. Made read-only,
//! the default calendar stops being the default (the engine clears it, and a notice says so).
//!
//! Each collection is one calm row (colour dot, name, a short hint) with a button that opens a
//! dialog holding all its options. The options save at once, as the controls change; the
//! dialog stays open (and shows what is so after each change) until Done.

use crate::calendar_time::safe_color;
use crate::dialog::Modal;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{
    AddressBookSummary, CalendarOverride, CalendarOverrideChange, CalendarSummary,
    DavAccountSummary, DavCollection, DavCollectionDefault, DavCollectionKind, DavCollectionSync,
};
use leptos::prelude::*;

/// The collections of `account` in the order shown: address books, then calendars, each by
/// name (as shown: for a calendar the user's own, if set).
pub(crate) fn ordered(account: &DavAccountSummary) -> Vec<DavCollection> {
    let mut collections = account.collections.clone();
    collections.sort_by(|a, b| {
        (a.kind == DavCollectionKind::Calendar, a.name.to_lowercase())
            .cmp(&(b.kind == DavCollectionKind::Calendar, b.name.to_lowercase()))
    });
    collections
}

/// The kind in a sentence: `address book` or `calendar`.
pub(crate) fn kind_name(kind: DavCollectionKind) -> &'static str {
    match kind {
        DavCollectionKind::AddressBook => "address book",
        DavCollectionKind::Calendar => "calendar",
    }
}

/// What the row says under the name.
pub(crate) fn collection_hint(collection: &DavCollection) -> String {
    let kind = match collection.kind {
        DavCollectionKind::AddressBook => "Address book",
        DavCollectionKind::Calendar => "Calendar",
    };
    let mut hint = kind.to_owned();
    if collection.overrides.read_only && !collection.server_read_only {
        hint.push_str(" · read-only in Hermod");
    } else if collection.read_only {
        hint.push_str(" · read-only");
    }
    if collection.overrides.name.is_some() {
        hint.push_str(" · “");
        hint.push_str(&collection.server_name);
        hint.push_str("” on the server");
    }
    if !collection.synced {
        hint.push_str(" · not synced, nothing of it is kept here");
    }
    if collection.default {
        hint.push_str(match collection.kind {
            DavCollectionKind::AddressBook => " · new contacts go here",
            DavCollectionKind::Calendar => " · new events go here",
        });
    }
    hint
}

/// What the row says under the name: the few things that matter at a glance (the dialog of
/// the row says all).
pub(crate) fn short_hint(collection: &DavCollection) -> String {
    let mut parts = Vec::new();
    if collection.read_only {
        parts.push("read-only");
    }
    if collection.default {
        parts.push("default");
    }
    if !collection.synced {
        parts.push("not synced");
    }
    parts.join(" · ")
}

/// What the row and the dialog of the Local address book say under the name.
fn local_hint(book: &AddressBookSummary) -> String {
    let mut hint = format!(
        "on this device only, synced nowhere · {}",
        contact_count(book.contact_count)
    );
    if book.default {
        hint.push_str(" · new contacts go here");
    }
    hint
}

/// What a dialog is about: a collection of an account, or the Local address book.
#[derive(Clone, PartialEq)]
struct Target {
    account: String,
    href: String,
    local: bool,
}

/// The collection whose dialog is open, if any.
type Editing = RwSignal<Option<Target>>;

/// The collections of every DAV account that has listed some, then the Local address book,
/// and the one dialog the buttons of their rows open.
#[component]
pub(crate) fn DavCollectionLists(
    dav: LocalResource<Result<Vec<DavAccountSummary>, String>>,
) -> impl IntoView {
    let editing: Editing = RwSignal::new(None);
    let accounts = move || {
        dav.get()
            .and_then(Result::ok)
            .unwrap_or_default()
            .into_iter()
            .filter(|account| !account.collections.is_empty())
            .map(|account| view! { <DavCollectionList account editing /> })
            .collect_view()
    };
    view! {
        {accounts}
        <LocalAddressBook editing />
        <CollectionDialog dav editing changed=move || dav.refetch() />
    }
}

/// The Local address book: on this device only, synced nowhere; it can be the default for new
/// contacts (and is, while no DAV address book can take them).
#[component]
fn LocalAddressBook(editing: Editing) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let row = move || {
        let local = ui
            .address_books()
            .with(|books| books.iter().find(|book| book.local).cloned());
        local.map(|book| {
            let hint = local_hint(&book);
            let target = Target {
                account: book.account,
                href: hermod_protocol::LOCAL_ADDRESS_BOOK.to_owned(),
                local: true,
            };
            view! {
                <CollectionRow name=book.name hint calendar=false color=None unsynced=false
                    target editing />
            }
        })
    };
    view! {
        <h3 class="settings-subheading">{crate::move_dialog::ON_THIS_DEVICE}</h3>
        <p class="hint settings-subhint">"Contacts in Local stay in Hermod's data on this computer: no server has them, and moving the data folder in Settings → Storage takes them along. Move one to a synced address book with “Move to…” in Contacts."</p>
        <div class="settings-group folder-downloads dav-collections" role="group" aria-label="Address books on this device">
            {row}
        </div>
    }
}

/// `1 contact`, `3 contacts`.
fn contact_count(count: u64) -> String {
    if count == 1 {
        "1 contact".to_owned()
    } else {
        format!("{count} contacts")
    }
}

crate::tauri::commands! {
    fn set_dav_collection_sync(change: &DavCollectionSync) -> ();

    fn set_default_dav_collection(change: &DavCollectionDefault) -> ();

    fn set_calendar_override(change: &CalendarOverrideChange) -> ();
}

/// What a dialog changes: the sync, whether it is the default, or the user's own settings of a
/// calendar (with a notice to show once they are saved).
enum Change {
    Sync(DavCollectionSync),
    Default(DavCollectionDefault),
    Override(CalendarOverrideChange, Option<String>),
}

/// Sends the change; an error (such as changes still waiting for the server) is shown, and the
/// list is loaded again either way, so the switches show what is so.
fn apply(ui: Ui, busy: RwSignal<bool>, changed: impl Fn() + 'static, change: Change) {
    busy.set(true);
    leptos::task::spawn_local(async move {
        let result = match &change {
            Change::Sync(change) => set_dav_collection_sync(change).await,
            Change::Default(change) => set_default_dav_collection(change).await,
            Change::Override(change, _) => set_calendar_override(change).await,
        };
        if ui.report(result).is_some()
            && let Change::Override(_, Some(notice)) = change
        {
            ui.notify(NoticeKind::Info, notice);
        }
        busy.set(false);
        changed();
        ui.load_calendars().await;
    });
}

/// The collections of one DAV account, a row each; `editing` is set to the one whose button is
/// pressed.
#[component]
fn DavCollectionList(account: DavAccountSummary, editing: Editing) -> impl IntoView {
    let rows = ordered(&account)
        .into_iter()
        .map(|collection| {
            let target = Target {
                account: account.id.clone(),
                href: collection.href.clone(),
                local: false,
            };
            let hint = short_hint(&collection);
            let calendar = collection.kind == DavCollectionKind::Calendar;
            let unsynced = !collection.synced;
            view! {
                <CollectionRow name=collection.name hint calendar color=collection.color
                    unsynced target editing />
            }
        })
        .collect_view();
    let title = format!("Address books and calendars of {}", account.id);
    view! {
        <h3 class="settings-subheading">{title.clone()}</h3>
        <p class="hint settings-subhint">"Switched off, Hermod keeps nothing of it on this computer: its contacts or events leave Contacts, Calendar, search and the recipient suggestions. Switched on again, it is synced afresh. New contacts and events go to the default address book and calendar. The button of a row opens its settings."</p>
        <div class="settings-group folder-downloads dav-collections" role="group" aria-label=title>
            {rows}
        </div>
    }
}

/// One address book or calendar as a calm row: its colour (calendars), name and a short hint,
/// and a button that opens its settings.
#[component]
fn CollectionRow(
    name: String,
    hint: String,
    calendar: bool,
    color: Option<String>,
    unsynced: bool,
    target: Target,
    editing: Editing,
) -> impl IntoView {
    let dot = calendar.then(|| {
        let style = safe_color(color.as_deref()).map(|color| format!("--calendar-color: {color}"));
        view! { <span class="calendar-dot" style=style aria-hidden="true" /> }
    });
    let label = format!("Settings of {name}");
    let hint = (!hint.is_empty()).then(|| view! { <span class="hint">{hint}</span> });
    view! {
        <div class="setting-row" class:unsynced=unsynced>
            <div class="setting-text">
                <span class="setting-label collection-name">{dot}{name}</span>
                {hint}
            </div>
            <div class="setting-control">
                <button type="button" class="icon-button" aria-label=label.clone() title=label
                    on:click=move |_| editing.set(Some(target.clone()))>
                    <Icon icon=icondata::LuPencil />
                </button>
            </div>
        </div>
    }
}

/// The dialog of the collection `editing` names; closed while none does.
#[component]
fn CollectionDialog(
    dav: LocalResource<Result<Vec<DavAccountSummary>, String>>,
    editing: Editing,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    let open = Signal::derive(move || editing.with(Option::is_some));
    let close = move || editing.set(None);
    view! {
        <Modal open on_close=close class="collection-dialog">
            {move || editing.get().map(|target| view! { <DialogContent dav target busy changed done=close /> })}
        </Modal>
    }
}

/// The options of the Local address book or of a collection of an account.
#[component]
fn DialogContent(
    dav: LocalResource<Result<Vec<DavAccountSummary>, String>>,
    target: Target,
    busy: RwSignal<bool>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    if target.local {
        view! { <LocalOptions busy changed done /> }.into_any()
    } else {
        view! { <DavOptions dav target busy changed done /> }.into_any()
    }
}

/// The frame of a dialog: the heading, the options, Done.
#[component]
fn OptionsDialog(
    calendar: bool,
    title: String,
    text: String,
    done: impl Fn() + Copy + Send + Sync + 'static,
    children: Children,
) -> impl IntoView {
    let icon = if calendar {
        icondata::LuCalendarCog
    } else {
        icondata::LuBookUser
    };
    view! {
        <div class="dialog-body form">
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon /></div>
                <div>
                    <h3>{title}</h3>
                    <p>{text}</p>
                </div>
            </div>
            {children()}
            <div class="dialog-actions">
                <button type="button" class="primary" autofocus on:click=move |_| done()>"Done"</button>
            </div>
        </div>
    }
}

/// The options of the Local address book: whether it is the default.
#[component]
fn LocalOptions(
    busy: RwSignal<bool>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    move || {
        let local = ui
            .address_books()
            .with(|books| books.iter().find(|book| book.local).cloned());
        local.map(|book| {
            let text = local_hint(&book);
            view! {
                <OptionsDialog calendar=false title=format!("Settings of {}", book.name) text done>
                    <DefaultOption account=book.account
                        kind=DavCollectionKind::AddressBook
                        href=hermod_protocol::LOCAL_ADDRESS_BOOK.to_owned()
                        name=book.name default=book.default busy changed />
                </OptionsDialog>
            }
        })
    }
}

/// The options of a collection of an account, as the account lists it now.
#[component]
fn DavOptions(
    dav: LocalResource<Result<Vec<DavAccountSummary>, String>>,
    target: Target,
    busy: RwSignal<bool>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    move || {
        let collection = dav
            .get()
            .and_then(Result::ok)
            .unwrap_or_default()
            .into_iter()
            .find(|account| account.id == target.account)
            .and_then(|account| {
                account
                    .collections
                    .into_iter()
                    .find(|collection| collection.href == target.href)
            });
        collection.map(|collection| {
            let account = target.account.clone();
            view! { <CollectionOptions account collection busy changed done /> }
        })
    }
}

/// All the options of one address book or calendar.
#[component]
fn CollectionOptions(
    account: String,
    collection: DavCollection,
    busy: RwSignal<bool>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let kind = collection.kind;
    let title = format!("Settings of {}", collection.name);
    let text = collection_hint(&collection);
    let default = (collection.synced && !collection.read_only).then(|| {
        let (account, href, name) = (
            account.clone(),
            collection.href.clone(),
            collection.name.clone(),
        );
        let default = collection.default;
        view! { <DefaultOption account kind href name default busy changed /> }
    });
    let own = (collection.synced && kind == DavCollectionKind::Calendar).then(|| {
        let (account, collection) = (account.clone(), collection.clone());
        view! { <CalendarOptions account collection busy changed /> }
    });
    view! {
        <OptionsDialog calendar=kind == DavCollectionKind::Calendar title text done>
            <SyncOption account kind href=collection.href name=collection.name
                synced=collection.synced busy changed />
            {default}
            {own}
        </OptionsDialog>
    }
}

/// Whether the collection is synced.
#[component]
fn SyncOption(
    account: String,
    kind: DavCollectionKind,
    href: String,
    name: String,
    synced: bool,
    busy: RwSignal<bool>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let label = format!("Sync {} {name}", kind_name(kind));
    view! {
        <label class="check">
            <input type="checkbox" aria-label=label prop:checked=synced
                disabled=move || busy.get()
                on:change=move |event| {
                    let change = DavCollectionSync {
                        account: account.clone(),
                        kind,
                        href: href.clone(),
                        synced: event_target_checked(&event),
                    };
                    apply(ui, busy, changed, Change::Sync(change));
                } />
            "Sync it: switched off, nothing of it is kept on this computer"
        </label>
    }
}

/// Whether the collection is where new contacts or events go (one of each kind): unchecked,
/// no default any more.
#[component]
fn DefaultOption(
    account: String,
    kind: DavCollectionKind,
    href: String,
    name: String,
    default: bool,
    busy: RwSignal<bool>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let label = format!("Make {name} the default {}", kind_name(kind));
    let text = match kind {
        DavCollectionKind::AddressBook => "Default address book: new contacts go here",
        DavCollectionKind::Calendar => "Default calendar: new events go here",
    };
    view! {
        <label class="check">
            <input type="checkbox" aria-label=label prop:checked=default
                disabled=move || busy.get()
                on:change=move |event| {
                    let change = DavCollectionDefault {
                        account: account.clone(),
                        kind,
                        href: event_target_checked(&event).then(|| href.clone()),
                    };
                    apply(ui, busy, changed, Change::Default(change));
                } />
            {text}
        </label>
    }
}

/// The colour a calendar without one is shown with in the colour input.
const NO_COLOR: &str = "#808080";

/// What the options of the user's own settings of a calendar say.
const OWN_SETTINGS_HINT: &str = "The name, colour and read-only switch stay on this computer: \
     the server keeps its own. Read-only, no new events, changes or invitations go into it.";

/// What changing the user's settings of the calendar `name` to `settings` tells once saved:
/// made read-only while it was the default, it no longer is.
pub(crate) fn override_notice(
    name: &str,
    was_default: bool,
    settings: &CalendarOverride,
) -> Option<String> {
    (was_default && settings.read_only).then(|| {
        format!(
            "{name} is read-only in Hermod now, so it is no longer the default calendar: new \
             events go to the first calendar Hermod can write to."
        )
    })
}

/// Saves the user's own settings of one calendar, changed from those shown.
#[derive(Clone, Copy)]
struct OwnSaver<F> {
    ui: Ui,
    busy: RwSignal<bool>,
    changed: F,
    /// The account, the calendar's URL, its settings as shown and its name.
    target: StoredValue<(String, String, CalendarOverride, String)>,
    /// It is the default calendar.
    was_default: bool,
}

impl<F: Fn() + Copy + 'static> OwnSaver<F> {
    /// Sends the settings as `edit` changes them; once saved, a notice if they call for one.
    fn save(self, edit: impl FnOnce(&mut CalendarOverride)) {
        let (account, href, mut settings, label) = self.target.get_value();
        edit(&mut settings);
        let notice = override_notice(&label, self.was_default, &settings);
        let change = CalendarOverrideChange {
            account,
            href,
            settings,
        };
        apply(
            self.ui,
            self.busy,
            self.changed,
            Change::Override(change, notice),
        );
    }
}

/// The user's own settings of a synced calendar, kept in Hermod only: its name and colour
/// (each with a way back to the server's) and read-only in Hermod.
#[component]
fn CalendarOptions(
    account: String,
    collection: DavCollection,
    busy: RwSignal<bool>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let DavCollection {
        name: label,
        color,
        read_only,
        server_read_only,
        default: was_default,
        href,
        server_name,
        overrides: settings,
        ..
    } = collection;
    let (renamed, recoloured) = (settings.name.is_some(), settings.color.is_some());
    let name = settings.name.clone().unwrap_or_default();
    let color = color.unwrap_or_else(|| NO_COLOR.to_owned());
    let saver = OwnSaver {
        ui,
        busy,
        changed,
        target: StoredValue::new((account, href, settings, label.clone())),
        was_default,
    };
    view! {
        <fieldset class="form-section">
            <legend>"In Hermod only"</legend>
            <p class="hint">{OWN_SETTINGS_HINT}</p>
            <NameField saver label=label.clone() server_name name renamed />
            <ColorField saver label=label.clone() color recoloured />
            <ReadOnlyField saver label read_only server_read_only />
        </fieldset>
    }
}

/// The calendar's name in Hermod, empty for the server's (shown as the placeholder).
#[component]
fn NameField<F>(
    saver: OwnSaver<F>,
    label: String,
    server_name: String,
    name: String,
    renamed: bool,
) -> impl IntoView
where
    F: Fn() + Copy + Send + Sync + 'static,
{
    let busy = saver.busy;
    view! {
        <div class="field-line">
            <label>"Name"
                <input type="text" aria-label=format!("Name of {label} in Hermod")
                    placeholder=server_name prop:value=name disabled=move || busy.get()
                    on:change=move |event| {
                        let typed = event_target_value(&event);
                        saver.save(move |settings| settings.name = Some(typed));
                    } />
            </label>
            {renamed.then(|| view! {
                <button type="button" class="link-button" disabled=move || busy.get()
                    on:click=move |_| saver.save(|settings| settings.name = None)>"Server name"</button>
            })}
        </div>
    }
}

/// The calendar's colour in Hermod, with a way back to the server's.
#[component]
fn ColorField<F>(
    saver: OwnSaver<F>,
    label: String,
    color: String,
    recoloured: bool,
) -> impl IntoView
where
    F: Fn() + Copy + Send + Sync + 'static,
{
    let busy = saver.busy;
    view! {
        <div class="field-line">
            <label>"Colour"
                <input type="color" aria-label=format!("Colour of {label} in Hermod")
                    prop:value=color disabled=move || busy.get()
                    on:change=move |event| {
                        let picked = event_target_value(&event);
                        saver.save(move |settings| settings.color = Some(picked));
                    } />
            </label>
            {recoloured.then(|| view! {
                <button type="button" class="link-button" disabled=move || busy.get()
                    on:click=move |_| saver.save(|settings| settings.color = None)>"Server colour"</button>
            })}
        </div>
    }
}

/// Read-only in Hermod: off the table (and explained) where the server itself is read-only.
#[component]
fn ReadOnlyField<F>(
    saver: OwnSaver<F>,
    label: String,
    read_only: bool,
    server_read_only: bool,
) -> impl IntoView
where
    F: Fn() + Copy + Send + Sync + 'static,
{
    let busy = saver.busy;
    view! {
        <label class="check">
            <input type="checkbox" aria-label=format!("Keep {label} read-only in Hermod")
                prop:checked=read_only disabled=move || busy.get() || server_read_only
                on:change=move |event| {
                    let on = event_target_checked(&event);
                    saver.save(move |settings| settings.read_only = on);
                } />
            "Read-only in Hermod"
        </label>
        {server_read_only.then(|| view! {
            <p class="hint">"The server itself keeps this calendar read-only, so it stays read-only here whatever this says."</p>
        })}
    }
}

/// The address book a new contact goes to: the default, else the first writable one (as
/// before there were defaults).
pub(crate) fn new_contact_book(books: &[AddressBookSummary]) -> Option<i64> {
    books
        .iter()
        .find(|book| book.default && !book.read_only)
        .or_else(|| books.iter().find(|book| !book.read_only))
        .map(|book| book.id)
}

/// The calendar a new event goes to: the default, else the first writable one.
pub(crate) fn new_event_calendar(calendars: &[CalendarSummary]) -> Option<i64> {
    calendars
        .iter()
        .find(|calendar| calendar.default && !calendar.read_only)
        .or_else(|| calendars.iter().find(|calendar| !calendar.read_only))
        .map(|calendar| calendar.id)
}

/// Whether `id` names a calendar new events can be written to (an invitation's "Add to").
pub(crate) fn writable_calendar(calendars: &[CalendarSummary], id: i64) -> bool {
    calendars
        .iter()
        .any(|calendar| calendar.id == id && !calendar.read_only)
}

/// The calendar an invitation's event goes to unless the user picks another: the default,
/// else the first writable one; None if no calendar can be written.
pub(crate) fn invitation_calendar(calendars: &[CalendarSummary]) -> Option<i64> {
    calendars
        .iter()
        .find(|calendar| calendar.default && !calendar.read_only)
        .or_else(|| calendars.iter().find(|calendar| !calendar.read_only))
        .map(|calendar| calendar.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collection(kind: DavCollectionKind, name: &str) -> DavCollection {
        DavCollection {
            kind,
            href: format!("/{name}/"),
            name: name.to_owned(),
            color: None,
            read_only: false,
            synced: true,
            default: false,
            server_name: name.to_owned(),
            server_color: None,
            server_read_only: false,
            overrides: CalendarOverride::default(),
        }
    }

    #[test]
    fn address_books_come_first_then_calendars_by_name() {
        let account = DavAccountSummary {
            id: "cloud".to_owned(),
            url: "https://cloud.example.org".to_owned(),
            username: "ada".to_owned(),
            sync_contacts: true,
            sync_calendars: true,
            address_books: Vec::new(),
            calendars: Vec::new(),
            insecure_local_test: false,
            invitations_by: hermod_protocol::InvitationsBy::default(),
            collections: vec![
                collection(DavCollectionKind::Calendar, "work"),
                collection(DavCollectionKind::AddressBook, "Rowing club"),
                collection(DavCollectionKind::Calendar, "Holidays"),
                collection(DavCollectionKind::AddressBook, "contacts"),
            ],
        };
        let names: Vec<String> = ordered(&account)
            .into_iter()
            .map(|collection| collection.name)
            .collect();
        assert_eq!(names, ["contacts", "Rowing club", "Holidays", "work"]);
    }

    fn calendar(id: i64, read_only: bool, default: bool) -> CalendarSummary {
        CalendarSummary {
            id,
            account: "cloud".to_owned(),
            name: format!("calendar {id}"),
            color: None,
            event_count: 0,
            read_only,
            default,
        }
    }

    #[test]
    fn new_events_go_to_the_default_else_the_first_writable_calendar() {
        let shared = calendar(1, true, false);
        let home = calendar(2, false, false);
        let work = calendar(3, false, true);
        let all = [shared.clone(), home.clone(), work];
        assert_eq!(new_event_calendar(&all), Some(3));
        assert_eq!(invitation_calendar(&all), Some(3));
        // No default (none set, or it is off or gone): as before there were defaults.
        let without = [shared.clone(), home];
        assert_eq!(new_event_calendar(&without), Some(2));
        assert_eq!(invitation_calendar(&without), Some(2));
        // A read-only default (made read-only on the server since) does not count.
        let read_only_default = [calendar(4, true, true), calendar(5, false, false)];
        assert_eq!(new_event_calendar(&read_only_default), Some(5));
        assert_eq!(invitation_calendar(&read_only_default), Some(5));
        assert!(!writable_calendar(&read_only_default, 4));
        assert!(writable_calendar(&read_only_default, 5));
        assert!(!writable_calendar(&read_only_default, 6));
        assert_eq!(new_event_calendar(std::slice::from_ref(&shared)), None);
        // Only read-only calendars: no calendar to put an invitation in.
        assert_eq!(invitation_calendar(&[shared]), None);
        assert_eq!(new_event_calendar(&[]), None);
        assert_eq!(invitation_calendar(&[]), None);
    }

    #[test]
    fn new_contacts_go_to_the_default_else_the_first_writable_book() {
        let book = |id: i64, read_only: bool, default: bool| AddressBookSummary {
            id,
            account: "Cloud".to_owned(),
            name: format!("book {id}"),
            contact_count: 0,
            read_only,
            default,
            local: false,
        };
        let directory = book(1, true, false);
        let contacts = book(2, false, false);
        let club = book(3, false, true);
        assert_eq!(
            new_contact_book(&[directory.clone(), contacts.clone(), club]),
            Some(3)
        );
        assert_eq!(
            new_contact_book(&[directory.clone(), contacts.clone()]),
            Some(2)
        );
        assert_eq!(new_contact_book(std::slice::from_ref(&directory)), None);
        // Local comes last: the default when chosen, or when no DAV address book is writable.
        let local = |default: bool| AddressBookSummary {
            local: true,
            ..book(9, false, default)
        };
        assert_eq!(
            new_contact_book(&[directory.clone(), contacts.clone(), local(false)]),
            Some(2)
        );
        assert_eq!(new_contact_book(&[contacts, local(true)]), Some(9));
        assert_eq!(new_contact_book(&[directory, local(true)]), Some(9));
    }

    #[test]
    fn the_hint_says_the_kind_and_what_is_off() {
        let mut book = collection(DavCollectionKind::AddressBook, "Directory");
        assert_eq!(collection_hint(&book), "Address book");
        book.read_only = true;
        book.synced = false;
        assert_eq!(
            collection_hint(&book),
            "Address book · read-only · not synced, nothing of it is kept here"
        );
        let mut holidays = collection(DavCollectionKind::Calendar, "Holidays");
        assert_eq!(collection_hint(&holidays), "Calendar");
        holidays.default = true;
        assert_eq!(collection_hint(&holidays), "Calendar · new events go here");
    }

    #[test]
    fn the_row_hint_is_short() {
        let mut book = collection(DavCollectionKind::AddressBook, "Directory");
        assert_eq!(short_hint(&book), "");
        book.read_only = true;
        book.default = true;
        book.synced = false;
        assert_eq!(short_hint(&book), "read-only · default · not synced");
    }

    #[test]
    fn the_hint_tells_the_users_own_settings_from_the_servers() {
        let mut team = collection(DavCollectionKind::Calendar, "Our team");
        team.server_name = "Team".to_owned();
        team.read_only = true;
        team.overrides = CalendarOverride {
            read_only: true,
            color: None,
            name: Some("Our team".to_owned()),
        };
        assert_eq!(
            collection_hint(&team),
            "Calendar · read-only in Hermod · “Team” on the server"
        );
        // Read-only on the server as well: the server's word counts.
        team.server_read_only = true;
        assert_eq!(
            collection_hint(&team),
            "Calendar · read-only · “Team” on the server"
        );
    }

    #[test]
    fn making_the_default_calendar_read_only_says_it_is_no_default_any_more() {
        let read_only = CalendarOverride {
            read_only: true,
            ..CalendarOverride::default()
        };
        let notice = override_notice("Work", true, &read_only).unwrap();
        assert!(notice.contains("no longer the default"), "{notice}");
        assert_eq!(override_notice("Work", false, &read_only), None);
        assert_eq!(
            override_notice("Work", true, &CalendarOverride::default()),
            None
        );
    }
}
