//! The message list: a virtualised grid of the open mailbox or the search hits. The list knows
//! every id in order (one small request), renders only the rows in view and loads their
//! summaries a page at a time, so 10k messages scroll as fast as 10. Beside the reader each
//! row shows the sender and date over the subject; above it (the stacked layout) a row is one
//! line of sender, subject and date under column headers. Rows have an unread dot, flag and
//! reply marks, and quick actions on hover. Click selects, Cmd/Ctrl-click toggles, Shift-click
//! selects a range, a double-click opens the message in a window of its own; j/k or the arrow
//! keys move (with Shift they extend the selection), Cmd/Ctrl-A selects all, Escape clears it.

use crate::api;
use crate::format;
use crate::icon::Icon;
use crate::keys;
use crate::selection::Selection;
use crate::state::{ListData, ListSource, SearchSpec, Ui};
use crate::triage::{self, Triage};
use hermod_protocol::{
    MessageSummary, OBSCURED_SUBJECT, SearchPage, SearchRequest, SearchScope, SearchSort,
    ServerSearchRequest, ServerSearchResult,
};
use leptos::html;
use leptos::prelude::*;
use std::collections::HashSet;
use wasm_bindgen::JsCast;

/// Rows per request to the backend.
const PAGE_ROWS: usize = 200;

/// Rows rendered above and below the visible ones, so fast scrolling shows no gaps.
const OVERSCAN: usize = 6;

/// Search hits per page at most (the engine's cap): a reload asks for what was shown, up to
/// this many.
const SEARCH_RELOAD_LIMIT: usize = 500;

/// Whether the list sits above the reader, its rows one line each. Read in a reactive
/// context, it tracks the setting.
fn stacked() -> bool {
    crate::settings::Settings::current().is_some_and(crate::settings::Settings::stacked)
}

/// The rows before the first message row: the column headers of the stacked layout.
fn header_rows() -> usize {
    usize::from(stacked())
}

/// One line of the list, with the texts already formatted.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent markers, each shown as its own icon"
)]
pub(crate) struct MessageRow {
    pub id: i64,
    pub unread: bool,
    pub flagged: bool,
    pub answered: bool,
    pub has_attachments: bool,
    pub subject: String,
    /// The real subject is inside the encryption (RFC 9788): the row says so.
    pub encrypted_subject: bool,
    pub from: String,
    pub date: String,
}

impl MessageRow {
    /// `date` is the formatted date (it needs the local time zone).
    pub(crate) fn new(summary: &MessageSummary, date: String) -> Self {
        let has = |flag: &str| summary.flags.iter().any(|known| known == flag);
        Self {
            id: summary.id,
            unread: !has("\\Seen"),
            flagged: has("\\Flagged"),
            answered: has("\\Answered"),
            has_attachments: summary.has_attachments,
            subject: summary.subject.as_deref().map_or_else(
                || "(no subject)".to_owned(),
                |subject| {
                    if subject == OBSCURED_SUBJECT {
                        "Encrypted subject".to_owned()
                    } else {
                        subject.to_owned()
                    }
                },
            ),
            encrypted_subject: summary.subject.as_deref() == Some(OBSCURED_SUBJECT),
            from: summary
                .from
                .as_deref()
                .map_or_else(|| "(unknown sender)".to_owned(), format::sender_name),
            date,
        }
    }

    fn from_summary(summary: &MessageSummary, now: i64) -> Self {
        let offset = format::local_offset_seconds(summary.date);
        Self::new(summary, format::list_date(summary.date, now, offset))
    }
}

/// The rows to render for a scroll position: the visible ones and the overscan, as
/// `(index, id)`.
fn visible_rows(order: &[i64], scroll_top: i32, viewport: i32) -> Vec<(usize, i64)> {
    let row =
        |pixels: i32| usize::try_from(pixels.max(0) / crate::settings::row_height()).unwrap_or(0);
    let first = row(scroll_top).saturating_sub(OVERSCAN);
    let last = (row(scroll_top.saturating_add(viewport)) + OVERSCAN + 1).min(order.len());
    (first..last).map(|index| (index, order[index])).collect()
}

/// The pages (of [`PAGE_ROWS`]) that hold `rows`.
fn pages_of(rows: &[(usize, i64)]) -> Vec<usize> {
    let mut pages: Vec<usize> = rows.iter().map(|(index, _)| index / PAGE_ROWS).collect();
    pages.dedup();
    pages
}

