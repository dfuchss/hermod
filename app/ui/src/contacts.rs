//! The contacts view in place of the message list and the reader: every contact of the DAV
//! accounts with a prefix search, the selected contact's card, and the editor. Changes are
//! saved here at once and on the server when it is reachable. Keyboard: `J`/`K` next and
//! previous contact, `E` edit, `N` new contact, `/` search, Escape back to the mail.

use crate::conflicts::ConflictBanner;
use crate::contact_editor::{ContactEditor, Editing};
use crate::contact_photos::Photos;
use crate::dates::{self, Style};
use crate::dav_api;
use crate::dialog::Modal;
use crate::format;
use crate::icon::Icon;
use crate::keys;
use crate::move_dialog::{MoveDialog, MoveRequest, book_destinations};
use crate::state::{NoticeKind, Screen, Ui};
use crate::technical_text::technical_text;
use hermod_protocol::{ContactCard, ContactDetails, ContactListEntry, LabeledValue};
use leptos::prelude::*;

/// What the contacts view shows: the search, the selected contact and the open editor.
#[derive(Clone, Copy)]
pub(crate) struct ContactsView {
    query: RwSignal<String>,
    selected: RwSignal<Option<i64>>,
    pub(crate) editing: RwSignal<Option<Editing>>,
    deleting: RwSignal<Option<ContactDetails>>,
    /// "Move to…": what the dialog asks, and the contact (id, name) it is about.
    moving: RwSignal<Option<MoveRequest>>,
    moved: RwSignal<Option<(i64, String)>>,
    /// The ids in the list's order, for `J` and `K`.
    order: RwSignal<Vec<i64>>,
}

impl ContactsView {
    fn new() -> Self {
        Self {
            query: RwSignal::new(String::new()),
            selected: RwSignal::new(None),
            editing: RwSignal::new(None),
            deleting: RwSignal::new(None),
            moving: RwSignal::new(None),
            moved: RwSignal::new(None),
            order: RwSignal::new(Vec::new()),
        }
    }

    /// Selects the contact (e.g. one just saved).
    pub(crate) fn select(self, id: i64) {
        self.selected.set(Some(id));
        scroll_to(id);
    }

    /// Selects the next (or previous) contact of the list.
    fn step(self, forward: bool) {
        let order = self.order.get_untracked();
        let current = self.selected.get_untracked();
        let position = current.and_then(|id| order.iter().position(|known| *known == id));
        let next = match (position, forward) {
            (None, _) => order.first(),
            (Some(index), true) => order.get(index + 1).or(order.last()),
            (Some(index), false) => order.get(index.saturating_sub(1)),
        };
        if let Some(id) = next {
            self.editing.set(None);
            self.selected.set(Some(*id));
            scroll_to(*id);
        }
    }

    /// Opens the editor for a new contact (prefilled with `card`, e.g. a sender to add) in the
    /// default address book, else the first writable one.
    pub(crate) fn create(self, ui: Ui, card: ContactCard) {
        let book = ui
            .address_books()
            .with_untracked(|books| crate::dav_collections::new_contact_book(books));
        match book {
            Some(book) => self.editing.set(Some(Editing {
                id: None,
                book,
                card,
            })),
            None => ui.notify(
                NoticeKind::Info,
                "There is no address book you can add to: add a DAV account with contacts first.",
            ),
        }
    }

    /// The view's keys (`on_button`: the key went to a focused button); true if the key was
    /// one.
    fn handle_key(self, ui: Ui, key: &str, on_button: bool) -> bool {
        if self.editing.with_untracked(Option::is_some) {
            return false;
        }
        match action(key, on_button) {
            Some(Action::Back) => ui.show(Screen::Mail),
            Some(Action::Step(forward)) => self.step(forward),
            Some(Action::Edit) => return keys::click_shortcut("edit-contact"),
            Some(Action::Delete) => return keys::click_shortcut("delete-contact"),
            None => return false,
        }
        true
    }
}

