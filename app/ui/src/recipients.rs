//! An address field with recipient suggestions: contacts and addresses seen in mail complete
//! the entry being typed (the text after the last comma). Arrow keys move through the list,
//! Enter or Tab take the highlighted one, Escape closes it; a click takes one too. Without a
//! list, Enter finishes the typed address (a comma follows, ready for the next one); it never
//! sends the message.

use crate::api;
use crate::format;
use crate::icon::Icon;
use crate::technical_text::technical_text;
use hermod_protocol::{Person, RecipientSuggestion, SuggestionSource};
use leptos::prelude::*;
use leptos::web_sys::KeyboardEvent;

/// Waits this long after the last key before asking, so fast typing asks once.
const DEBOUNCE_MS: u32 = 90;

/// The suggestions shown for one field and which of them is highlighted.
#[derive(Clone, Copy)]
struct Suggester {
    value: RwSignal<String>,
    suggestions: RwSignal<Vec<RecipientSuggestion>>,
    highlighted: RwSignal<usize>,
    /// Bumped on every keystroke: only the answer to the latest query is shown.
    generation: StoredValue<u64>,
    on_change: Callback<()>,
}

impl Suggester {
    fn new(value: RwSignal<String>, on_change: Callback<()>) -> Self {
        Self {
            value,
            suggestions: RwSignal::new(Vec::new()),
            highlighted: RwSignal::new(0),
            generation: StoredValue::new(0),
            on_change,
        }
    }

    fn is_open(self) -> bool {
        self.suggestions.with(|found| !found.is_empty())
    }

    fn close(self) {
        self.generation.update_value(|current| *current += 1);
        self.suggestions.set(Vec::new());
    }

    /// Asks for suggestions for the entry being typed, once typing pauses.
    fn ask(self, text: &str) {
        self.close();
        let current = self.generation.get_value();
        let query = current_entry(text).to_owned();
        if query.is_empty() {
            return;
        }
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(DEBOUNCE_MS).await;
            // The field may be gone meanwhile (the event editor closed), its signals with it.
            if self.generation.try_get_value() != Some(current) {
                return;
            }
            let found = api::suggest_recipients(&query).await.unwrap_or_default();
            if self.generation.try_get_value() == Some(current) {
                let _ = self.highlighted.try_set(0);
                let _ = self.suggestions.try_set(found);
            }
        });
    }

    /// Replaces the entry being typed with suggestion `index`.
    fn take(self, index: usize) {
        let Some(chosen) = self
            .suggestions
            .with_untracked(|found| found.get(index).cloned())
        else {
            return;
        };
        self.value.update(|text| *text = complete(text, &chosen));
        self.close();
        self.on_change.run(());
    }

    /// Finishes the address typed so far, as taking a suggestion does.
    fn finish_entry(self) {
        let finished = self.value.with_untracked(|text| finish(text));
        if let Some(finished) = finished {
            self.value.set(finished);
            self.on_change.run(());
        }
    }

    /// The field's text changed to `typed`: the entry being typed, asked for suggestions.
    fn type_text(self, typed: &str) {
        let text = self.value.with_untracked(|text| replace_entry(text, typed));
        self.value.set(text.clone());
        self.ask(&text);
    }

    /// Backspace in the empty field takes the last chip back; other keys go to [`Self::key`].
    fn key_down(self, event: &KeyboardEvent) {
        // An input method's keys (keyCode 229) are its own, Backspace too.
        if crate::keys::is_composing(event) {
            return;
        }
        let empty = self
            .value
            .with_untracked(|text| current_entry(text).is_empty());
        if event.key() == "Backspace" && empty {
            let count = self.value.with_untracked(|text| entries(text).len());
            if count > 0 {
                event.prevent_default();
                remove_entry(self.value, count - 1, self.on_change);
            }
            return;
        }
        self.key(event);
    }

    /// The left arrow in the empty field goes to the last chip; true if it did.
    fn to_chips(self, event: &KeyboardEvent, field: NodeRef<leptos::html::Div>) -> bool {
        if event.key() != "ArrowLeft" || crate::keys::is_composing(event) {
            return false;
        }
        let (empty, count) = self
            .value
            .with_untracked(|text| (current_entry(text).is_empty(), entries(text).len()));
        if !empty || count == 0 {
            return false;
        }
        event.prevent_default();
        self.close();
        focus_chip(field, count - 1);
        true
    }

    /// Leaving the field closes the list and finishes the address typed.
    fn leave(self) {
        self.close();
        self.finish_entry();
    }

    fn key(self, event: &KeyboardEvent) {
        // Enter also confirms what an input method composes; that is not a choice here. With
        // Cmd or Ctrl it sends the message (the compose window's own key).
        if crate::keys::is_composing(event) || event.meta_key() || event.ctrl_key() {
            return;
        }
        let count = self.suggestions.with_untracked(Vec::len);
        if count == 0 {
            if event.key() == "Enter" {
                // Never the form's implicit submission: that would send the message.
                event.prevent_default();
                self.finish_entry();
            }
            return;
        }
        match event.key().as_str() {
            "ArrowDown" => self
                .highlighted
                .update(|index| *index = (*index + 1) % count),
            "ArrowUp" => self
                .highlighted
                .update(|index| *index = (*index + count - 1) % count),
            "Enter" | "Tab" => self.take(self.highlighted.get_untracked()),
            "Escape" => {
                // Closes the list, not the compose window.
                event.stop_propagation();
                self.close();
            }
            _ => return,
        }
        event.prevent_default();
    }
}

