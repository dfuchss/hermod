//! The contact editor: names, organization, several email addresses, phone numbers and postal
//! addresses with their labels, a birthday and notes. Only these fields change; everything
//! else in the vCard stays as it is (the engine writes just what changed).

use crate::contacts::ContactsView;
use crate::dav_api;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use crate::technical_text::technical_text;
use hermod_protocol::{AddressBookSummary, ContactCard, LabeledValue, PostalAddress};
use leptos::prelude::*;

/// A contact in the editor: an existing one (`id`) or a new one for the address book `book`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Editing {
    pub id: Option<i64>,
    pub book: i64,
    pub card: ContactCard,
}

/// The labels offered for email addresses and phone numbers (vCard TYPE values).
const EMAIL_LABELS: [&str; 3] = ["home", "work", "other"];
const PHONE_LABELS: [&str; 5] = ["cell", "home", "work", "fax", "other"];
const ADDRESS_LABELS: [&str; 3] = ["home", "work", "other"];

/// One row of a list of labeled values, with signals of its own so typing in it does not
/// redraw the others.
#[derive(Clone, Copy)]
struct Row {
    key: u32,
    label: RwSignal<String>,
    value: RwSignal<String>,
}

/// A postal address in the editor.
#[derive(Clone, Copy)]
struct AddressRow {
    key: u32,
    label: RwSignal<String>,
    street: RwSignal<String>,
    postal_code: RwSignal<String>,
    locality: RwSignal<String>,
    region: RwSignal<String>,
    country: RwSignal<String>,
}

/// The form's state.
#[derive(Clone, Copy)]
struct Form {
    formatted_name: RwSignal<String>,
    given_name: RwSignal<String>,
    family_name: RwSignal<String>,
    organization: RwSignal<String>,
    emails: RwSignal<Vec<Row>>,
    phones: RwSignal<Vec<Row>>,
    addresses: RwSignal<Vec<AddressRow>>,
    birthday: RwSignal<String>,
    note: RwSignal<String>,
    book: RwSignal<i64>,
    next_key: StoredValue<u32>,
}

impl Form {
    fn new(editing: &Editing) -> Self {
        let card = &editing.card;
        let form = Self {
            formatted_name: RwSignal::new(card.formatted_name.clone()),
            given_name: RwSignal::new(card.given_name.clone()),
            family_name: RwSignal::new(card.family_name.clone()),
            organization: RwSignal::new(card.organization.clone()),
            emails: RwSignal::new(Vec::new()),
            phones: RwSignal::new(Vec::new()),
            addresses: RwSignal::new(Vec::new()),
            birthday: RwSignal::new(card.birthday.clone().unwrap_or_default()),
            note: RwSignal::new(card.note.clone()),
            book: RwSignal::new(editing.book),
            next_key: StoredValue::new(0),
        };
        for email in &card.emails {
            form.add_row(form.emails, email);
        }
        for phone in &card.phones {
            form.add_row(form.phones, phone);
        }
        for address in &card.addresses {
            form.add_address(address);
        }
        form
    }

    fn key(self) -> u32 {
        let key = self.next_key.get_value();
        self.next_key.set_value(key + 1);
        key
    }

    fn add_row(self, rows: RwSignal<Vec<Row>>, value: &LabeledValue) {
        let row = Row {
            key: self.key(),
            label: RwSignal::new(value.label.clone().unwrap_or_default()),
            value: RwSignal::new(value.value.clone()),
        };
        rows.update(|rows| rows.push(row));
    }

    fn add_address(self, address: &PostalAddress) {
        let row = AddressRow {
            key: self.key(),
            label: RwSignal::new(address.label.clone().unwrap_or_default()),
            street: RwSignal::new(address.street.clone()),
            postal_code: RwSignal::new(address.postal_code.clone()),
            locality: RwSignal::new(address.locality.clone()),
            region: RwSignal::new(address.region.clone()),
            country: RwSignal::new(address.country.clone()),
        };
        self.addresses.update(|rows| rows.push(row));
    }