/// What a key does in the contacts view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Back,
    /// The next (true) or previous contact.
    Step(bool),
    Edit,
    Delete,
}

/// The action of `key`; Enter on a focused button presses that button (a contact of the list,
/// Delete) instead of editing the selected contact.
fn action(key: &str, on_button: bool) -> Option<Action> {
    Some(match key {
        "Escape" => Action::Back,
        "j" | "ArrowDown" => Action::Step(true),
        "k" | "ArrowUp" => Action::Step(false),
        "Enter" if on_button => return None,
        "e" | "Enter" => Action::Edit,
        "Delete" | "Backspace" => Action::Delete,
        _ => return None,
    })
}

fn scroll_to(id: i64) {
    let selector = format!("[data-contact=\"{id}\"]");
    if let Some(element) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector(&selector).ok().flatten())
    {
        element.scroll_into_view_with_bool(false);
    }
}

#[component]
pub(crate) fn Contacts() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let view = ContactsView::new();
    provide_context(view);
    // "Add sender to contacts" opens the editor prefilled.
    Effect::new(move |_| {
        if let Some(card) = ui.contact_prefill().get() {
            ui.contact_prefill().set(None);
            view.create(ui, card);
        }
    });
    let keys = window_event_listener(leptos::ev::keydown, move |event| {
        if keys::is_plain_shortcut(&event)
            && view.handle_key(ui, &event.key(), keys::on_button(&event))
        {
            event.prevent_default();
        }
    });
    on_cleanup(move || keys.remove());
    view! {
        <section class="contacts" aria-label="Contacts">
            <ContactsToolbar />
            <ConflictBanner />
            <div class="contacts-body">
                <ContactList />
                <div class="contact-pane">
                    {move || match view.editing.get() {
                        Some(editing) => view! { <ContactEditor editing /> }.into_any(),
                        None => view! { <ContactCardView /> }.into_any(),
                    }}
                </div>
            </div>
            <ConfirmDeleteContact />
            <MoveDialog request=view.moving on_pick=Callback::new(move |book| move_contact(ui, view, book)) />
        </section>
    }
}

#[component]
fn ContactsToolbar() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let view = expect_context::<ContactsView>();
    let writable = move || {
        ui.address_books()
            .with(|books| books.iter().any(|book| !book.read_only))
    };
    view! {
        <header class="agenda-toolbar contacts-toolbar">
            <h1 class="agenda-title">"Contacts"</h1>
            <label class="contacts-search">
                <Icon icon=icondata::LuSearch />
                <input
                    {..technical_text()}
                    id="search"
                    type="search"
                    placeholder="Search names and addresses"
                    aria-label="Search contacts"
                    bind:value=view.query
                    on:keydown=move |event| {
                        if event.key() == "Escape" {
                            view.query.set(String::new());
                        }
                    }
                />
            </label>
            <span class="spacer" />
            <button
                class="primary"
                data-shortcut="n"
                title="New contact (N)"
                disabled=move || !writable()
                on:click=move |_| view.create(ui, ContactCard::default())
            >
                <Icon icon=icondata::LuUserPlus />
                "New contact"
            </button>
        </header>
    }
}

/// The name a list entry shows.
fn shown_name(entry: &ContactListEntry) -> String {
    entry
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| entry.email.clone())
        .unwrap_or_else(|| "(no name)".to_owned())
}