/// What the list loads: the source's identity (a new mailbox or query starts afresh), and
/// what has been fetched of it.
#[derive(Clone, Copy)]
struct Loading {
    source: Memo<Option<ListSource>>,
    /// Bumped whenever a load starts; an answer for an older one is dropped.
    generation: StoredValue<u32>,
    /// Pages loaded since the order was last loaded.
    pages: StoredValue<HashSet<usize>>,
    /// Bumped when the pages must be fetched again (the order changed).
    epoch: RwSignal<u32>,
    /// The order was loaded at least once for this source.
    loaded: RwSignal<bool>,
    /// Where the search's next page starts; None when every hit is listed.
    next: StoredValue<Option<String>>,
    /// A further page of hits is being loaded.
    more: StoredValue<bool>,
}

impl Loading {
    /// Whether a load started at `generation` is still wanted: nothing newer started and the
    /// list is still on screen (a load may finish after the list is gone, its state with it).
    fn current(self, generation: u32) -> bool {
        self.generation.try_get_value() == Some(generation)
    }

    /// Loads the ids of the list (search hits come with their summaries, a page at a time).
    fn load_order(self, ui: Ui) {
        let generation = self.generation.get_value() + 1;
        self.generation.set_value(generation);
        self.more.set_value(false);
        let source = self.source.get_untracked();
        let searching = matches!(source, Some(ListSource::Search(_)));
        // A reload (after a change) lists again as many hits as were shown.
        let shown = ui.list().with_untracked(|list| list.order.len());
        leptos::task::spawn_local(async move {
            let ids = match source {
                None => Ok(Vec::new()),
                Some(ListSource::Mailbox(mailbox)) => api::list_message_ids(mailbox.id).await,
                Some(ListSource::Search(search)) if search.server => {
                    let request = ServerSearchRequest {
                        query: search.query.clone(),
                        scope: search.scope.clone(),
                    };
                    api::search_on_server(&request)
                        .await
                        .map(|result| self.take_server_hits(ui, result))
                }
                Some(ListSource::Search(search)) => {
                    // Best matches come as one page: as many as the engine gives.
                    let limit = if search.sort == SearchSort::Relevance {
                        SEARCH_RELOAD_LIMIT
                    } else {
                        shown.clamp(PAGE_ROWS, SEARCH_RELOAD_LIMIT)
                    };
                    api::search(&request(&search, None, limit))
                        .await
                        .map(|page| self.take_hits(ui, page))
                }
            };
            if !self.current(generation) {
                return;
            }
            let Some(ids) = settle(ui, searching, ids) else {
                return;
            };
            ui.selection()
                .update(|selection| selection.keep_listed(&ids));
            ui.list().update(|list| list.order = ids);
            self.pages.update_value(HashSet::clear);
            self.loaded.set(true);
            self.epoch.update(|epoch| *epoch += 1);
        });
    }

    /// Keeps a page of hits (their summaries and where the next page starts); their ids.
    fn take_hits(self, ui: Ui, page: SearchPage) -> Vec<i64> {
        self.next.set_value(page.next);
        let ids = page.messages.iter().map(|hit| hit.id).collect();
        ui.list().update(|ListData { rows, .. }| {
            rows.extend(page.messages.into_iter().map(|hit| (hit.id, hit)));
        });
        ids
    }

    /// Keeps the hits of a search on the servers (all at once); says which accounts failed.
    fn take_server_hits(self, ui: Ui, result: ServerSearchResult) -> Vec<i64> {
        if !result.failed.is_empty() {
            ui.error(&format!(
                "Not searched on the server: {}",
                result.failed.join("; ")
            ));
        }
        self.take_hits(
            ui,
            SearchPage {
                messages: result.messages,
                next: None,
            },
        )
    }

    /// Loads the next page of search hits, once the list is scrolled near its end.
    fn load_more(self, ui: Ui) {
        let Some(ListSource::Search(search)) = self.source.get_untracked() else {
            return;
        };
        let Some(after) = self.next.get_value() else {
            return;
        };
        if self.more.get_value() {
            return;
        }
        self.more.set_value(true);
        let generation = self.generation.get_value();
        leptos::task::spawn_local(async move {
            let page = api::search(&request(&search, Some(after), PAGE_ROWS)).await;
            if !self.current(generation) {
                return;
            }
            self.more.set_value(false);
            let Some(page) = ui.report(page) else {
                return;
            };
            let ids = self.take_hits(ui, page);
            ui.list().update(|list| {
                for id in ids {
                    if !list.order.contains(&id) {
                        list.order.push(id);
                    }
                }
            });
        });
    }