/// `value` holds the comma-separated addresses; `on_change` runs when an entry was completed
/// or the field was left (to look up the recipients' keys). The finished addresses show as
/// chips before the text field, which holds the address being typed; Backspace in the empty
/// field takes the last chip back, leaving the field finishes what was typed.
#[component]
pub(crate) fn RecipientInput(
    value: RwSignal<String>,
    #[prop(into)] id: String,
    /// The field's name (To, Cc, Bcc), for its list of chips.
    label: &'static str,
    #[prop(optional, into)] placeholder: String,
    #[prop(optional)] autofocus: bool,
    #[prop(optional)] required: bool,
    #[prop(into)] on_change: Callback<()>,
) -> impl IntoView {
    // Addresses the window opens with (an answer's) are chips from the start.
    if let Some(finished) = value.with_untracked(|text| finish(text)) {
        value.set(finished);
    }
    let suggester = Suggester::new(value, on_change);
    let list_id = format!("{id}-suggestions");
    let active_option = {
        let list_id = list_id.clone();
        move || {
            suggester
                .is_open()
                .then(|| format!("{list_id}-{}", suggester.highlighted.get()))
        }
    };
    let typed = move || value.with(|text| text[entry_start(text)..].trim_start().to_owned());
    let input_ref = NodeRef::<leptos::html::Input>::new();
    let field = NodeRef::<leptos::html::Div>::new();
    let chips_label = format!("{label} recipients");
    view! {
        <div
            class="recipient-input"
            node_ref=field
            on:click=move |_| focus_input(input_ref)
        >
            <RecipientChips value on_change label=chips_label field input=input_ref />
            <input
                {..technical_text()}
                id=id
                type="text"
                role="combobox"
                autocomplete="off"
                aria-autocomplete="list"
                aria-controls=list_id.clone()
                aria-expanded=move || suggester.is_open().to_string()
                aria-activedescendant=active_option
                placeholder=move || value.with(|text| entries(text).is_empty()).then(|| placeholder.clone())
                autofocus=autofocus
                required=move || required && value.with(|text| entries(text).is_empty())
                node_ref=input_ref
                prop:value=typed
                on:input=move |event| suggester.type_text(&event_target_value(&event))
                on:keydown=move |event| if !suggester.to_chips(&event, field) { suggester.key_down(&event) }
                on:blur=move |_| suggester.leave()
                on:change=move |_| on_change.run(())
            />
            <Show when=move || suggester.is_open()>
                <SuggestionList suggester list_id=list_id.clone() />
            </Show>
        </div>
    }
}

/// Takes entry `index` out of the addresses in `value`.
fn remove_entry(value: RwSignal<String>, index: usize, on_change: Callback<()>) {
    value.update(|text| *text = without_entry(text, index));
    on_change.run(());
}

/// Puts finished entry `index` back into the text field to be edited; what was being typed
/// there becomes a chip.
fn edit_entry(value: RwSignal<String>, index: usize, input: NodeRef<leptos::html::Input>) {
    value.update(|text| *text = editing_entry(text, index));
    focus_input(input);
}