/// `name` lowercased and without accents (`Élodie` → `elodie`), so names sort and file
/// as people expect them in an address book: `É` with `E`, not after `Z`.
fn folded(name: &str) -> String {
    icu_normalizer::DecomposingNormalizerBorrowed::new_nfd()
        .normalize_iter(name.chars())
        .filter(|character| !('\u{300}'..='\u{36f}').contains(character))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The letter a contact is filed under.
fn initial(name: &str) -> String {
    folded(name)
        .chars()
        .find(|character| character.is_alphanumeric())
        .map_or_else(|| "#".to_owned(), |letter| letter.to_uppercase().collect())
}

/// The entries by name, in groups by their first letter.
fn grouped(mut entries: Vec<ContactListEntry>) -> Vec<(String, Vec<ContactListEntry>)> {
    entries.sort_by_cached_key(|entry| {
        let name = shown_name(entry);
        (folded(&name), name)
    });
    let mut groups: Vec<(String, Vec<ContactListEntry>)> = Vec::new();
    for entry in entries {
        let letter = initial(&shown_name(&entry));
        match groups.last_mut() {
            Some((known, members)) if *known == letter => members.push(entry),
            _ => groups.push((letter, vec![entry])),
        }
    }
    groups
}

#[component]
fn ContactList() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let view = expect_context::<ContactsView>();
    let photos = Photos::provide();
    let list = NodeRef::<leptos::html::Nav>::new();
    Effect::new(move |_| {
        if let Some(list) = list.get() {
            photos.attach(&list);
        }
    });
    let entries = LocalResource::new(move || {
        let query = view.query.get();
        ui.dav_revision().track();
        async move { dav_api::list_contacts(&query).await }
    });
    view! {
        <nav node_ref=list class="contact-list" aria-label="Contact list">
            <Transition fallback=|| ()>
                {move || {
                    entries.get().map(|loaded| match loaded {
                        Ok(entries) => {
                            // The whole list: the photos of contacts that are gone can go.
                            if view.query.with_untracked(|query| query.trim().is_empty()) {
                                photos.keep_only(&entries);
                            }
                            let groups = grouped(entries);
                            view.order.set(groups.iter().flat_map(|(_, members)| members.iter().map(|entry| entry.id)).collect());
                            view! { <ContactGroups groups /> }.into_any()
                        }
                        Err(error) => view! { <p class="reader-error">{error}</p> }.into_any(),
                    })
                }}
            </Transition>
        </nav>
    }
}

#[component]
fn ContactGroups(groups: Vec<(String, Vec<ContactListEntry>)>) -> impl IntoView {
    let view = expect_context::<ContactsView>();
    if groups.is_empty() {
        let text = if view.query.with_untracked(|query| query.trim().is_empty()) {
            "No contacts yet."
        } else {
            "No contact matches."
        };
        return view! { <p class="contact-list-empty">{text}</p> }.into_any();
    }
    groups
        .into_iter()
        .map(|(letter, members)| {
            view! {
                <section class="contact-group">
                    <h2 class="contact-letter">{letter}</h2>
                    <ul>
                        {members.into_iter().map(|entry| view! { <ContactRow entry /> }).collect_view()}
                    </ul>
                </section>
            }
        })
        .collect_view()
        .into_any()
}

#[component]
fn ContactRow(entry: ContactListEntry) -> impl IntoView {
    let view = expect_context::<ContactsView>();
    let id = entry.id;
    let name = shown_name(&entry);
    let avatar = format!("avatar small tone-{}", format::avatar_tone(&name));
    let initials = format::initials(&name);
    // The photo comes row by row, so the list itself carries none; the initials show until it
    // is there, and stay if the contact turns out to have none (or it cannot be read).
    let row = NodeRef::<leptos::html::Button>::new();
    let photo = expect_context::<Photos>().of(&entry, row);
    let selected = move || view.selected.get() == Some(id);
    view! {
        <li>
            <button
                node_ref=row
                class="contact-row"
                class:selected=selected
                aria-current=move || selected().then_some("true")
                data-contact=id
                on:click=move |_| {
                    view.editing.set(None);
                    view.selected.set(Some(id));
                }
            >
                {move || match photo() {
                    Some(photo) => {
                        view! { <img class="avatar small contact-photo" src=photo alt="" aria-hidden="true" /> }
                            .into_any()
                    }
                    None => {
                        view! { <span class=avatar.clone() aria-hidden="true">{initials.clone()}</span> }
                            .into_any()
                    }
                }}
                <span class="contact-row-text">
                    <span class="contact-row-name ellipsis">{name}</span>
                    {entry.email.map(|email| view! { <span class="contact-row-email ellipsis">{email}</span> })}
                </span>
            </button>
        </li>
    }
}