    /// Loads the summaries of the pages in `pages` not loaded yet (a mailbox only; search hits
    /// came with the order).
    fn load_pages(self, ui: Ui, pages: Vec<usize>) {
        let Some(ListSource::Mailbox(mailbox)) = self.source.get_untracked() else {
            return;
        };
        let generation = self.generation.get_value();
        for page in pages {
            if !self
                .pages
                .try_update_value(|loaded| loaded.insert(page))
                .unwrap_or(false)
            {
                continue;
            }
            leptos::task::spawn_local(async move {
                let loaded = api::list_messages(mailbox.id, page * PAGE_ROWS, PAGE_ROWS).await;
                if !self.current(generation) {
                    return;
                }
                match loaded {
                    Ok(summaries) => ui.list().update(|ListData { rows, .. }| {
                        rows.extend(summaries.into_iter().map(|summary| (summary.id, summary)));
                    }),
                    Err(error) => {
                        self.pages.update_value(|loaded| {
                            loaded.remove(&page);
                        });
                        ui.error(&error);
                    }
                }
            });
        }
    }
}

/// The ids a load gave. A refused search query is shown at the search box (and lists nothing),
/// any other failure as a toast.
fn settle(ui: Ui, searching: bool, ids: Result<Vec<i64>, String>) -> Option<Vec<i64>> {
    if !searching {
        ui.search_error.set(None);
        return ui.report(ids);
    }
    match ids {
        Ok(ids) => {
            ui.search_error.set(None);
            Some(ids)
        }
        Err(error) => {
            ui.search_error
                .set(Some(crate::errors::search_message(&error)));
            ui.list().update(|list| list.order.clear());
            None
        }
    }
}

/// The request for a page of `search`.
fn request(search: &SearchSpec, after: Option<String>, limit: usize) -> SearchRequest {
    SearchRequest {
        query: search.query.clone(),
        scope: search.scope.clone(),
        sort: search.sort,
        after,
        limit,
    }
}

/// Whether the rows in view reach the end of the list, so the next page is due.
fn near_end(rows: &[(usize, i64)], listed: usize) -> bool {
    rows.last()
        .is_some_and(|(index, _)| index + OVERSCAN >= listed.saturating_sub(1))
}

/// The identity of a source: the same mailbox or search, whatever its counts and revision.
fn identity(source: Option<&ListSource>) -> Option<(String, String)> {
    match source {
        Some(ListSource::Mailbox(mailbox)) => Some((mailbox.account.clone(), mailbox.name.clone())),
        Some(ListSource::Search(search)) => Some((
            format!("{:?} {:?}", search.scope, search.sort),
            search.query.clone(),
        )),
        None => None,
    }
}

/// Starts afresh for another mailbox or query, and loads the order again whenever the source
/// changes (a sync, a local change) or the list is asked to.
fn follow_source(
    ui: Ui,
    loading: Loading,
    container: NodeRef<html::Div>,
    scroll_top: RwSignal<i32>,
) {
    let list_identity = Memo::new(move |_| loading.source.with(|source| identity(source.as_ref())));
    Effect::new(move |_| {
        // Read, not just tracked: `track` alone left the effect asleep when the memo changed,
        // so the list kept the previous list's scroll position.
        let _identity = list_identity.get();
        ui.selection().set(Selection::default());
        ui.list().update(|list| list.order.clear());
        ui.list().update(|list| list.rows.clear());
        loading.loaded.set(false);
        if let Some(element) = container.get_untracked() {
            element.set_scroll_top(0);
        }
        // Emptied, the list may already sit at the top, so no scroll event says so: the rows
        // in view would still be those far down the previous list.
        scroll_top.set(0);
    });
    let revision = Memo::new(move |_| ui.list().with(|list| list.revision));
    Effect::new(move |_| {
        loading.source.track();
        revision.track();
        loading.load_order(ui);
    });
}