fn focus_input(input: NodeRef<leptos::html::Input>) {
    if let Some(input) = input.get_untracked() {
        let _ = input.focus();
    }
}

/// Focuses chip `index` of the field.
fn focus_chip(field: NodeRef<leptos::html::Div>, index: usize) {
    use leptos::wasm_bindgen::JsCast;
    let Some(field) = field.get_untracked() else {
        return;
    };
    let Ok(chips) = field.query_selector_all(".recipient-chip") else {
        return;
    };
    let chip = u32::try_from(index)
        .ok()
        .and_then(|index| chips.item(index))
        .and_then(|chip| chip.dyn_into::<leptos::web_sys::HtmlElement>().ok());
    if let Some(chip) = chip {
        let _ = chip.focus();
    }
}

/// Where the chips of a field and its text field are, for moving between them.
#[derive(Clone, Copy)]
struct ChipField {
    value: RwSignal<String>,
    on_change: Callback<()>,
    field: NodeRef<leptos::html::Div>,
    input: NodeRef<leptos::html::Input>,
}

impl ChipField {
    /// Keys on chip `index`: arrows move between the chips and to the text field, Backspace or
    /// Delete remove it, Enter or F2 edit it.
    fn key(self, event: &KeyboardEvent, index: usize) {
        // Cmd or Ctrl+Enter sends the message (the compose window's own key).
        if event.meta_key() || event.ctrl_key() || event.alt_key() {
            return;
        }
        let count = self.value.with_untracked(|text| entries(text).len());
        match event.key().as_str() {
            "ArrowLeft" => focus_chip(self.field, index.saturating_sub(1)),
            "ArrowRight" if index + 1 < count => focus_chip(self.field, index + 1),
            "ArrowRight" | "End" => focus_input(self.input),
            "Home" => focus_chip(self.field, 0),
            "Backspace" | "Delete" => {
                remove_entry(self.value, index, self.on_change);
                focus_input(self.input);
            }
            "Enter" | "F2" => edit_entry(self.value, index, self.input),
            _ => return,
        }
        event.prevent_default();
    }
}