#[component]
fn ContactCardView() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let view = expect_context::<ContactsView>();
    let details = LocalResource::new(move || {
        let selected = view.selected.get();
        ui.dav_revision().track();
        async move {
            match selected {
                Some(id) => dav_api::contact_details(id).await.map(Some),
                None => Ok(None),
            }
        }
    });
    view! {
        <Transition fallback=|| ()>
            {move || {
                details.get().map(|loaded| match loaded {
                    Ok(Some(details)) => view! { <ContactSheet details /> }.into_any(),
                    Ok(None) => view! {
                        <div class="empty-state">
                            <Icon icon=icondata::LuContact />
                            <h2>"No contact selected"</h2>
                            <p>"Pick a contact on the left, or press N to add one."</p>
                        </div>
                    }
                    .into_any(),
                    Err(error) => view! { <p class="reader-error">{error}</p> }.into_any(),
                })
            }}
        </Transition>
    }
}

/// The avatar of a contact: its photo, else its initials.
fn avatar(name: &str, photo: Option<String>) -> AnyView {
    if let Some(photo) = photo {
        view! { <img class="avatar large contact-photo" src=photo alt="" /> }.into_any()
    } else {
        let class = format!("avatar large tone-{}", format::avatar_tone(name));
        view! { <div class=class aria-hidden="true">{format::initials(name)}</div> }.into_any()
    }
}

#[component]
fn ContactSheet(details: ContactDetails) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let view = expect_context::<ContactsView>();
    let (details_id, details_book) = (details.id, details.address_book);
    let card = details.card.clone();
    let name = sheet_name(&card);
    let locked = details.read_only;
    let edit = {
        let details = details.clone();
        move |_| {
            view.editing.set(Some(Editing {
                id: Some(details.id),
                book: details.address_book,
                card: details.card.clone(),
            }));
        }
    };
    let delete = {
        let details = details.clone();
        move |_| view.deleting.set(Some(details.clone()))
    };
    let destinations = Memo::new(move |_| {
        ui.address_books()
            .with(|books| book_destinations(books, details_book))
    });
    let open_move = {
        let name = name.clone();
        move |_| {
            view.moved.set(Some((details_id, name.clone())));
            view.moving.set(Some(MoveRequest {
                title: format!("Move {name}"),
                hint: "Choose the address book it moves to.".to_owned(),
                destinations: destinations.get_untracked(),
            }));
        }
    };
    view! {
        <article class="contact-sheet">
            <header class="contact-head">
                {avatar(&name, details.photo.clone())}
                <div class="contact-title">
                    <h2>{name.clone()}</h2>
                    {(!card.organization.is_empty()).then(|| view! { <p class="contact-org">{card.organization.clone()}</p> })}
                    <p class="contact-book">
                        <Icon icon=icondata::LuBookUser />
                        <span class="contact-book-name ellipsis" data-tooltip=crate::move_dialog::long_name_hint(&details.address_book_name)>{details.address_book_name.clone()}</span>
                        {details.pending.then(|| view! { <span class="agenda-tag pending-tag">"Waiting to be saved"</span> })}
                    </p>
                </div>
                <div class="contact-actions">
                    <button data-shortcut="edit-contact" data-tooltip=format!("Edit contact  {}", keys::label("E")) disabled=locked on:click=edit>
                        <Icon icon=icondata::LuPencil />"Edit"
                    </button>
                    {move || (!destinations.with(Vec::is_empty)).then(|| view! {
                        <button class="icon-button" aria-label="Move to…" data-tooltip="Move to another address book"
                            disabled=locked on:click=open_move.clone()>
                            <Icon icon=icondata::LuFolderInput />
                        </button>
                    })}
                    <button class="icon-button danger" aria-label="Delete contact" data-tooltip=format!("Delete contact  {}", keys::label("Backspace"))
                        data-shortcut="delete-contact" disabled=locked on:click=delete>
                        <Icon icon=icondata::LuTrash2 />
                    </button>
                </div>
            </header>
            {locked.then(|| view! {
                <div class="banner">
                    <Icon icon=icondata::LuLock />
                    <div class="banner-text">
                        <strong>"Read-only address book"</strong>
                        <p>"The server lets you read this address book but not change it, so Hermod cannot edit or delete its contacts."</p>
                    </div>
                </div>
            })}
            <ContactFields card />
        </article>
    }
}