/// Keeps the reader on the selected message: one selected opens it, several show their
/// summary. A message opened elsewhere (`ui.message` set) becomes the selection.
fn follow_selection(ui: Ui) {
    Effect::new(move |_| {
        let only = ui.selection().with(Selection::only);
        if ui.message.get_untracked() != only {
            ui.message.set(only);
        }
    });
    Effect::new(move |_| {
        let message = ui.message.get();
        let selection = ui.selection().get_untracked();
        match message {
            Some(id) if selection.only() != Some(id) => ui.selection().set(Selection::single(id)),
            None if selection.len() == 1 => ui.selection().set(Selection::default()),
            _ => {}
        }
    });
}

/// Scrolls the list so the row at `index` is fully visible.
fn scroll_into_view(container: NodeRef<html::Div>, index: usize) {
    let Some(element) = container.get_untracked() else {
        return;
    };
    let top = i32::try_from(index)
        .unwrap_or(i32::MAX)
        .saturating_mul(crate::settings::row_height());
    let bottom = top.saturating_add(crate::settings::row_height());
    let visible_top = element.scroll_top();
    let visible_bottom = visible_top + element.client_height();
    if top < visible_top {
        element.set_scroll_top(top);
    } else if bottom > visible_bottom {
        element.set_scroll_top(bottom - element.client_height());
    }
}

/// Scrolls the focused row into view, if the list is still there.
fn reveal_focus(ui: Ui, container: NodeRef<html::Div>) {
    if !matches!(container.try_get_untracked(), Some(Some(_))) {
        return;
    }
    let index = ui.list().with_untracked(|ListData { order, .. }| {
        let focus = ui.selection().with_untracked(Selection::focus)?;
        order.iter().position(|id| *id == focus)
    });
    if let Some(index) = index {
        scroll_into_view(container, index);
    }
}

/// Focuses the row of `id` once rendered, if the keyboard is in the list already.
fn focus_row(container: NodeRef<html::Div>, id: i64) {
    let Some(element) = container.get_untracked() else {
        return;
    };
    let inside = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.active_element())
        .is_some_and(|active| element.contains(Some(&active)));
    if !inside {
        return;
    }
    // Called from key handlers, outside the list's owner: the frame can come after the list
    // is gone, and then there is nothing to focus.
    request_animation_frame(move || {
        let row = container.try_get_untracked().flatten().and_then(|element| {
            element
                .query_selector(&format!("[data-id=\"{id}\"]"))
                .ok()
                .flatten()
        });
        if let Some(row) = row.and_then(|row| row.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = row.focus();
        }
    });
}

/// Moves the focus by `step` rows (extending the selection with `extend`) and shows it.
fn step_selection(ui: Ui, container: NodeRef<html::Div>, step: isize, extend: bool) {
    let moved = ui.list().with_untracked(|ListData { order, .. }| {
        let mut selection = ui.selection().get_untracked();
        let id = selection.step(order, step, extend)?;
        let index = order.iter().position(|known| *known == id)?;
        ui.selection().set(selection);
        Some((id, index))
    });
    if let Some((id, index)) = moved {
        scroll_into_view(container, index);
        focus_row(container, id);
    }
}

/// j/k and the arrow keys (outside the reader, where they scroll) move the selection; with
/// Shift they extend it. Escape clears the selection.
fn navigate_with_keys(ui: Ui, container: NodeRef<html::Div>) {
    let listener = window_event_listener(leptos::ev::keydown, move |event| {
        if !keys::is_plain_shortcut(&event) {
            return;
        }
        let key = crate::shortcuts::shortcut_key(&event.key(), event.shift_key());
        let step = match key.as_str() {
            "Escape" => {
                if clear_selection(ui) {
                    event.prevent_default();
                }
                return;
            }
            "j" | "J" => 1,
            "k" | "K" => -1,
            "ArrowDown" if !keys::in_reader(&event) => 1,
            "ArrowUp" if !keys::in_reader(&event) => -1,
            _ => return,
        };
        event.prevent_default();
        step_selection(ui, container, step, event.shift_key());
    });
    on_cleanup(move || listener.remove());
}

/// Escape: clears the selection (the keyboard keeps its row); true if anything was selected.
pub(crate) fn clear_selection(ui: Ui) -> bool {
    if ui
        .selection()
        .with_untracked(|selection| selection.len() == 0)
    {
        return false;
    }
    ui.selection().update(Selection::clear);
    true
}