    /// The card the form describes; empty rows are left out.
    fn card(self) -> ContactCard {
        let labeled = |rows: RwSignal<Vec<Row>>| -> Vec<LabeledValue> {
            rows.get_untracked()
                .into_iter()
                .map(|row| LabeledValue {
                    label: Some(row.label.get_untracked()).filter(|label| !label.is_empty()),
                    value: row.value.get_untracked().trim().to_owned(),
                })
                .filter(|value| !value.value.is_empty())
                .collect()
        };
        ContactCard {
            formatted_name: self.formatted_name.get_untracked().trim().to_owned(),
            given_name: self.given_name.get_untracked().trim().to_owned(),
            family_name: self.family_name.get_untracked().trim().to_owned(),
            organization: self.organization.get_untracked().trim().to_owned(),
            emails: labeled(self.emails),
            phones: labeled(self.phones),
            addresses: self.addresses(),
            birthday: Some(self.birthday.get_untracked().trim().to_owned())
                .filter(|birthday| !birthday.is_empty()),
            note: self.note.get_untracked().trim().to_owned(),
        }
    }

    fn addresses(self) -> Vec<PostalAddress> {
        self.addresses
            .get_untracked()
            .into_iter()
            .map(|row| PostalAddress {
                label: Some(row.label.get_untracked()).filter(|label| !label.is_empty()),
                street: row.street.get_untracked().trim().to_owned(),
                locality: row.locality.get_untracked().trim().to_owned(),
                region: row.region.get_untracked().trim().to_owned(),
                postal_code: row.postal_code.get_untracked().trim().to_owned(),
                country: row.country.get_untracked().trim().to_owned(),
            })
            .filter(|address| {
                [
                    &address.street,
                    &address.locality,
                    &address.region,
                    &address.postal_code,
                    &address.country,
                ]
                .iter()
                .any(|part| !part.is_empty())
            })
            .collect()
    }
}

/// Why the card cannot be saved; None if it can.
fn problem(card: &ContactCard) -> Option<&'static str> {
    let named = [
        &card.formatted_name,
        &card.given_name,
        &card.family_name,
        &card.organization,
    ]
    .iter()
    .any(|part| !part.is_empty())
        || !card.emails.is_empty();
    if !named {
        return Some("Give the contact a name, an organization or an email address.");
    }
    let birthday_ok = card.birthday.as_deref().is_none_or(|birthday| {
        let digits = |part: &str, length: usize| part.len() == length && part.bytes().all(|byte| byte.is_ascii_digit());
        if let Some(rest) = birthday.strip_prefix("--") {
            rest.split_once('-').is_some_and(|(month, day)| digits(month, 2) && digits(day, 2))
        } else {
            let parts: Vec<&str> = birthday.split('-').collect();
            matches!(parts.as_slice(), [year, month, day] if digits(year, 4) && digits(month, 2) && digits(day, 2))
        }
    });
    (!birthday_ok).then_some("Write the birthday as 1990-04-21, or --04-21 without a year.")
}