fn sheet_name(card: &ContactCard) -> String {
    [
        card.formatted_name.trim().to_owned(),
        format!("{} {}", card.given_name.trim(), card.family_name.trim())
            .trim()
            .to_owned(),
        card.organization.trim().to_owned(),
        card.emails
            .first()
            .map_or_else(String::new, |email| email.value.clone()),
    ]
    .into_iter()
    .find(|name| !name.is_empty())
    .unwrap_or_else(|| "(no name)".to_owned())
}

/// How a label shows (`work` → `Work`); no label shows as `fallback`.
pub(crate) fn label_text(label: Option<&str>, fallback: &str) -> String {
    let label = label.unwrap_or(fallback);
    let mut chars = label.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn labeled_rows(
    values: &[LabeledValue],
    fallback: &'static str,
    link: fn(&str) -> String,
) -> impl IntoView + use<> {
    values
        .iter()
        .map(|value| {
            let href = link(&value.value);
            view! {
                <dt>{label_text(value.label.as_deref(), fallback)}</dt>
                <dd><a href=href>{value.value.clone()}</a></dd>
            }
        })
        .collect_view()
}

#[component]
fn ContactFields(card: ContactCard) -> impl IntoView {
    let addresses = card.addresses.iter().map(|address| {
        let lines: Vec<String> = [
            address.street.clone(),
            format!("{} {}", address.postal_code, address.locality).trim().to_owned(),
            address.region.clone(),
            address.country.clone(),
        ]
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .collect();
        view! {
            <dt>{label_text(address.label.as_deref(), "address")}</dt>
            <dd class="contact-address">{lines.into_iter().map(|line| view! { <span>{line}</span> }).collect_view()}</dd>
        }
    }).collect_view();
    view! {
        <dl class="contact-fields">
            {labeled_rows(&card.emails, "email", |email| format!("mailto:{email}"))}
            {labeled_rows(&card.phones, "phone", |phone| format!("tel:{}", phone.replace(' ', "")))}
            {addresses}
            {card.birthday.clone().map(|birthday| view! { <dt>"Birthday"</dt><dd class="tabular">{birthday_text(&birthday)}</dd> })}
            {(!card.note.trim().is_empty()).then(|| view! { <dt>"Notes"</dt><dd class="contact-note">{card.note.clone()}</dd> })}
        </dl>
    }
}

/// `1988-06-14` as `14 June 1988`, `--04-12` as `12 April` (in the regional format); anything
/// else as it is.
fn birthday_text(birthday: &str) -> String {
    let (year, style, rest) = match birthday.strip_prefix("--") {
        // Any leap year, so 29 February reads too.
        Some(rest) => (Some(2000), Style::YEARLESS_DAY_MONTH, rest),
        None => match birthday.split_once('-') {
            Some((year, rest)) => (year.parse().ok(), Style::LONG_DATE, rest),
            None => (None, Style::LONG_DATE, birthday),
        },
    };
    let date = year
        .zip(rest.split_once('-'))
        .and_then(|(year, (month, day))| {
            jiff::civil::Date::new(year, month.parse().ok()?, day.parse().ok()?).ok()
        });
    let local = date.and_then(|date| date.to_zoned_datetime(jiff::tz::TimeZone::UTC).ok());
    local.map_or_else(
        || birthday.to_owned(),
        |local| dates::format(style, local.timestamp().as_second()),
    )
}

/// Moves the contact chosen for "Move to…" into `book`, then shows it there.
fn move_contact(ui: Ui, view: ContactsView, book: i64) {
    let Some((id, name)) = view.moved.get_untracked() else {
        return;
    };
    view.moved.set(None);
    let place = ui.address_books().with_untracked(|books| {
        books
            .iter()
            .find(|candidate| candidate.id == book)
            .map_or_default(|candidate| candidate.name.clone())
    });
    leptos::task::spawn_local(async move {
        if let Some(moved) = ui.report(dav_api::move_contact(id, book).await) {
            ui.notify(NoticeKind::Success, format!("{name} moved to {place}"));
            ui.load_calendars().await;
            view.select(moved);
        }
    });
}

#[component]
fn ConfirmDeleteContact() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let view = expect_context::<ContactsView>();
    let close = move || view.deleting.set(None);
    let name = move || {
        view.deleting
            .with(|details| details.as_ref().map(|details| sheet_name(&details.card)))
            .unwrap_or_default()
    };
    let confirm = move |_| {
        let Some(details) = view.deleting.get_untracked() else {
            return;
        };
        view.deleting.set(None);
        leptos::task::spawn_local(async move {
            if ui
                .report(dav_api::delete_contact(details.id).await)
                .is_some()
            {
                view.selected.set(None);
                ui.notify(
                    NoticeKind::Success,
                    format!("{} deleted", sheet_name(&details.card)),
                );
                ui.dav_revision().update(|revision| *revision += 1);
            }
        });
    };
    view! {
        <Modal open=Signal::derive(move || view.deleting.with(Option::is_some)) on_close=close>
            <div class="dialog-body">
                <div class="dialog-header">
                    <div class="dialog-icon danger-icon"><Icon icon=icondata::LuTrash2 /></div>
                    <div>
                        <h3>"Delete " {name} "?"</h3>
                        <p>"The contact is deleted here and on the server."</p>
                    </div>
                </div>
                <div class="dialog-actions">
                    <button type="button" on:click=move |_| close()>"Cancel"</button>
                    <button type="button" class="danger-button" autofocus on:click=confirm>"Delete"</button>
                </div>
            </div>
        </Modal>
    }
}

