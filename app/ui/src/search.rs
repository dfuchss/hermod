//! The search box over the list and, while a search runs, its options: the filters it
//! understood as chips (× removes one), where it looks and how it sorts. It searches as you
//! type, once typing pauses; Enter searches at once and ↓ moves on to the first hit.
//!
//! The box suggests as you type ([`crate::search_suggestions`]): focused while empty, the
//! recent searches and every filter with what it finds; in a word, the filters it starts; after
//! a filter's colon, its values. ↑ and ↓ move through the list, Enter or Tab take a row (Tab
//! also takes the first while a word is typed), Escape closes the list, and a second Escape
//! leaves the search as before. Nothing is picked until an arrow key picks it, so Enter
//! searches what is typed and, with the list closed, ↓ still moves on to the first hit. The ?
//! button beside the box opens the filters with what each finds; picking one adds it.

use crate::api;
use crate::icon::Icon;
use crate::search_suggestions::{
    self, Sources, Suggestion, SuggestionKind, byte_offset, contact_query, contact_suggestions,
    utf16_offset, word_at,
};
use crate::state::{ScopeChoice, SearchOptions, Ui};
use crate::technical_text::technical_text;
use hermod_protocol::{
    DatePrecision, ParsedQuery, SEARCH_KEYS, SearchDate, SearchFilter, SearchSort,
};
use leptos::html;
use leptos::prelude::*;
use std::collections::BTreeSet;
use std::time::Duration;
use wasm_bindgen::JsCast;

/// How long typing pauses before the box searches what it holds.
const TYPING_PAUSE: Duration = Duration::from_millis(250);

/// How long typing pauses before the address book is asked for the contacts after `from:`.
const CONTACT_PAUSE_MS: u32 = 90;

/// The id of the suggestion list, for the box's `aria-controls`.
const LIST_ID: &str = "search-suggestions";

/// The id of the filter help, for its button's `aria-controls`.
const HELP_ID: &str = "search-help";

/// Whether what is typed so far is searched once typing pauses: its last word (the value of
/// a `key:value`, without a leading `-`) has two letters or digits at least, so a first
/// letter does not search all the mail for it. An empty box always goes back to the folder.
pub(crate) fn searches_as_typed(text: &str) -> bool {
    let Some(last) = text.split_whitespace().last() else {
        return true;
    };
    let word = last.trim_start_matches('-');
    let value = word.split_once(':').map_or(word, |(_, value)| value);
    value.chars().filter(|c| c.is_alphanumeric()).count() >= 2
}

/// `query` with `filter` taken out if it holds it, else with it added at the end: what a
/// quick filter does to a running search.
pub(crate) fn toggled_filter(query: &str, filter: &SearchFilter) -> String {
    let parsed = ParsedQuery::parse(query);
    match parsed.filters.iter().position(|known| known == filter) {
        Some(index) => parsed.without_filter(index).to_query(),
        None => format!("{} {}", query.trim_end(), filter.to_query())
            .trim_start()
            .to_owned(),
    }
}

/// Runs `query` as the list's search; the box follows (see [`SearchBox`]). An empty query
/// goes back to the folder.
pub(crate) fn search_for(ui: Ui, query: String) {
    ui.message.set(None);
    if ui.search.with_untracked(|options| options.server) {
        ui.search.update(|options| options.server = false);
    }
    ui.query.set(query);
}

/// Runs `query` (as typed) as the list's search.
fn run(ui: Ui, typed: RwSignal<String>, query: String) {
    typed.set(query.clone());
    search_for(ui, query);
}

/// Runs the search of what is typed once typing pauses for [`TYPING_PAUSE`]; a key typed
/// meanwhile (or Enter, Escape) takes a new ticket, and the old one does nothing.
#[derive(Clone, Copy)]
struct Pause {
    ticket: StoredValue<u32>,
}

impl Pause {
    /// Forgets a search that waits for the pause.
    fn cancel(self) -> u32 {
        let ticket = self.ticket.get_value().wrapping_add(1);
        self.ticket.set_value(ticket);
        ticket
    }