/// Cmd/Ctrl-A in the focused list selects every message of it (of a search, the hits listed
/// so far: it says so while more could follow).
fn list_keys(ui: Ui, loading: Loading, event: &web_sys::KeyboardEvent) {
    let command = event.meta_key() || event.ctrl_key();
    if command && !event.alt_key() && event.key().eq_ignore_ascii_case("a") {
        event.prevent_default();
        let listed = ui.list().with_untracked(|ListData { order, .. }| {
            ui.selection()
                .update(|selection| selection.select_all(order));
            order.len()
        });
        if loading.next.with_value(Option::is_some) {
            ui.notify(
                crate::state::NoticeKind::Info,
                format!("Selected the {listed} results listed so far; scroll down to list more."),
            );
        }
    }
}

/// A click: plain selects the row, Cmd/Ctrl toggles it, Shift selects the range to it.
fn click_row(ui: Ui, id: i64, event: &web_sys::MouseEvent) {
    if event.meta_key() || event.ctrl_key() {
        ui.selection().update(|selection| selection.toggle(id));
    } else if event.shift_key() {
        event.prevent_default();
        ui.list().with_untracked(|ListData { order, .. }| {
            ui.selection()
                .update(|selection| selection.extend_to(order, id));
        });
    } else {
        ui.selection().set(Selection::single(id));
    }
}

/// The hint shown instead of rows: no mailbox, an empty mailbox, no search results.
#[component]
fn ListEmptyState(source: Memo<Option<ListSource>>, loaded: RwSignal<bool>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    move || {
        let empty = loaded.get() && ui.list().with(|list| list.order.is_empty());
        let (icon, title, text) = match source.get() {
            None => (
                icondata::LuInbox,
                "No mailbox open".to_owned(),
                "Pick a mailbox in the sidebar.".to_owned(),
            ),
            Some(ListSource::Mailbox(_)) if empty => (
                icondata::LuInbox,
                "No messages".to_owned(),
                "This mailbox is empty.".to_owned(),
            ),
            Some(ListSource::Search(search)) if empty => (
                icondata::LuSearchX,
                "No results".to_owned(),
                format!(
                    "Nothing {} matches “{}”.",
                    match search.scope {
                        SearchScope::Everywhere => "in your mail",
                        SearchScope::Account(_) => "in this account",
                        SearchScope::Mailbox(_) => "in this folder",
                    },
                    search.query
                ),
            ),
            _ => return None,
        };
        Some(view! {
            <div class="empty-state list-empty">
                <div class="empty-icon"><Icon icon /></div>
                <h2>{title}</h2>
                <p>{text}</p>
            </div>
        })
    }
}

/// A row: sender and date over the subject, the markers, and quick actions on hover.
#[component]
fn Row(index: usize, id: i64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let now = format::now_seconds();
    let row = Memo::new(move |_| {
        ui.list().with(|ListData { rows, .. }| {
            rows.get(&id)
                .map(|summary| MessageRow::from_summary(summary, now))
        })
    });
    let selected = Memo::new(move |_| ui.selection().with(|selection| selection.contains(id)));
    let focused = Memo::new(move |_| {
        ui.selection().with(|selection| {
            selection.focus() == Some(id) || (selection.focus().is_none() && index == 0)
        })
    });
    let top = move || {
        format!(
            "transform: translateY({}px)",
            i64::try_from(index).unwrap_or(0) * i64::from(crate::settings::row_height())
        )
    };
    let classes = move || {
        let mut classes = String::from("message-row");
        if row.with(|row| row.as_ref().is_some_and(|row| row.unread)) {
            classes.push_str(" unread");
        }
        if selected.get() {
            classes.push_str(" selected");
        }
        if row.with(Option::is_none) {
            classes.push_str(" placeholder");
        }
        classes
    };
    view! {
        <div
            class=classes
            role="row"
            data-id=id
            style=top
            aria-rowindex=move || index + header_rows() + 1
            aria-selected=move || selected.get().to_string()
            tabindex=move || if focused.get() { "0" } else { "-1" }
            draggable="true"
            on:dragstart=move |_| crate::folders::drag_messages(ui, id)
            on:dragend=move |_| crate::folders::drag_ended()
            on:click=move |event| click_row(ui, id, &event)
            on:dblclick=move |event: web_sys::MouseEvent| {
                // Not with a modifier: those change the selection.
                if !(event.meta_key() || event.ctrl_key() || event.shift_key()) {
                    crate::message_window::open(ui, id);
                }
            }
        >
            {move || row.get().map_or_else(
                || view! { <div class="row skeleton" role="gridcell" aria-busy="true"></div> }.into_any(),
                |row| if stacked() {
                    view! { <LineContent row /> }.into_any()
                } else {
                    view! { <RowContent row /> }.into_any()
                },
            )}
            <RowActions id />
        </div>
    }
}