/// The finished addresses of a field as chips, each with a button that removes it. A chip is
/// reached with the left arrow from the start of the text field; double-click, Enter or F2 edit
/// it, Backspace or Delete remove it.
#[component]
fn RecipientChips(
    value: RwSignal<String>,
    on_change: Callback<()>,
    label: String,
    field: NodeRef<leptos::html::Div>,
    input: NodeRef<leptos::html::Input>,
) -> impl IntoView {
    let chip_field = ChipField {
        value,
        on_change,
        field,
        input,
    };
    let chips = move || {
        value
            .with(|text| {
                entries(text)
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .into_iter()
            .enumerate()
            .map(|(index, entry)| view! { <RecipientChip chip_field index entry /> })
            .collect_view()
    };
    view! {
        <Show when=move || value.with(|text| !entries(text).is_empty())>
            <ul class="recipient-chips" aria-label=label.clone()>{chips}</ul>
        </Show>
    }
}

#[component]
fn RecipientChip(chip_field: ChipField, index: usize, entry: String) -> impl IntoView {
    let (shown, address) = chip_text(&entry);
    let invalid = !is_address(&entry);
    let title = if invalid {
        format!("Not a valid address: {entry}")
    } else {
        entry
    };
    view! {
        <li
            class="recipient-chip"
            class:invalid=invalid
            title=title
            tabindex="-1"
            aria-keyshortcuts="Enter F2 Delete Backspace"
            on:keydown=move |event| chip_field.key(&event, index)
            on:dblclick=move |event| {
                event.stop_propagation();
                edit_entry(chip_field.value, index, chip_field.input);
            }
            on:click=|event| event.stop_propagation()
        >
            <span class="ellipsis">{shown.clone()}</span>
            {address.map(|address| view! { " "<span class="chip-address ellipsis">{address}</span> })}
            {invalid.then(|| view! { <span class="visually-hidden">", not a valid address"</span> })}
            <button
                type="button"
                class="chip-remove"
                tabindex="-1"
                aria-label=format!("Remove {shown}")
                on:mousedown=|event| event.prevent_default()
                on:click=move |event| {
                    event.stop_propagation();
                    remove_entry(chip_field.value, index, chip_field.on_change);
                    focus_input(chip_field.input);
                }
            >
                <Icon icon=icondata::LuX />
            </button>
        </li>
    }
}

#[component]
fn SuggestionList(suggester: Suggester, list_id: String) -> impl IntoView {
    let rows = {
        let list_id = list_id.clone();
        move || {
            suggester
                .suggestions
                .get()
                .into_iter()
                .enumerate()
                .map(|(index, suggestion)| {
                    view! {
                        <SuggestionRow
                            suggestion
                            id=format!("{list_id}-{index}")
                            selected=Signal::derive(move || suggester.highlighted.get() == index)
                            on_hover=move || suggester.highlighted.set(index)
                            on_take=move || suggester.take(index)
                        />
                    }
                })
                .collect_view()
        }
    };
    view! {
        <ul class="suggestions" id=list_id role="listbox" aria-label="Suggested recipients">
            {rows}
        </ul>
    }
}

#[component]
fn SuggestionRow(
    suggestion: RecipientSuggestion,
    id: String,
    selected: Signal<bool>,
    on_hover: impl Fn() + 'static,
    on_take: impl Fn() + 'static,
) -> impl IntoView {
    let label = suggestion
        .name
        .clone()
        .unwrap_or_else(|| suggestion.email.clone());
    let avatar = format!("avatar tone-{}", format::avatar_tone(&label));
    let initials = format::initials(&label);
    let (badge, badge_title) = match suggestion.source {
        SuggestionSource::Contact => ("Contact", "From your address book"),
        SuggestionSource::Mail => ("Recent", "From mail you sent or received"),
    };
    let address = suggestion.name.is_some().then(|| suggestion.email.clone());
    view! {
        <li
            id=id
            role="option"
            class="suggestion"
            class:selected=selected
            aria-selected=move || selected.get().to_string()
            on:mouseenter=move |_| on_hover()
            // Mousedown, not click: the field keeps its focus.
            on:mousedown=move |event| {
                event.prevent_default();
                on_take();
            }
        >
            <span class=avatar aria-hidden="true">{initials}</span>
            <span class="suggestion-text">
                <span class="suggestion-name">{label}</span>
                {address.map(|address| view! { <span class="suggestion-address">{address}</span> })}
            </span>
            <span class="suggestion-source" class:contact=suggestion.source == SuggestionSource::Contact title=badge_title>
                {badge}
            </span>
        </li>
    }
}

/// Where the separators (`,` or `;`) between the entries of `text` are: outside quotes and
/// `<…>`.
fn separators(text: &str) -> Vec<usize> {
    let mut quoted = false;
    let mut escaped = false;
    let mut angle = false;
    let mut found = Vec::new();
    for (index, character) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            // A quoted-pair (`\"`) inside a quoted name ends nothing.
            '\\' if quoted => escaped = true,
            '"' if !angle => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' | ';' if !quoted && !angle => found.push(index),
            _ => {}
        }
    }
    found
}

/// Where the entry being typed starts: after the last separator.
fn entry_start(text: &str) -> usize {
    separators(text).last().map_or(0, |index| index + 1)
}

/// The finished entries of `text` (before the entry being typed), trimmed, empty ones left
/// out.
fn entries(text: &str) -> Vec<&str> {
    let mut start = 0;
    let mut found = Vec::new();
    for index in separators(text) {
        let entry = text[start..index].trim();
        if !entry.is_empty() {
            found.push(entry);
        }
        start = index + 1;
    }
    found
}

/// The finished entries of `text` followed by `typed`, in the form the field keeps.
fn join_entries(finished: &[&str], typed: &str) -> String {
    if finished.is_empty() {
        typed.to_owned()
    } else {
        format!("{}, {typed}", finished.join(", "))
    }
}

/// `text` with the entry being typed replaced by `typed`.
fn replace_entry(text: &str, typed: &str) -> String {
    join_entries(&entries(text), typed)
}

/// `text` without finished entry `index`, the entry being typed kept.
fn without_entry(text: &str, index: usize) -> String {
    let mut finished = entries(text);
    if index < finished.len() {
        finished.remove(index);
    }
    join_entries(&finished, text[entry_start(text)..].trim_start())
}