    /// Searches `text` after the pause, unless more is typed or the box changed meanwhile.
    fn search_soon(self, ui: Ui, typed: RwSignal<String>, text: String) {
        let ticket = self.cancel();
        set_timeout(
            move || {
                let still = self.ticket.try_get_value() == Some(ticket)
                    && typed.try_get_untracked().as_deref() == Some(text.as_str());
                if still {
                    run(ui, typed, text);
                }
            },
            TYPING_PAUSE,
        );
    }
}

/// ↓ in the box: the focus moves to the first hit (the list's keys take over from there).
fn focus_first_hit(ui: Ui) -> bool {
    let Some(first) = ui.list().with_untracked(|list| list.order.first().copied()) else {
        return false;
    };
    crate::keys::focus(&format!(".message-list [data-id=\"{first}\"]"))
}

/// Escape leaves the search for the list; ↓ goes to the first hit.
fn box_keys(ui: Ui, typed: RwSignal<String>, pause: Pause, event: &web_sys::KeyboardEvent) {
    match event.key().as_str() {
        "Escape" => {
            pause.cancel();
            typed.set(String::new());
            ui.query.set(String::new());
            if let Some(input) = event
                .target()
                .and_then(|target| target.dyn_into::<web_sys::HtmlElement>().ok())
            {
                let _ = input.blur();
            }
        }
        "ArrowDown" if !crate::keys::is_composing(event) && focus_first_hit(ui) => {
            event.prevent_default();
        }
        _ => {}
    }
}

/// Today in the browser's time zone, for the dates the box offers.
fn today() -> Option<SearchDate> {
    let now = js_sys::Date::new_0();
    Some(SearchDate {
        year: i16::try_from(now.get_full_year()).ok()?,
        month: i8::try_from(now.get_month() + 1).ok()?,
        day: i8::try_from(now.get_date()).ok()?,
        precision: DatePrecision::Day,
    })
}

/// The folders of every account as `in:` names them (their paths as shown); the INBOX is
/// left to its role, `inbox`.
fn folder_names(ui: Ui) -> Vec<String> {
    ui.mailboxes.with_untracked(|all| {
        all.values()
            .flatten()
            .filter(|mailbox| !mailbox.name.eq_ignore_ascii_case("INBOX"))
            .map(|mailbox| mailbox.display_name.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    })
}

/// The account ids, each with its address.
fn account_names(ui: Ui) -> Vec<(String, String)> {
    ui.accounts.with_untracked(|accounts| {
        accounts
            .iter()
            .map(|account| {
                let address = account
                    .sender
                    .clone()
                    .unwrap_or_else(|| format!("{}@{}", account.username, account.host));
                (account.id.clone(), address)
            })
            .collect()
    })
}

/// The id of suggestion `index`, for the box's `aria-activedescendant`.
fn option_id(index: usize) -> String {
    format!("{LIST_ID}-{index}")
}

/// Scrolls the list so that suggestion `index` shows.
fn keep_in_view(index: usize) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let list = document.get_element_by_id(LIST_ID);
    let option = document
        .get_element_by_id(&option_id(index))
        .and_then(|option| option.dyn_into::<web_sys::HtmlElement>().ok());
    let (Some(list), Some(option)) = (list, option) else {
        return;
    };
    let top = option.offset_top();
    let bottom = top + option.offset_height();
    if top < list.scroll_top() {
        list.set_scroll_top(top);
    } else if bottom > list.scroll_top() + list.client_height() {
        list.set_scroll_top(bottom - list.client_height());
    }
}

/// The box's suggestions: what the list shows and which row is picked (None until an arrow
/// key picks one, so Enter still searches what is typed).
#[derive(Clone, Copy)]
struct SuggestionList {
    input: NodeRef<html::Input>,
    shown: RwSignal<Vec<Suggestion>>,
    highlighted: RwSignal<Option<usize>>,
    /// A word is being typed at the caret: Tab completes it with the first row.
    completing: StoredValue<bool>,
    /// Bumped whenever the list changes: only the latest contact lookup is shown.
    generation: StoredValue<u64>,
    /// The recent searches, the latest first.
    recent: StoredValue<Vec<String>>,
}

