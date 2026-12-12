//! An address field with recipient suggestions: contacts and addresses seen in mail complete
//! the entry being typed (the text after the last comma). Arrow keys move through the list,
//! Enter or Tab take the highlighted one, Escape closes it; a click takes one too. Without a
//! list, Enter finishes the typed address (a comma follows, ready for the next one); it never
//! sends the message.

use crate::api;
use crate::format;
use crate::icon::Icon;
use hermod_protocol::{RecipientSuggestion, SuggestionSource};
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
            if self.generation.get_value() != current {
                return;
            }
            let found = api::suggest_recipients(&query).await.unwrap_or_default();
            if self.generation.get_value() == current {
                self.highlighted.set(0);
                self.suggestions.set(found);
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
    let chips_label = format!("{label} recipients");
    view! {
        <div
            class="recipient-input"
            on:click=move |_| {
                if let Some(input) = input_ref.get_untracked() {
                    let _ = input.focus();
                }
            }
        >
            <RecipientChips value on_change label=chips_label />
            <input
                id=id
                type="text"
                role="combobox"
                autocomplete="off"
                spellcheck="false"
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
                on:keydown=move |event| suggester.key_down(&event)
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

/// The finished addresses of a field as chips, each with a button that removes it.
#[component]
fn RecipientChips(
    value: RwSignal<String>,
    on_change: Callback<()>,
    label: String,
) -> impl IntoView {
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
            .map(|(index, entry)| {
                let shown = display_name(&entry);
                let invalid = !entry.contains('@');
                view! {
                    <li class="recipient-chip" class:invalid=invalid title=entry.clone()>
                        <span class="ellipsis">{shown.clone()}</span>
                        <button
                            type="button"
                            class="chip-remove"
                            tabindex="-1"
                            aria-label=format!("Remove {shown}")
                            on:mousedown=|event| event.prevent_default()
                            on:click=move |event| {
                                event.stop_propagation();
                                remove_entry(value, index, on_change);
                            }
                        >
                            <Icon icon=icondata::LuX />
                        </button>
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <Show when=move || value.with(|text| !entries(text).is_empty())>
            <ul class="recipient-chips" aria-label=label.clone()>{chips}</ul>
        </Show>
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

/// The name of an entry (`Name <address>`, quotes taken off), else its address.
fn display_name(entry: &str) -> String {
    let entry = entry.trim();
    let Some(open) = entry.rfind('<') else {
        return entry.to_owned();
    };
    let address = entry[open + 1..].trim_end_matches('>').trim();
    let name = entry[..open].trim();
    let name = name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
        .map_or_else(
            || name.to_owned(),
            |name| name.replace("\\\"", "\"").replace("\\\\", "\\"),
        );
    if name.is_empty() {
        address.to_owned()
    } else {
        name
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

/// `Name <address>`, the name quoted when it holds characters with a meaning in addresses.
fn mailbox(suggestion: &RecipientSuggestion) -> String {
    // Line breaks or other control characters (from a vCard or a header) become spaces.
    let name = suggestion.name.as_deref().map(|name| {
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
        Some(name) if !name.is_empty() => {
            let special = name
                .chars()
                .any(|character| "()<>[]:;@\\,.\"".contains(character));
            if special {
                let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{escaped}\" <{}>", suggestion.email)
            } else {
                format!("{name} <{}>", suggestion.email)
            }
        }
        _ => suggestion.email.clone(),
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
}