/// "Add to contacts" next to the sender in the reader; nothing if the sender is a contact
/// already or no address book can take one.
#[component]
pub(crate) fn AddSenderButton(name: String, address: Option<String>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let lookup = address.clone();
    let known = LocalResource::new(move || {
        let address = lookup.clone();
        ui.dav_revision().track();
        async move {
            let Some(address) = address else {
                return true;
            };
            dav_api::list_contacts(&address)
                .await
                .map_or(true, |found| {
                    found.iter().any(|entry| {
                        entry
                            .email
                            .as_deref()
                            .is_some_and(|email| email.eq_ignore_ascii_case(&address))
                    })
                })
        }
    });
    let writable = move || {
        ui.address_books()
            .with(|books| books.iter().any(|book| !book.read_only))
    };
    let add = move |_| {
        let card = sender_card(&name, address.as_deref());
        ui.contact_prefill().set(Some(card));
        ui.show(Screen::Contacts);
    };
    view! {
        <Show when=move || writable() && known.get() == Some(false)>
            <button class="icon-button add-sender" aria-label="Add sender to contacts"
                data-tooltip="Add to contacts" on:click=add.clone()>
                <Icon icon=icondata::LuUserPlus />
            </button>
        </Show>
    }
}

/// A new contact for the sender `name` <`address`>; a name that is just the address is none.
fn sender_card(name: &str, address: Option<&str>) -> ContactCard {
    let named = Some(name) != address;
    let (given_name, family_name) = if named {
        split_name(name)
    } else {
        Default::default()
    };
    ContactCard {
        formatted_name: if !named {
            String::new()
        } else if name.contains(',') {
            // "Lovelace, Ada" shows as "Ada Lovelace".
            format!("{given_name} {family_name}").trim().to_owned()
        } else {
            name.trim().to_owned()
        },
        given_name,
        family_name,
        emails: address
            .iter()
            .map(|email| LabeledValue {
                label: None,
                value: (*email).to_owned(),
            })
            .collect(),
        ..ContactCard::default()
    }
}