#[component]
pub(crate) fn ContactEditor(editing: Editing) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let view = expect_context::<ContactsView>();
    let form = Form::new(&editing);
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let id = editing.id;
    let save = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let card = form.card();
        if let Some(problem) = problem(&card) {
            error.set(Some(problem.to_owned()));
            return;
        }
        saving.set(true);
        leptos::task::spawn_local(async move {
            let result = match id {
                Some(id) => dav_api::update_contact(id, &card).await.map(|()| id),
                None => dav_api::create_contact(form.book.get_untracked(), &card).await,
            };
            saving.set(false);
            match result {
                Ok(saved) => {
                    ui.notify(NoticeKind::Success, "Contact saved");
                    view.editing.set(None);
                    view.select(saved);
                    // Reloads the address books too (their counts; bumps the revision).
                    ui.load_calendars().await;
                }
                Err(message) => error.set(Some(crate::errors::readable(&message).text)),
            }
        });
    };
    let cancel = move |_| view.editing.set(None);
    let title = if id.is_some() {
        "Edit contact"
    } else {
        "New contact"
    };
    view! {
        <form class="form contact-editor" on:submit=save
            on:keydown=move |event| if event.key() == "Escape" && !crate::keys::is_composing(&event) { event.prevent_default(); view.editing.set(None); }>
            <h2 class="editor-title">{title}</h2>
            {id.is_none().then(|| view! { <BookChoice book=form.book /> })}
            <NameFields form />
            <LabeledRows legend="Email" rows=form.emails form labels=&EMAIL_LABELS kind="email" placeholder="name@example.org" />
            <LabeledRows legend="Phone" rows=form.phones form labels=&PHONE_LABELS kind="tel" placeholder="+49 431 555 0100" />
            <AddressRows form />
            <fieldset class="form-section">
                <legend>"More"</legend>
                <label>"Birthday" <input bind:value=form.birthday placeholder="1990-04-21 or --04-21" inputmode="numeric" /></label>
                <label>"Notes" <textarea rows="4" bind:value=form.note /></label>
            </fieldset>
            {move || error.get().map(|error| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{error}</p> })}
            <div class="dialog-actions editor-actions">
                <button type="button" on:click=cancel>"Cancel"</button>
                <button type="submit" class="primary" disabled=move || saving.get()>"Save"</button>
            </div>
        </form>
    }
}

/// The writable address books by the account they are listed under (Local under "On this
/// device"), accounts in the order they first appear.
fn book_groups(books: &[AddressBookSummary]) -> Vec<(String, Vec<AddressBookSummary>)> {
    let mut groups: Vec<(String, Vec<AddressBookSummary>)> = Vec::new();
    for book in books.iter().filter(|book| !book.read_only) {
        let group = crate::move_dialog::book_group(book);
        match groups.iter_mut().find(|(known, _)| *known == group) {
            Some((_, members)) => members.push(book.clone()),
            None => groups.push((group, vec![book.clone()])),
        }
    }
    groups
}

#[component]
fn BookChoice(book: RwSignal<i64>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <label>
            "Address book"
            <select on:change=move |event| {
                if let Ok(id) = event_target_value(&event).parse() {
                    book.set(id);
                }
            }>
                {move || book_groups(&ui.address_books().get()).into_iter().map(|(group, members)| {
                    let options = members.into_iter().map(|candidate| {
                        let selected = candidate.id == book.get_untracked();
                        view! { <option value=candidate.id.to_string() selected=selected>{candidate.name}</option> }
                    }).collect_view();
                    view! { <optgroup label=group>{options}</optgroup> }
                }).collect_view()}
            </select>
        </label>
    }
}

#[component]
fn NameFields(form: Form) -> impl IntoView {
    view! {
        <fieldset class="form-section">
            <legend>"Name"</legend>
            <div class="field-pair">
                <label>"First name" <input bind:value=form.given_name autofocus autocomplete="off" /></label>
                <label>"Last name" <input bind:value=form.family_name autocomplete="off" /></label>
            </div>
            <label>
                "Display name"
                <input bind:value=form.formatted_name autocomplete="off"
                    placeholder=move || format!("{} {}", form.given_name.get(), form.family_name.get()).trim().to_owned() />
            </label>
            <label>"Organization" <input bind:value=form.organization autocomplete="off" /></label>
        </fieldset>
    }
}