/// `text` with finished entry `index` taken out and put in the place of the entry being typed;
/// what was being typed is finished first.
fn editing_entry(text: &str, index: usize) -> String {
    let mut finished = entries(text);
    if index >= finished.len() {
        return text.to_owned();
    }
    let edited = finished.remove(index);
    let typed = text[entry_start(text)..].trim();
    if !typed.is_empty() {
        finished.push(typed);
    }
    join_entries(&finished, edited)
}

/// The address of an entry: inside `<…>`, else the entry itself.
fn address_of(entry: &str) -> &str {
    let entry = entry.trim();
    match entry.rfind('<') {
        Some(open) => entry[open + 1..].trim_end_matches('>').trim(),
        None => entry,
    }
}

/// Whether an entry holds something that can be an address: one `@` with text before and a
/// domain after it, no spaces.
fn is_address(entry: &str) -> bool {
    let address = address_of(entry);
    let Some((local, domain)) = address.rsplit_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !local.contains('@')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !address
            .chars()
            .any(|character| character.is_whitespace() || character == '<' || character == '>')
}

/// What a chip shows of an entry: the name (`Name <address>`, quotes taken off) and the
/// address beside it, else the address alone. The address is always shown: a name alone could
/// pass for anyone (a reply goes to whatever a mail's `Reply-To` names, under any name).
fn chip_text(entry: &str) -> (String, Option<String>) {
    let entry = entry.trim();
    let Some(open) = entry.rfind('<') else {
        return (entry.to_owned(), None);
    };
    let address = address_of(entry);
    let name = entry[..open].trim();
    let name = name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
        .map_or_else(
            || name.to_owned(),
            |name| name.replace("\\\"", "\"").replace("\\\\", "\\"),
        );
    if name.is_empty() || name == address {
        (address.to_owned(), None)
    } else {
        (name, Some(address.to_owned()))
    }
}

/// The entry being typed, as a query (without spaces and quotes around it).
fn current_entry(text: &str) -> &str {
    text[entry_start(text)..]
        .trim_matches(|character: char| character.is_whitespace() || character == '"')
}

/// `text` with the entry being typed replaced by `chosen`, ready for the next one.
fn complete(text: &str, chosen: &RecipientSuggestion) -> String {
    let before = text[..entry_start(text)].trim_end();
    let separator = if before.is_empty() { "" } else { " " };
    format!("{before}{separator}{}, ", mailbox(chosen))
}

/// `text` with the entry being typed finished by a separator, ready for the next one; None if
/// nothing is being typed.
fn finish(text: &str) -> Option<String> {
    if current_entry(text).is_empty() {
        return None;
    }
    Some(format!("{}, ", text.trim_end()))
}

/// The people in an address field (its finished entries and the one being typed), as name
/// and address: `Name <address>` or a bare address.
pub(crate) fn people(text: &str) -> Vec<Person> {
    let mut found: Vec<Person> = entries(text).into_iter().map(person).collect();
    let typed = text[entry_start(text)..].trim();
    if !typed.is_empty() {
        found.push(person(typed));
    }
    found
}

fn person(entry: &str) -> Person {
    let entry = entry.trim();
    match entry.rfind('<') {
        Some(open) if entry.ends_with('>') => {
            let email = entry[open + 1..entry.len() - 1].trim();
            let name = entry[..open].trim();
            let name = name
                .strip_prefix('"')
                .and_then(|name| name.strip_suffix('"'))
                .map_or_else(
                    || name.to_owned(),
                    |quoted| quoted.replace("\\\"", "\"").replace("\\\\", "\\"),
                );
            Person {
                name: Some(name.trim())
                    .filter(|name| !name.is_empty() && !repeats_address(name, email))
                    .map(str::to_owned),
                email: email.to_owned(),
            }
        }
        _ => Person {
            name: None,
            email: entry.trim_matches('"').to_owned(),
        },
    }
}

/// Whether `name` is only the address `email` again, as many programs write it: no name.
fn repeats_address(name: &str, email: &str) -> bool {
    name.eq_ignore_ascii_case(email)
}

/// The text of an address field holding `people`, each a finished entry.
pub(crate) fn people_text(people: &[Person]) -> String {
    people.iter().fold(String::new(), |mut text, person| {
        text.push_str(&mailbox_text(person.name.as_deref(), &person.email));
        text.push_str(", ");
        text
    })
}