impl SuggestionList {
    fn new(input: NodeRef<html::Input>) -> Self {
        Self {
            input,
            shown: RwSignal::new(Vec::new()),
            highlighted: RwSignal::new(None),
            completing: StoredValue::new(false),
            generation: StoredValue::new(0),
            recent: StoredValue::new(search_suggestions::load_recent()),
        }
    }

    fn is_open(self) -> bool {
        self.shown.with(|shown| !shown.is_empty())
    }

    fn close(self) {
        self.generation.update_value(|generation| *generation += 1);
        self.highlighted.set(None);
        self.shown.set(Vec::new());
    }

    /// Keeps `search` as the latest recent search.
    fn remember(self, search: &str) {
        let recent = self
            .recent
            .with_value(|recent| search_suggestions::remembered(recent, search));
        search_suggestions::save_recent(&recent);
        self.recent.set_value(recent);
    }

    /// The box's text and its caret as a byte offset.
    fn text_and_caret(self) -> Option<(String, usize)> {
        let input = self.input.get_untracked()?;
        let text = input.value();
        let caret = match input.selection_start() {
            Ok(Some(caret)) => byte_offset(&text, usize::try_from(caret).unwrap_or(usize::MAX)),
            _ => text.len(),
        };
        Some((text, caret))
    }

    /// Suggests for the text and the caret of the box; after `from:`, `to:` or `cc:` the
    /// address book is asked once typing pauses.
    fn refresh(self, ui: Ui) {
        let Some((text, caret)) = self.text_and_caret() else {
            return;
        };
        self.generation.update_value(|generation| *generation += 1);
        let current = self.generation.get_value();
        let sources = Sources {
            recent: self.recent.get_value(),
            folders: folder_names(ui),
            accounts: account_names(ui),
            today: today(),
        };
        self.completing
            .set_value(caret > word_at(&text, caret).start);
        self.highlighted.set(None);
        self.shown
            .set(search_suggestions::suggestions(&text, caret, &sources));
        let Some(query) = contact_query(&text, caret) else {
            return;
        };
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(CONTACT_PAUSE_MS).await;
            if self.generation.try_get_value() != Some(current) {
                return;
            }
            let found = api::suggest_recipients(&query).await.unwrap_or_default();
            if self.generation.try_get_value() == Some(current) {
                let _ = self
                    .shown
                    .try_set(contact_suggestions(&text, caret, &found));
            }
        });
    }

    /// Moves the pick one row down or up, round the end.
    fn step(self, down: bool) {
        let count = self.shown.with_untracked(Vec::len);
        if count == 0 {
            return;
        }
        let next = match (self.highlighted.get_untracked(), down) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(index), true) => (index + 1) % count,
            (Some(index), false) => (index + count - 1) % count,
        };
        self.highlighted.set(Some(next));
        keep_in_view(next);
    }

    /// Takes row `index`: it replaces the word at the caret (a recent search, the text). A
    /// filter key waits for its value, with the values suggested; anything else is searched
    /// at once.
    fn take(self, ui: Ui, typed: RwSignal<String>, pause: Pause, index: usize) {
        let Some(chosen) = self.shown.with_untracked(|shown| shown.get(index).cloned()) else {
            return;
        };
        let Some((text, caret)) = self.text_and_caret() else {
            return;
        };
        let (text, caret) = search_suggestions::take(&text, caret, &chosen);
        pause.cancel();
        typed.set(text.clone());
        if let Some(input) = self.input.get_untracked() {
            input.set_value(&text);
            let caret = u32::try_from(utf16_offset(&text, caret)).unwrap_or(u32::MAX);
            let _ = input.set_selection_range(caret, caret);
        }
        if chosen.kind == SuggestionKind::Key {
            self.refresh(ui);
        } else {
            self.close();
            run(ui, typed, text);
        }
    }

    /// The keys of the open list; true if `event` was one of them.
    fn key(
        self,
        ui: Ui,
        typed: RwSignal<String>,
        pause: Pause,
        event: &web_sys::KeyboardEvent,
    ) -> bool {
        let modified = event.meta_key() || event.ctrl_key() || event.alt_key();
        let open = self.shown.with_untracked(|shown| !shown.is_empty());
        if !open || modified || crate::keys::is_composing(event) {
            return false;
        }
        match event.key().as_str() {
            "ArrowDown" => self.step(true),
            "ArrowUp" => self.step(false),
            "Enter" => {
                let Some(index) = self.highlighted.get_untracked() else {
                    return false;
                };
                self.take(ui, typed, pause, index);
            }
            "Tab" if !event.shift_key() => {
                let picked = self.highlighted.get_untracked();
                let Some(index) = picked.or_else(|| self.completing.get_value().then_some(0))
                else {
                    self.close();
                    return false;
                };
                self.take(ui, typed, pause, index);
            }
            "Escape" => {
                // Closes the list only; the next Escape leaves the search.
                event.stop_propagation();
                self.close();
            }
            _ => return false,
        }
        event.prevent_default();
        true
    }
}

