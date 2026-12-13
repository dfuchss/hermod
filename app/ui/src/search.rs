//! The search box over the list and, while a search runs, its options: the filters it
//! understood as chips (× removes one), where it looks and how it sorts.

use crate::icon::Icon;
use crate::state::{ScopeChoice, SearchOptions, Ui};
use crate::technical_text::technical_text;
use hermod_protocol::{ParsedQuery, SearchSort};
use leptos::prelude::*;

/// What the filters look like, for the box's tooltip.
const SYNTAX: &str = "Filters: from:  to:  subject:  has:attachment  is:unread  is:flagged  \
    after:YYYY-MM-DD  before:YYYY-MM-DD. Quotes keep words together.";

/// Runs `query` (as typed) as the list's search.
fn run(ui: Ui, typed: RwSignal<String>, query: String) {
    typed.set(query.clone());
    ui.message.set(None);
    if ui.search.with_untracked(|options| options.server) {
        ui.search.update(|options| options.server = false);
    }
    ui.query.set(query);
}

#[component]
pub(crate) fn SearchBox() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let typed = RwSignal::new(String::new());
    provide_context(SearchText(typed));
    // Opening a mailbox clears the query; mirror that in the box.
    Effect::new(move |_| {
        if ui.query.with(String::is_empty) {
            typed.set(String::new());
        }
    });
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        run(ui, typed, typed.get_untracked());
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
                // Clearing the box (also with its × button) goes back to the mailbox.
                on:input=move |event| {
                    if event_target_value(&event).is_empty() {
                        ui.query.set(String::new());
                    }
                }
                // Escape leaves the search for the list.
                on:keydown=move |event| {
                    if event.key() == "Escape" {
                        typed.set(String::new());
                        ui.query.set(String::new());
                        if let Some(input) = event.target().and_then(|target| {
                            wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(target).ok()
                        }) {
                            let _ = input.blur();
                        }
                    }
                }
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