/// `Name <address>`, the name quoted when it holds characters with a meaning in addresses.
fn mailbox(suggestion: &RecipientSuggestion) -> String {
    mailbox_text(suggestion.name.as_deref(), &suggestion.email)
}

/// `Name <address>` for `name` and `email`, the name quoted when it holds characters with a
/// meaning in addresses; the address alone for a name that only repeats it.
fn mailbox_text(name: Option<&str>, email: &str) -> String {
    // Line breaks or other control characters (from a vCard or a header) become spaces.
    let name = name.map(|name| {
        name.chars()
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .collect::<String>()
    });
    match name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() && !repeats_address(name, email) => {
            let special = name
                .chars()
                .any(|character| "()<>[]:;@\\,.\"".contains(character));
            if special {
                let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{escaped}\" <{email}>")
            } else {
                format!("{name} <{email}>")
            }
        }
        _ => email.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggestion(name: Option<&str>, email: &str) -> RecipientSuggestion {
        RecipientSuggestion {
            name: name.map(str::to_owned),
            email: email.to_owned(),
            source: SuggestionSource::Contact,
        }
    }

    #[test]
    fn people_survive_the_field_and_back() {
        let invited = vec![
            Person {
                name: Some("Doe, Jane \"JD\"".to_owned()),
                email: "jane@example.org".to_owned(),
            },
            Person {
                name: None,
                email: "bob@example.org".to_owned(),
            },
            Person {
                name: Some("Ann".to_owned()),
                email: "ann@example.org".to_owned(),
            },
        ];
        let text = people_text(&invited);
        assert_eq!(people(&text), invited);
        // The entry being typed counts too.
        let typed = format!("{text}cleo@example.org");
        assert_eq!(people(&typed).len(), 4);
        assert_eq!(people("").len(), 0);
    }

    #[test]
    fn a_name_that_repeats_the_address_is_none() {
        let recent = suggestion(Some("Ann@example.org"), "ann@example.org");
        let picked = complete("an", &recent);
        assert_eq!(picked, "ann@example.org, ");
        let ann = Person {
            name: None,
            email: "ann@example.org".to_owned(),
        };
        assert_eq!(people(&picked), std::slice::from_ref(&ann));
        // Pasted or typed.
        assert_eq!(people("\"ann@example.org\" <ann@example.org>"), [ann]);
        // Another address as the name is kept: it is not the same.
        assert_eq!(
            people("\"boss@example.org\" <ann@example.org>")[0]
                .name
                .as_deref(),
            Some("boss@example.org")
        );
    }

    #[test]
    fn the_entry_after_the_last_separator_is_completed() {
        assert_eq!(current_entry("ada"), "ada");
        assert_eq!(current_entry("ann@example.org, gr"), "gr");
        assert_eq!(
            current_entry("\"Doe, Jane\" <jane@example.org>, \"Ho"),
            "Ho"
        );
        assert_eq!(current_entry("ann@example.org, "), "");
        let grace = suggestion(Some("Grace Hopper"), "grace@example.invalid");
        assert_eq!(
            complete("ann@example.org,gr", &grace),
            "ann@example.org, Grace Hopper <grace@example.invalid>, "
        );
        assert_eq!(
            complete("gr", &grace),
            "Grace Hopper <grace@example.invalid>, "
        );
    }

    /// Enter in a recipient field finishes the typed address instead of sending the message.
    #[test]
    fn enter_finishes_the_typed_address() {
        assert_eq!(
            finish("ada@example.org").as_deref(),
            Some("ada@example.org, ")
        );
        assert_eq!(
            finish("ann@example.org, \"Doe, Jane\" <jane@example.org> ").as_deref(),
            Some("ann@example.org, \"Doe, Jane\" <jane@example.org>, ")
        );
        assert_eq!(finish(""), None);
        assert_eq!(finish("ann@example.org, "), None, "finished already");
    }

    #[test]
    fn an_escaped_quote_in_a_name_does_not_hide_the_separator() {
        let text = "\"O\\\"Brien\" <ob@example.invalid>, gr";
        assert_eq!(current_entry(text), "gr");
        let grace = suggestion(Some("Grace Hopper"), "grace@example.invalid");
        assert_eq!(
            complete(text, &grace),
            "\"O\\\"Brien\" <ob@example.invalid>, Grace Hopper <grace@example.invalid>, "
        );
        // What `mailbox` writes is read back as one entry.
        let quoted = mailbox(&suggestion(Some("O\"Brien, Pat"), "pat@example.invalid"));
        assert_eq!(current_entry(&format!("{quoted}, ")), "");
    }

    #[test]
    fn control_characters_in_names_become_spaces() {
        assert_eq!(
            mailbox(&suggestion(
                Some("Eve\r\nBcc: x@example.invalid"),
                "eve@example.invalid"
            )),
            "\"Eve  Bcc: x@example.invalid\" <eve@example.invalid>"
        );
        assert_eq!(
            mailbox(&suggestion(Some("Ann\tLee"), "ann@example.invalid")),
            "Ann Lee <ann@example.invalid>"
        );
    }

    #[test]
    fn names_with_special_characters_are_quoted() {
        assert_eq!(
            mailbox(&suggestion(Some("Doe, Jane"), "jane@example.invalid")),
            "\"Doe, Jane\" <jane@example.invalid>"
        );
        assert_eq!(
            mailbox(&suggestion(Some("J. \"JJ\" Doe"), "j@example.invalid")),
            "\"J. \\\"JJ\\\" Doe\" <j@example.invalid>"
        );
        assert_eq!(
            mailbox(&suggestion(None, "x@example.invalid")),
            "x@example.invalid"
        );
    }

    /// Pasting several addresses makes chips of all but the last, which stays to be finished.
    #[test]
    fn pasted_addresses_become_chips() {
        let text = replace_entry(
            "ann@example.org, ",
            "bo@example.org, \"Doe, Jane\" <jane@example.org>; cy@ex",
        );
        assert_eq!(
            entries(&text),
            [
                "ann@example.org",
                "bo@example.org",
                "\"Doe, Jane\" <jane@example.org>"
            ]
        );
        assert_eq!(current_entry(&text), "cy@ex");
    }

    #[test]
    fn a_chip_is_removed_and_the_typed_entry_kept() {
        let text = "ann@example.org, bo@example.org, cy";
        assert_eq!(without_entry(text, 0), "bo@example.org, cy");
        assert_eq!(without_entry(text, 1), "ann@example.org, cy");
        assert_eq!(
            without_entry(text, 5),
            "ann@example.org, bo@example.org, cy"
        );
    }

    /// Editing a chip puts it into the field; what was typed there becomes a chip.
    #[test]
    fn an_edited_chip_goes_back_into_the_field() {
        assert_eq!(
            editing_entry("ann@example.org, bo@example.org, ", 0),
            "bo@example.org, ann@example.org"
        );
        assert_eq!(
            editing_entry("ann@example.org, bo@example.org, cy@example.org", 1),
            "ann@example.org, cy@example.org, bo@example.org"
        );
        assert_eq!(editing_entry("ann@example.org, ", 3), "ann@example.org, ");
    }

    #[test]
    fn chips_show_the_name_with_the_address_and_mark_what_is_no_address() {
        let shown =
            |name: &str, address: Option<&str>| (name.to_owned(), address.map(str::to_owned));
        assert_eq!(
            chip_text("\"Doe, Jane\" <jane@example.org>"),
            shown("Doe, Jane", Some("jane@example.org"))
        );
        assert_eq!(
            chip_text("Ann Lee <ann@example.org>"),
            shown("Ann Lee", Some("ann@example.org"))
        );
        assert_eq!(
            chip_text("<ann@example.org>"),
            shown("ann@example.org", None)
        );
        assert_eq!(chip_text("ann@example.org"), shown("ann@example.org", None));
        // A name that looks like another address shows the real one beside it.
        assert_eq!(
            chip_text("\"boss@example.org\" <mallory@attacker.example>"),
            shown("boss@example.org", Some("mallory@attacker.example"))
        );
        assert_eq!(
            chip_text("ann@example.org <ann@example.org>"),
            shown("ann@example.org", None)
        );
        assert!(is_address("ann@example.org"));
        assert!(is_address("\"Doe, Jane\" <jane@example.org>"));
        assert!(is_address("root@localhost"));
        for invalid in [
            "ann",
            "ann@",
            "@example.org",
            "ann@@example.org",
            "ann lee@example.org",
            "Ann <ann>",
            "a@example.",
        ] {
            assert!(!is_address(invalid), "{invalid}");
        }
    }
}