#[component]
fn RowContent(row: MessageRow) -> impl IntoView {
    let MessageRow {
        unread,
        flagged,
        answered,
        has_attachments,
        subject,
        encrypted_subject,
        from,
        date,
        ..
    } = row;
    let (from_tooltip, subject_tooltip) = (from.clone(), subject.clone());
    view! {
        <div class="row" role="gridcell">
            {unread.then(|| view! { <span class="unread-dot" aria-label="Unread"></span> })}
            <div class="row-top">
                <span class="sender ellipsis" title=from_tooltip>{from}</span>
                <span class="date">{date}</span>
            </div>
            <div class="row-bottom">
                <span class="subject ellipsis" class:encrypted-subject=encrypted_subject title=subject_tooltip>
                    {encrypted_subject.then(|| view! { <Icon icon=icondata::LuLock /> })}
                    {subject}
                </span>
                <RowIcons has_attachments answered flagged />
            </div>
        </div>
    }
}

/// The attachment, answered and flag marks of a row.
#[component]
fn RowIcons(has_attachments: bool, answered: bool, flagged: bool) -> impl IntoView {
    view! {
        <span class="row-icons">
            {has_attachments.then(|| view! { <span aria-label="Has attachments"><Icon icon=icondata::LuPaperclip /></span> })}
            {answered.then(|| view! { <span aria-label="Answered"><Icon icon=icondata::LuReply /></span> })}
            {flagged.then(|| view! { <span class="flagged" aria-label="Flagged"><Icon icon=icondata::LuFlag /></span> })}
        </span>
    }
}

/// A row of the stacked layout: sender, subject, the marks and the date on one line, each a
/// cell under its column header.
#[component]
fn LineContent(row: MessageRow) -> impl IntoView {
    let MessageRow {
        unread,
        flagged,
        answered,
        has_attachments,
        subject,
        encrypted_subject,
        from,
        date,
        ..
    } = row;
    let (from_tooltip, subject_tooltip) = (from.clone(), subject.clone());
    view! {
        <div class="row line">
            <span class="sender ellipsis" role="gridcell" title=from_tooltip>
                {unread.then(|| view! { <span class="unread-dot" aria-label="Unread"></span> })}
                {from}
            </span>
            <span class="subject ellipsis" role="gridcell" class:encrypted-subject=encrypted_subject title=subject_tooltip>
                {encrypted_subject.then(|| view! { <Icon icon=icondata::LuLock /> })}
                {subject}
            </span>
            <LineMarks has_attachments answered flagged />
            <span class="date" role="gridcell">{date}</span>
        </div>
    }
}

/// The marks of a one-line row, each in a slot of its own, so a mark never moves when
/// another is missing.
#[component]
fn LineMarks(has_attachments: bool, answered: bool, flagged: bool) -> impl IntoView {
    view! {
        <span class="marks" role="gridcell">
            <span class="mark">
                {has_attachments.then(|| view! { <span aria-label="Has attachments"><Icon icon=icondata::LuPaperclip /></span> })}
            </span>
            <span class="mark">
                {answered.then(|| view! { <span aria-label="Answered"><Icon icon=icondata::LuReply /></span> })}
            </span>
            <span class="mark">
                {flagged.then(|| view! { <span class="flagged" aria-label="Flagged"><Icon icon=icondata::LuFlag /></span> })}
            </span>
        </span>
    }
}

/// The column headers of the stacked layout (the sort is in the list header). The marks and
/// the quick actions have headers too, read but not shown, so every cell has one.
#[component]
fn ColumnHeaders() -> impl IntoView {
    view! {
        <div class="list-columns" role="rowgroup">
            <div class="row line" role="row" aria-rowindex="1">
                <span role="columnheader">"From"</span>
                <span role="columnheader">"Subject"</span>
                <span role="columnheader"><span class="visually-hidden">"Status"</span></span>
                <span class="column-date" role="columnheader">"Date"</span>
                <span class="visually-hidden" role="columnheader">"Actions"</span>
            </div>
        </div>
    }
}