/// The search box's state, for its event handlers.
#[derive(Clone, Copy)]
struct SearchField {
    ui: Ui,
    /// What the box holds.
    typed: RwSignal<String>,
    pause: Pause,
    suggestions: SuggestionList,
    input: NodeRef<html::Input>,
}

impl SearchField {
    /// Enter without a picked suggestion: searches what is typed at once.
    fn submit(self, event: &leptos::ev::SubmitEvent) {
        event.prevent_default();
        self.pause.cancel();
        self.suggestions.close();
        let query = self.typed.get_untracked();
        self.suggestions.remember(&query);
        run(self.ui, self.typed, query);
    }

    /// Clearing the box (also with its × button) goes back to the mailbox at once; anything
    /// else is searched once typing pauses.
    fn typed_text(self, text: String) {
        if text.is_empty() {
            self.pause.cancel();
            self.ui.query.set(String::new());
        } else if searches_as_typed(&text) {
            self.pause.search_soon(self.ui, self.typed, text);
        }
        self.suggestions.refresh(self.ui);
    }

    /// The suggestion list's keys first, then the box's own.
    fn key_down(self, event: &web_sys::KeyboardEvent) {
        if self.suggestions.key(self.ui, self.typed, self.pause, event) {
            return;
        }
        if event.key() == "Escape" {
            self.suggestions.remember(&self.ui.query.get_untracked());
        }
        box_keys(self.ui, self.typed, self.pause, event);
    }

    /// The caret moved: the suggestions follow the word it is in.
    fn key_up(self, event: &web_sys::KeyboardEvent) {
        if matches!(
            event.key().as_str(),
            "ArrowLeft" | "ArrowRight" | "Home" | "End"
        ) {
            self.suggestions.refresh(self.ui);
        }
    }

    /// Leaving the box keeps what was searched among the recent searches.
    fn leave(self) {
        self.suggestions.close();
        self.suggestions.remember(&self.ui.query.get_untracked());
    }

    /// A filter picked in the help: added at the end of the box, its values suggested.
    fn add_filter(self, key: &str) {
        let text = self.typed.get_untracked();
        let separator = if text.is_empty() || text.ends_with(' ') {
            ""
        } else {
            " "
        };
        let text = format!("{text}{separator}{key}:");
        self.typed.set(text.clone());
        if let Some(element) = self.input.get_untracked() {
            element.set_value(&text);
            let _ = element.focus();
            let end = u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX);
            let _ = element.set_selection_range(end, end);
        }
        self.suggestions.refresh(self.ui);
    }
}

/// The box shows the query the list runs: cleared when a mailbox opens, set by a quick
/// filter.
fn follow_query(ui: Ui, typed: RwSignal<String>) {
    Effect::new(move |_| {
        let query = ui.query.get();
        if typed.with_untracked(|text| *text != query) {
            typed.set(query);
        }
    });
}