/// The `<option>`s of a label choice, with the row's current label if it is not offered.
fn label_options(labels: &'static [&'static str], current: &str) -> impl IntoView + use<> {
    let mut options: Vec<(String, String)> = vec![(String::new(), "No label".to_owned())];
    options.extend(labels.iter().map(|label| {
        (
            (*label).to_owned(),
            crate::contacts::label_text(Some(label), ""),
        )
    }));
    if !current.is_empty() && !labels.contains(&current) {
        options.push((
            current.to_owned(),
            crate::contacts::label_text(Some(current), ""),
        ));
    }
    let current = current.to_owned();
    options
        .into_iter()
        .map(|(value, text)| {
            let selected = value == current;
            view! { <option value=value selected=selected>{text}</option> }
        })
        .collect_view()
}

#[component]
fn LabeledRows(
    legend: &'static str,
    rows: RwSignal<Vec<Row>>,
    form: Form,
    labels: &'static [&'static str],
    kind: &'static str,
    placeholder: &'static str,
) -> impl IntoView {
    view! {
        <fieldset class="form-section">
            <legend>{legend}</legend>
            <For each=move || rows.get() key=|row| row.key children=move |row| {
                let remove = move |_| rows.update(|rows| rows.retain(|known| known.key != row.key));
                view! {
                    <div class="labeled-row">
                        <select aria-label="Label" on:change=move |event| row.label.set(event_target_value(&event))>
                            {label_options(labels, &row.label.get_untracked())}
                        </select>
                        <input {..technical_text()} type=kind bind:value=row.value placeholder=placeholder aria-label=legend />
                        <button type="button" class="icon-button" aria-label=format!("Remove {}", legend.to_lowercase()) on:click=remove>
                            <Icon icon=icondata::LuX />
                        </button>
                    </div>
                }
            } />
            <button type="button" class="ghost small add-row" on:click=move |_| form.add_row(rows, &LabeledValue::default())>
                <Icon icon=icondata::LuPlus />{format!("Add {}", legend.to_lowercase())}
            </button>
        </fieldset>
    }
}

#[component]
fn AddressRows(form: Form) -> impl IntoView {
    let rows = form.addresses;
    view! {
        <fieldset class="form-section">
            <legend>"Address"</legend>
            <For each=move || rows.get() key=|row| row.key children=move |row| {
                let remove = move |_| rows.update(|rows| rows.retain(|known| known.key != row.key));
                view! {
                    <div class="address-row">
                        <div class="labeled-row">
                            <select aria-label="Label" on:change=move |event| row.label.set(event_target_value(&event))>
                                {label_options(&ADDRESS_LABELS, &row.label.get_untracked())}
                            </select>
                            <input bind:value=row.street placeholder="Street" aria-label="Street" />
                            <button type="button" class="icon-button" aria-label="Remove address" on:click=remove>
                                <Icon icon=icondata::LuX />
                            </button>
                        </div>
                        <div class="address-grid">
                            <input bind:value=row.postal_code placeholder="Postal code" aria-label="Postal code" />
                            <input bind:value=row.locality placeholder="City" aria-label="City" />
                            <input bind:value=row.region placeholder="Region" aria-label="Region" />
                            <input bind:value=row.country placeholder="Country" aria-label="Country" />
                        </div>
                    </div>
                }
            } />
            <button type="button" class="ghost small add-row" on:click=move |_| form.add_address(&PostalAddress::default())>
                <Icon icon=icondata::LuPlus />"Add address"
            </button>
        </fieldset>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contact_needs_something_to_call_it_and_a_readable_birthday() {
        assert!(problem(&ContactCard::default()).is_some());
        let named = ContactCard {
            given_name: "Ada".to_owned(),
            ..ContactCard::default()
        };
        assert_eq!(problem(&named), None);
        for (birthday, fine) in [
            ("1990-04-21", true),
            ("--04-21", true),
            ("21.04.1990", false),
            ("--4-21", false),
        ] {
            let card = ContactCard {
                birthday: Some(birthday.to_owned()),
                ..named.clone()
            };
            assert_eq!(problem(&card).is_none(), fine, "{birthday}");
        }
    }
}