/// Archive, flag and delete for the row under the pointer (the keyboard has its shortcuts).
#[component]
fn RowActions(id: i64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let flagged = move || {
        ui.list().with(|ListData { rows, .. }| {
            rows.get(&id)
                .is_some_and(|summary| summary.flags.iter().any(|flag| flag == triage::FLAGGED))
        })
    };
    let act = move |event: web_sys::MouseEvent, triage: Triage| {
        event.stop_propagation();
        triage::request(ui, triage, vec![id]);
    };
    view! {
        <div class="row-actions" role="gridcell">
            <button class="icon-button" tabindex="-1" aria-label="Archive" title="Archive"
                on:click=move |event| act(event, Triage::Archive)>
                <Icon icon=icondata::LuArchive />
            </button>
            <button class="icon-button flag" tabindex="-1"
                aria-label=move || if flagged() { "Remove flag" } else { "Flag" }
                title=move || if flagged() { "Remove flag" } else { "Flag" }
                aria-pressed=move || flagged().to_string()
                on:click=move |event: web_sys::MouseEvent| {
                    event.stop_propagation();
                    triage::set_flag(ui, vec![id], triage::FLAGGED, !flagged(), true);
                }>
                <Icon icon=icondata::LuFlag />
            </button>
            <button class="icon-button danger" tabindex="-1" aria-label="Delete" title="Delete"
                on:click=move |event| act(event, Triage::Delete)>
                <Icon icon=icondata::LuTrash2 />
            </button>
        </div>
    }
}

/// Reads the scroll position and the height of the list. A scroll event can still arrive
/// after the list went (a view switch disposes it while the browser has one queued): then
/// there is nothing to measure.
fn measure(container: NodeRef<html::Div>, scroll_top: RwSignal<i32>, viewport: RwSignal<i32>) {
    if let Some(Some(element)) = container.try_get_untracked() {
        let _ = scroll_top.try_set(element.scroll_top());
        let _ = viewport.try_set(element.client_height());
    }
}

/// Measures the list at its first frame, whenever the window is resized and whenever its pane
/// changes size otherwise.
fn follow_size(
    ui: Ui,
    container: NodeRef<html::Div>,
    measure: impl Fn() + Copy + Send + Sync + 'static,
) {
    // The list can go before its first frame (a view switch): the frame must not come.
    let first_frame = request_animation_frame_with_handle(measure).ok();
    let resize = window_event_listener(leptos::ev::resize, move |_| measure());
    on_cleanup(move || {
        resize.remove();
        if let Some(frame) = first_frame {
            frame.cancel();
        }
    });
    follow_pane_size(ui, container, measure);
}

/// Measures the list again after its pane changed size other than with the window: the
/// layout switched, or the splitter above the reader moved. The focused row stays in view.
fn follow_pane_size(
    ui: Ui,
    container: NodeRef<html::Div>,
    measure: impl Fn() + Copy + Send + Sync + 'static,
) {
    let (Some(split), Some(settings)) = (
        use_context::<crate::split::Split>(),
        use_context::<crate::settings::Settings>(),
    ) else {
        return;
    };
    Effect::new(move |_| {
        let _height = split.list_height(settings);
        request_animation_frame(move || {
            measure();
            reveal_focus(ui, container);
        });
    });
}

/// Loads the summaries of the rows in view, and a search's next page near its end.
fn load_rows_in_view(
    ui: Ui,
    loading: Loading,
    visible: Memo<Vec<(usize, i64)>>,
    count: Memo<usize>,
) {
    Effect::new(move |_| {
        loading.epoch.track();
        let pages = visible.with(|rows| pages_of(rows));
        loading.load_pages(ui, pages);
        if visible.with(|rows| near_end(rows, count.get_untracked())) {
            loading.load_more(ui);
        }
    });
}