#[component]
pub(crate) fn SearchBox() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let typed = RwSignal::new(String::new());
    let pause = Pause {
        ticket: StoredValue::new(0),
    };
    let input_ref = NodeRef::<html::Input>::new();
    let suggestions = SuggestionList::new(input_ref);
    let field = SearchField {
        ui,
        typed,
        pause,
        suggestions,
        input: input_ref,
    };
    let help_open = RwSignal::new(false);
    provide_context(SearchText(typed));
    follow_query(ui, typed);
    let add_filter = Callback::new(move |key: &'static str| {
        help_open.set(false);
        field.add_filter(key);
    });
    view! {
        <form class="search" role="search" on:submit=move |event| field.submit(&event)>
            <Icon icon=icondata::LuSearch />
            <SearchInput field />
            <kbd aria-hidden="true">"/"</kbd>
            <SearchHelp open=help_open on_pick=add_filter />
            <Show when=move || suggestions.is_open()>
                <SuggestionPopup
                    suggestions
                    on_take=Callback::new(move |index: usize| suggestions.take(ui, typed, pause, index))
                />
            </Show>
        </form>
        <p id="search-error" class="search-error" role="alert" hidden=move || ui.search_error.with(Option::is_none)>
            {move || ui.search_error.get()}
        </p>
        <SearchBar />
    }
}

/// The text field of the search box: a combobox over its suggestion list.
#[component]
fn SearchInput(field: SearchField) -> impl IntoView {
    let SearchField {
        ui,
        typed,
        suggestions,
        input: input_ref,
        ..
    } = field;
    let active_option = move || {
        suggestions
            .highlighted
            .get()
            .filter(|_| suggestions.is_open())
            .map(option_id)
    };
    view! {
        <input
            {..technical_text()}
            id="search"
            type="search"
            role="combobox"
            autocomplete="off"
            aria-autocomplete="list"
            aria-controls=LIST_ID
            aria-expanded=move || suggestions.is_open().to_string()
            aria-activedescendant=active_option
            placeholder="Search mail"
            aria-label="Search mail"
            aria-invalid=move || ui.search_error.with(Option::is_some).to_string()
            aria-describedby="search-error"
            node_ref=input_ref
            bind:value=typed
            on:input=move |event| field.typed_text(event_target_value(&event))
            on:keydown=move |event| field.key_down(&event)
            on:keyup=move |event| field.key_up(&event)
            on:focus=move |_| suggestions.refresh(ui)
            on:click=move |_| suggestions.refresh(ui)
            on:blur=move |_| field.leave()
        />
    }
}

