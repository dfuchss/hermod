//! The search box over the list and, while a search runs, its options: the filters it
//! understood as chips (× removes one), where it looks and how it sorts. It searches as you
//! type, once typing pauses; Enter searches at once and ↓ moves on to the first hit.

use crate::icon::Icon;
use crate::state::{ScopeChoice, SearchOptions, Ui};
use crate::technical_text::technical_text;
use hermod_protocol::{ParsedQuery, SearchSort};
use leptos::prelude::*;
use std::time::Duration;

/// What the filters look like, for the box's tooltip.
const SYNTAX: &str = "Filters: from:  to:  cc:  subject:  body:  in:inbox (or a folder)  \
    account:  has:attachment  is:unread  is:read  is:flagged  is:answered  \
    after:2026-03-01 (or 2026-03, 2026)  before:  newer_than:3d  older_than:1y  \
    larger:10M  smaller:100k. -word or -filter leaves out, a OR b finds either; quotes keep \
    words together.";

/// How long typing pauses before the box searches what it holds.
const TYPING_PAUSE: Duration = Duration::from_millis(250);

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

/// Runs `query` (as typed) as the list's search.
fn run(ui: Ui, typed: RwSignal<String>, query: String) {
    typed.set(query.clone());
    ui.message.set(None);
    if ui.search.with_untracked(|options| options.server) {
        ui.search.update(|options| options.server = false);
    }
    ui.query.set(query);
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
            if let Some(input) = event.target().and_then(|target| {
                wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(target).ok()
            }) {
                let _ = input.blur();
            }
        }
        "ArrowDown" if !crate::keys::is_composing(event) && focus_first_hit(ui) => {
            event.prevent_default();
        }
        _ => {}
    }
}

#[component]
pub(crate) fn SearchBox() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let typed = RwSignal::new(String::new());
    let pause = Pause {
        ticket: StoredValue::new(0),
    };
    provide_context(SearchText(typed));
    // Opening a mailbox clears the query; mirror that in the box.
    Effect::new(move |_| {
        if ui.query.with(String::is_empty) {
            typed.set(String::new());
        }
    });
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        pause.cancel();
        run(ui, typed, typed.get_untracked());
    };
    // Clearing the box (also with its × button) goes back to the mailbox at once; anything
    // else is searched once typing pauses.
    let input = move |event: leptos::ev::Event| {
        let text = event_target_value(&event);
        if text.is_empty() {
            pause.cancel();
            ui.query.set(String::new());
        } else if searches_as_typed(&text) {
            pause.search_soon(ui, typed, text);
        }
    };
    view! {
        <form class="search" role="search" on:submit=submit>
            <Icon icon=icondata::LuSearch />
            <input
                {..technical_text()}
                id="search"
                type="search"
                placeholder="Search mail"
                aria-label="Search mail"
                title=SYNTAX
                aria-invalid=move || ui.search_error.with(Option::is_some).to_string()
                aria-describedby="search-error"
                bind:value=typed
                on:input=input
                on:keydown=move |event| box_keys(ui, typed, pause, &event)
            />
            <kbd aria-hidden="true">"/"</kbd>
        </form>
        <p id="search-error" class="search-error" role="alert" hidden=move || ui.search_error.with(Option::is_none)>
            {move || ui.search_error.get()}
        </p>
        <SearchBar />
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
                    disabled=server
                    aria-pressed=move || relevance().to_string()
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
}