#[component]
pub(crate) fn MessageList() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let source = Memo::new(move |_| {
        crate::state::list_source(ui.mailbox.get(), &ui.query.get(), ui.search.get())
    });
    let loading = Loading {
        source,
        generation: StoredValue::new(0),
        pages: StoredValue::new(HashSet::new()),
        epoch: RwSignal::new(0),
        loaded: RwSignal::new(false),
        next: StoredValue::new(None),
        more: StoredValue::new(false),
    };
    let container = NodeRef::<html::Div>::new();
    let (scroll_top, viewport) = (RwSignal::new(0), RwSignal::new(800));
    follow_source(ui, loading, container, scroll_top);
    follow_selection(ui);
    navigate_with_keys(ui, container);
    let measure = move || measure(container, scroll_top, viewport);
    follow_size(ui, container, measure);
    let count = Memo::new(move |_| ui.list().with(|list| list.order.len()));
    let visible = Memo::new(move |_| {
        ui.list()
            .with(|ListData { order, .. }| visible_rows(order, scroll_top.get(), viewport.get()))
    });
    load_rows_in_view(ui, loading, visible, count);
    let height = move || {
        format!(
            "height: {}px",
            i64::try_from(count.get()).unwrap_or(0) * i64::from(crate::settings::row_height())
        )
    };
    view! {
        <div
            class="message-grid"
            role="grid"
            aria-label="Messages"
            aria-multiselectable="true"
            aria-rowcount=move || count.get() + header_rows()
            on:keydown=move |event| list_keys(ui, loading, &event)
        >
            {move || stacked().then(|| view! { <ColumnHeaders /> })}
            <div class="message-list" node_ref=container on:scroll=move |_| measure()>
                <div class="list-spacer" role="rowgroup" style=height>
                    <For
                        each=move || visible.get()
                        key=|row| *row
                        children=move |(index, id)| view! { <Row index id /> }
                    />
                </div>
                <ListEmptyState source loaded=loading.loaded />
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_load_that_ends_after_the_list_is_gone_is_dropped() {
        let owner = Owner::new();
        owner.set();
        let loading = Loading {
            source: Memo::new(|_| None),
            generation: StoredValue::new(3),
            pages: StoredValue::new(HashSet::new()),
            epoch: RwSignal::new(0),
            loaded: RwSignal::new(false),
            next: StoredValue::new(None),
            more: StoredValue::new(false),
        };
        assert!(loading.current(3));
        assert!(!loading.current(2));
        owner.cleanup();
        assert!(!loading.current(3), "a disposed list must not panic");
    }

    fn summary(flags: &[&str]) -> MessageSummary {
        MessageSummary {
            id: 7,
            subject: None,
            from: Some("Alice <alice@example.org>".to_owned()),
            date: 0,
            flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
            size: 10,
            has_attachments: false,
        }
    }

    #[test]
    fn the_next_page_is_due_near_the_end_of_the_list() {
        let order: Vec<i64> = (0..200).collect();
        let top = visible_rows(&order, 0, 10 * crate::settings::row_height());
        assert!(!near_end(&top, order.len()));
        let bottom = visible_rows(
            &order,
            190 * crate::settings::row_height(),
            10 * crate::settings::row_height(),
        );
        assert!(near_end(&bottom, order.len()));
        assert!(!near_end(&[], 0));
    }

    #[test]
    fn rows_without_seen_are_unread() {
        let row = MessageRow::new(&summary(&[]), "12:00".to_owned());
        assert!(row.unread);
        assert!(!row.flagged);
        assert_eq!(row.subject, "(no subject)");
        assert_eq!(row.from, "Alice");
        let read = MessageRow::new(&summary(&["\\Seen", "\\Flagged"]), String::new());
        assert!(!read.unread);
        assert!(read.flagged);
    }

    #[test]
    fn only_the_rows_in_view_and_the_overscan_render_of_ten_thousand() {
        let order: Vec<i64> = (0..10_000).collect();
        let rows = visible_rows(
            &order,
            5000 * crate::settings::row_height(),
            10 * crate::settings::row_height(),
        );
        let first = 5000 - OVERSCAN;
        assert_eq!(rows.first(), Some(&(first, i64::try_from(first).unwrap())));
        assert_eq!(rows.len(), 10 + 2 * OVERSCAN + 1);
        assert_eq!(pages_of(&rows), [24, 25]);
        let end = visible_rows(
            &order,
            9_995 * crate::settings::row_height(),
            10 * crate::settings::row_height(),
        );
        assert_eq!(end.last(), Some(&(9_999, 9_999)));
        assert_eq!(visible_rows(&[], 0, 600), Vec::new());
    }
}