/// The open suggestion list under the box, with the keys that work it.
#[component]
fn SuggestionPopup(suggestions: SuggestionList, on_take: Callback<usize>) -> impl IntoView {
    let rows = move || {
        suggestions
            .shown
            .get()
            .into_iter()
            .enumerate()
            .map(|(index, suggestion)| {
                let selected = move || suggestions.highlighted.get() == Some(index);
                view! {
                    <li
                        id=option_id(index)
                        role="option"
                        class="suggestion search-suggestion"
                        class:selected=selected
                        aria-selected=move || selected().to_string()
                        on:mouseenter=move |_| suggestions.highlighted.set(Some(index))
                        // Mousedown, not click: the box keeps its focus.
                        on:mousedown=move |event| {
                            event.prevent_default();
                            on_take.run(index);
                        }
                    >
                        {suggestion_row(suggestion)}
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <div class="search-suggestions">
            <ul id=LIST_ID role="listbox" aria-label="Search suggestions">
                {rows}
            </ul>
            <p class="search-suggestions-keys" aria-hidden="true">
                <span><kbd>"↑"</kbd><kbd>"↓"</kbd>" choose"</span>
                <span><kbd>"Tab"</kbd>" complete"</span>
                <span><kbd>"↩"</kbd>" search"</span>
                <span><kbd>"esc"</kbd>" close"</span>
            </p>
        </div>
    }
}

/// What a row of the list shows: a recent search with its badge, a contact with its address,
/// a filter or a value with what it finds.
fn suggestion_row(suggestion: Suggestion) -> AnyView {
    let Suggestion {
        kind,
        label,
        detail,
        ..
    } = suggestion;
    match kind {
        SuggestionKind::Recent => view! {
            <span class="suggestion-icon"><Icon icon=icondata::LuHistory /></span>
            <span class="suggestion-name ellipsis">{label}</span>
            " "
            <span class="suggestion-source">"Recent"</span>
        }
        .into_any(),
        SuggestionKind::Contact => {
            let avatar = format!("avatar tone-{}", crate::format::avatar_tone(&label));
            let initials = crate::format::initials(&label);
            let address = (label != detail).then_some(detail);
            view! {
                <span class=avatar aria-hidden="true">{initials}</span>
                <span class="suggestion-text">
                    <span class="suggestion-name">{label}</span>
                    {address.map(|address| view! { " "<span class="suggestion-address">{address}</span> })}
                </span>
            }
            .into_any()
        }
        SuggestionKind::Key | SuggestionKind::Value => {
            let icon = if kind == SuggestionKind::Key {
                icondata::LuListFilter
            } else {
                icondata::LuCornerDownRight
            };
            view! {
                <span class="suggestion-icon"><Icon icon /></span>
                <code class="suggestion-key">{label}</code>
                " "
                <span class="suggestion-detail ellipsis">{detail}</span>
            }
            .into_any()
        }
    }
}

/// The ? button beside the box and the filters it shows: each with an example and what it
/// finds, and how to leave out, combine and quote. Opening it moves the focus to the first
/// filter; picking one adds it to the box. Escape (back to the button), the button again or
/// leaving the panel closes it.
#[component]
fn SearchHelp(open: RwSignal<bool>, on_pick: Callback<&'static str>) -> impl IntoView {
    let area = NodeRef::<html::Div>::new();
    let button = NodeRef::<html::Button>::new();
    let leave = move |event: web_sys::FocusEvent| {
        let inside = event
            .related_target()
            .and_then(|target| target.dyn_into::<web_sys::Node>().ok())
            .zip(area.get_untracked())
            .is_some_and(|(target, area)| area.contains(Some(&target)));
        if !inside {
            open.set(false);
        }
    };
    let keydown = move |event: web_sys::KeyboardEvent| {
        if event.key() == "Escape" && open.get_untracked() {
            event.prevent_default();
            event.stop_propagation();
            open.set(false);
            if let Some(button) = button.get_untracked() {
                let _ = button.focus();
            }
        }
    };
    let toggle = move |_| {
        let opening = !open.get_untracked();
        open.set(opening);
        if opening {
            // Once the panel shows.
            request_animation_frame(|| {
                crate::keys::focus(&format!("#{HELP_ID} .search-help-key"));
            });
        }
    };
    let keys = SEARCH_KEYS
        .iter()
        .map(|key| {
            let name = key.key;
            view! {
                <li>
                    // Mousedown keeps the focus (WebKit would drop it, and that closes the panel).
                    <button
                        type="button"
                        class="search-help-key"
                        on:mousedown=|event| event.prevent_default()
                        on:click=move |_| on_pick.run(name)
                    >
                        <code>{key.example}</code>
                        " "
                        <span>{key.description}</span>
                    </button>
                </li>
            }
        })
        .collect_view();
    view! {
        <div class="search-help-area" node_ref=area on:focusout=leave on:keydown=keydown>
            <button
                type="button"
                class="search-help-button"
                node_ref=button
                aria-label="Search filters"
                aria-expanded=move || open.get().to_string()
                aria-controls=HELP_ID
                data-tooltip="Search filters"
                // The focus stays where it is, so that a click that closes the panel is not
                // first taken as leaving it.
                on:mousedown=|event| event.prevent_default()
                on:click=toggle
            >
                <Icon icon=icondata::LuCircleHelp />
            </button>
            <div id=HELP_ID class="search-help" role="region" aria-label="Search filters" hidden=move || !open.get()>
                <p class="search-help-intro">
                    "Words are found anywhere in the mail. Pick a filter to add it:"
                </p>
                <ul class="search-help-keys">{keys}</ul>
                <p class="search-help-tips">
                    <code>"-word"</code>" or "<code>"-is:read"</code>" leaves out · "
                    <code>"a OR b"</code>" finds either · "
                    <code>"\"two words\""</code>" stay together"
                </p>
            </div>
        </div>
    }
}

/// The text in the search box, for the chips to edit.
#[derive(Clone, Copy)]
struct SearchText(RwSignal<String>);

/// Under the box while a search runs: chips for the filters, scope and order.
#[component]
fn SearchBar() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let SearchText(typed) = expect_context::<SearchText>();
    let parsed = Memo::new(move |_| ParsedQuery::parse(&ui.query.get()));
    let searching = move || !ui.query.with(|query| query.trim().is_empty());
    let has_mailbox = move || ui.mailbox.with(Option::is_some);
    let scope_button = move |choice: ScopeChoice, label: &'static str| {
        let pressed = move || ui.search.with(|options| options.scope == choice);
        view! {
            <button
                type="button"
                aria-pressed=move || pressed().to_string()
                disabled=move || choice != ScopeChoice::Everywhere && !has_mailbox()
                on:click=move |_| ui.search.update(|options| options.scope = choice)
            >
                {label}
            </button>
        }
    };
    let relevance = move || {
        ui.search
            .with(|options| options.sort == SearchSort::Relevance)
    };
    let server = move || ui.search.with(|options| options.server);
    let toggle_server = move |_| ui.search.update(|options| options.server = !options.server);
    let toggle_sort = move |_| {
        ui.search.update(|options: &mut SearchOptions| {
            options.sort = match options.sort {
                SearchSort::Date => SearchSort::Relevance,
                SearchSort::Relevance => SearchSort::Date,
            };
        });
    };
    view! {
        <Show when=searching>
            <div class="search-bar">
                <div class="segmented search-scope" role="group" aria-label="Search in">
                    {scope_button(ScopeChoice::Folder, "This folder")}
                    {scope_button(ScopeChoice::Account, "This account")}
                    {scope_button(ScopeChoice::Everywhere, "Everywhere")}
                </div>
                <button
                    type="button"
                    class="sort-toggle server-search"
                    aria-pressed=move || server().to_string()
                    title="Ask the IMAP servers: finds mail whose body is not stored on this computer"
                    on:click=toggle_server
                >
                    <Icon icon=icondata::LuServer />
                    "On the server"
                </button>
                <button
                    type="button"
                    class="sort-toggle"
                    class:by-relevance=relevance
                    disabled=server
                    aria-label=move || if relevance() {
                        "Sorted by best match; sort by date instead"
                    } else {
                        "Sorted by date, newest first; sort by best match instead"
                    }
                    title="Sort by date (newest first) or by best match"
                    on:click=toggle_sort
                >
                    {move || if relevance() {
                        view! { <Icon icon=icondata::LuSparkles /> "Best match" }.into_any()
                    } else {
                        view! { <Icon icon=icondata::LuArrowDownWideNarrow /> "Newest" }.into_any()
                    }}
                </button>
            </div>
            <ul class="search-chips" aria-label="Filters">
                {move || {
                    let parsed = parsed.get();
                    parsed
                        .filters
                        .iter()
                        .enumerate()
                        .map(|(index, filter)| {
                            let label = filter.label();
                            let rest = parsed.without_filter(index).to_query();
                            view! {
                                <li class="chip">
                                    <span class="ellipsis">{label.clone()}</span>
                                    <button
                                        type="button"
                                        class="chip-remove"
                                        aria-label=format!("Remove filter {label}")
                                        title=format!("Remove filter {label}")
                                        on:click=move |_| run(ui, typed, rest.clone())
                                    >
                                        <Icon icon=icondata::LuX />
                                    </button>
                                </li>
                            }
                        })
                        .collect_view()
                }}
            </ul>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_searches_once_the_last_word_has_two_letters() {
        for typed in [
            "ab",
            "invoice m",
            "invoice ma",
            "from:ad",
            "-sp",
            "x \"ab",
            "",
        ] {
            let expected = !matches!(typed, "invoice m");
            assert_eq!(searches_as_typed(typed), expected, "{typed:?}");
        }
        for typed in ["a", "from:", "from:a", "-s", "invoice -", "is:"] {
            assert!(!searches_as_typed(typed), "{typed:?}");
        }
    }

    #[test]
    fn a_quick_filter_adds_its_filter_to_the_query_or_takes_it_out() {
        assert_eq!(toggled_filter("", &SearchFilter::Unread), "is:unread");
        assert_eq!(
            toggled_filter("invoice ", &SearchFilter::Unread),
            "invoice is:unread"
        );
        assert_eq!(
            toggled_filter("invoice is:unread from:anna", &SearchFilter::Unread),
            "from:anna invoice"
        );
        assert_eq!(toggled_filter("is:flagged", &SearchFilter::Flagged), "");
    }
}