/// A sender's display name as given and family name: the last word is the family name
/// ("Ada King Lovelace": "Ada King", "Lovelace"), a comma puts the family name first
/// ("Lovelace, Ada"), and a single word is a given name only.
fn split_name(name: &str) -> (String, String) {
    let name = name.trim().trim_matches(',').trim();
    if let Some((family, given)) = name.split_once(',') {
        return (given.trim().to_owned(), family.trim().to_owned());
    }
    match name.rsplit_once(char::is_whitespace) {
        Some((given, family)) => (given.trim().to_owned(), family.to_owned()),
        None => (name.to_owned(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_senders_name_splits_into_given_and_family_name() {
        let split = split_name;
        let pair = |given: &str, family: &str| (given.to_owned(), family.to_owned());
        assert_eq!(split("Ada Lovelace"), pair("Ada", "Lovelace"));
        assert_eq!(
            split(" Ada  King   Lovelace "),
            pair("Ada  King", "Lovelace")
        );
        assert_eq!(split("Lovelace, Ada"), pair("Ada", "Lovelace"));
        assert_eq!(split("Lovelace,Ada King"), pair("Ada King", "Lovelace"));
        assert_eq!(split("Ada"), pair("Ada", ""));
        assert_eq!(split("Ada,"), pair("Ada", ""));
        assert_eq!(split(""), pair("", ""));
        let card = sender_card("Lovelace, Ada", Some("ada@example.org"));
        assert_eq!(
            (card.formatted_name.as_str(), card.given_name.as_str()),
            ("Ada Lovelace", "Ada")
        );
        assert_eq!(card.emails[0].value, "ada@example.org");
        let unnamed = sender_card("ada@example.org", Some("ada@example.org"));
        assert_eq!(unnamed.formatted_name, "");
        assert_eq!(unnamed.family_name, "");
    }

    #[test]
    fn contacts_are_filed_by_their_first_letter() {
        let entry = |id, name: &str| ContactListEntry {
            id,
            address_book: 1,
            name: Some(name.to_owned()),
            email: None,
            has_photo: false,
            version: String::new(),
        };
        let groups = grouped(vec![
            entry(1, "bob"),
            entry(2, "Ada"),
            entry(3, "Élodie"),
            entry(4, "anna"),
            entry(5, "Farah"),
            entry(6, "Emil"),
        ]);
        let letters: Vec<&str> = groups.iter().map(|(letter, _)| letter.as_str()).collect();
        assert_eq!(letters, ["A", "B", "E", "F"]);
        assert_eq!(groups[0].1.len(), 2);
        // Accented names file under their base letter, sorted among its names.
        let names: Vec<_> = groups[2].1.iter().map(|entry| entry.name.clone()).collect();
        assert_eq!(names, [Some("Élodie".to_owned()), Some("Emil".to_owned())]);
    }

    #[test]
    fn enter_on_a_focused_button_presses_it_instead_of_editing() {
        assert_eq!(action("Enter", false), Some(Action::Edit));
        assert_eq!(action("Enter", true), None);
        assert_eq!(action("e", true), Some(Action::Edit));
        assert_eq!(action("j", false), Some(Action::Step(true)));
    }

    #[test]
    fn birthdays_read_with_and_without_a_year() {
        assert_eq!(birthday_text("1988-06-14"), "14 June 1988");
        assert_eq!(birthday_text("--04-12"), "12 April");
        assert_eq!(birthday_text("--02-29"), "29 February");
        assert_eq!(birthday_text("1990-02-30"), "1990-02-30");
        assert_eq!(birthday_text("sometime"), "sometime");
    }
}
