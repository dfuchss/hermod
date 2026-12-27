//! The message list: a virtualised grid of the open mailbox or the search hits. The list knows
//! every id in order (one small request), renders only the rows in view and loads their
//! summaries a page at a time, so 10k messages scroll as fast as 10. Beside the reader each
//! row shows the sender and date over the subject; above it (the stacked layout) a row is one
//! line under column headers, as in classic mail clients: unread, flag, sender (the recipients
//! in Sent and Drafts), subject, attachment, answered and date. A click on a row's unread dot or
//! flag toggles it for that message alone; a right-click or the context menu key opens the
//! row's actions. Click selects, Cmd/Ctrl-click toggles, Shift-click selects a range, a
//! double-click opens the message in a window of its own; j/k or the arrow keys move (with
//! Shift they extend the selection), Cmd/Ctrl-A selects all, Escape clears it.
//!
//! A mailbox's list is sorted by date, correspondent or subject ([`MessageSort`], one for every
//! mailbox) with the text column headers, and filtered ([`MessageFilter`]: unread, flagged,
//! with attachments, together if several) with the icon column headers; beside the reader a
//! compact control by the search box does both. These filters last from folder to folder until
//! the app closes. A message that no longer passes them (marked read in the list of the unread)
//! stays while it is selected or its mark was just clicked, and leaves once the selection
//! moves on, as in classic clients: a row does not vanish under the pointer.
//!
//! The quick filter by the search box narrows the open folder as you type ([`QuickFilter`]):
//! a message stays when every word typed starts a word of its sender, recipients or subject.
//! It is not a search: the list keeps its order and the icon filters, and the text goes when
//! another folder opens. Search hits keep the search's own order and are not filtered; beyond
//! one folder each names its folder (a column of its own above the reader, beside the sender
//! next to it).
//!
//! All unread ([`crate::all_unread`]) is listed as a mailbox is, across accounts: each row names
//! its account and its folder's path (in two columns above the reader, as `Work · Atlas` where
//! there is less room), and a message read there stays until another folder opens.

use crate::api;
use crate::format;
use crate::icon::Icon;
use crate::keys;
use crate::selection::Selection;
use crate::state::{ListData, ListSource, SearchSpec, Ui};
use crate::today::Today;
use hermod_protocol::{
    MailboxSummary, MessageFilter, MessageSort, MessageSummary, OBSCURED_SUBJECT, SearchPage,
    SearchRequest, SearchScope, SearchSort, ServerSearchRequest, ServerSearchResult, SortKey,
};
use leptos::html;
use leptos::prelude::*;
use std::collections::{HashMap, HashSet};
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

/// The order of a mailbox's list, the same for every mailbox (newest first until the
/// settings are read), as the headers show it ([`shown_sort`]). Read in a reactive context,
/// it tracks the setting.
pub(crate) fn list_sort() -> MessageSort {
    crate::settings::Settings::current().map_or_else(MessageSort::default, |settings| {
        settings
            .general
            .with(|general| shown_sort(general.message_sort))
    })
}

/// The keys the sort menu offers, as the columns do: the correspondent column is From, or To
/// in the Sent and Drafts folders.
const MENU_KEYS: [SortKey; 3] = [SortKey::Date, SortKey::From, SortKey::Subject];

/// `sort` as the headers and the sort menu show it: by the correspondent column (saved as
/// From) whether that shows senders or recipients.
fn shown_sort(sort: MessageSort) -> MessageSort {
    if sort.key == SortKey::To {
        MessageSort {
            key: SortKey::From,
            ..sort
        }
    } else {
        sort
    }
}

/// The order to ask the backend for: by the correspondent column, the recipients in the Sent
/// and Drafts folders (`outgoing`), else the senders.
fn requested_sort(sort: MessageSort, outgoing: bool) -> MessageSort {
    let key = match sort.key {
        SortKey::From | SortKey::To if outgoing => SortKey::To,
        SortKey::From | SortKey::To => SortKey::From,
        key => key,
    };
    MessageSort { key, ..sort }
}

/// Whether `mailbox` holds the user's own mail (Sent or Drafts, the local ones of a POP3
/// account too): its list shows and sorts by the recipients instead of the sender.
pub(crate) fn is_outgoing(mailbox: &MailboxSummary) -> bool {
    mailbox.special_use.as_deref().is_some_and(|special_use| {
        special_use.eq_ignore_ascii_case("\\Sent") || special_use.eq_ignore_ascii_case("\\Drafts")
    })
}

/// Whether the list shows an outgoing mailbox (not search hits). Read in a reactive context,
/// it tracks the open mailbox and the mailboxes.
fn showing_outgoing(ui: Ui) -> bool {
    if !ui.query.with(|query| query.trim().is_empty()) {
        return false;
    }
    let Some(open) = ui.mailbox.get() else {
        return false;
    };
    ui.mailboxes.with(|all| {
        all.get(&open.account)
            .and_then(|mailboxes| mailboxes.iter().find(|mailbox| mailbox.id == open.id))
            .is_some_and(is_outgoing)
    })
}

/// Sorts the lists by `sort` and saves it with the layout.
fn choose_sort(ui: Ui, sort: MessageSort) {
    if let Some(settings) = crate::settings::Settings::current() {
        crate::settings::save_layout(ui, settings, |general| general.message_sort = sort);
    }
}

/// What a sort key's column (and its option in the sort control) is called; the
/// correspondent column of an `outgoing` mailbox is To.
fn key_label(key: SortKey, outgoing: bool) -> &'static str {
    match key {
        SortKey::Date => "Date",
        SortKey::From | SortKey::To if outgoing => "To",
        SortKey::From | SortKey::To => "From",
        SortKey::Subject => "Subject",
    }
}

/// The tooltip of a sort key's column header.
fn sort_title(key: SortKey, outgoing: bool) -> &'static str {
    match key {
        SortKey::Date => "Sort by date",
        SortKey::From | SortKey::To if outgoing => "Sort by recipient",
        SortKey::From | SortKey::To => "Sort by sender",
        SortKey::Subject => "Sort by subject",
    }
}

/// The value of a sort key in the sort control's options.
fn key_value(key: SortKey) -> &'static str {
    match key {
        SortKey::Date => "date",
        SortKey::From | SortKey::To => "from",
        SortKey::Subject => "subject",
    }
}

/// The key a sort control option names.
fn key_of_value(value: &str) -> Option<SortKey> {
    MENU_KEYS.into_iter().find(|key| key_value(*key) == value)
}

/// The `aria-sort` of the column header of `key`: None unless the list is sorted by it.
fn aria_sort(sort: MessageSort, key: SortKey) -> Option<&'static str> {
    (sort.key == key).then_some(if sort.descending {
        "descending"
    } else {
        "ascending"
    })
}

/// What the direction of `sort` reads as: newest first, A to Z ...
fn direction_label(sort: MessageSort) -> &'static str {
    match (sort.key, sort.descending) {
        (SortKey::Date, true) => "Newest first",
        (SortKey::Date, false) => "Oldest first",
        (SortKey::From | SortKey::To | SortKey::Subject, false) => "A to Z",
        (SortKey::From | SortKey::To | SortKey::Subject, true) => "Z to A",
    }
}

/// A mark a row shows in a column of its own. The headers of the unread, flag and attachment
/// columns filter by theirs; a click on a row's unread or flag cell toggles it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Unread,
    Flagged,
    Attachments,
}

impl Mark {
    /// The marks the list filters by, in the order of their columns.
    const FILTERS: [Self; 3] = [Self::Unread, Self::Flagged, Self::Attachments];

    /// The name of the column (its header reads it, not shows it).
    fn label(self) -> &'static str {
        match self {
            Self::Unread => "Unread",
            Self::Flagged => "Flagged",
            Self::Attachments => "Attachments",
        }
    }

    /// The filter's name where the hint by the quick filter says what is filtered.
    fn filter_name(self) -> &'static str {
        match self {
            Self::Unread => "unread",
            Self::Flagged => "flagged",
            Self::Attachments => "with attachments",
        }
    }

    /// Whether `filter` lists only messages with this mark.
    fn is_on(self, filter: &MessageFilter) -> bool {
        match self {
            Self::Unread => filter.unread,
            Self::Flagged => filter.flagged,
            Self::Attachments => filter.attachments,
        }
    }

    /// `filter` with this mark's filter switched on or off.
    fn toggled(self, mut filter: MessageFilter) -> MessageFilter {
        match self {
            Self::Unread => filter.unread = !filter.unread,
            Self::Flagged => filter.flagged = !filter.flagged,
            Self::Attachments => filter.attachments = !filter.attachments,
        }
        filter
    }

    /// The tooltip of the filter's toggle, `on` or off.
    fn filter_title(self, on: bool) -> &'static str {
        match (self, on) {
            (Self::Unread, false) => "Show only unread messages",
            (Self::Unread, true) => "Showing only unread — click to show all",
            (Self::Flagged, false) => "Show only flagged messages",
            (Self::Flagged, true) => "Showing only flagged — click to show all",
            (Self::Attachments, false) => "Show only messages with attachments",
            (Self::Attachments, true) => {
                "Showing only messages with attachments — click to show all"
            }
        }
    }

    /// The tooltip of the filter's toggle in All unread, where one of them has nothing to do.
    fn resting_title(self) -> Option<&'static str> {
        (self == Self::Unread).then_some("All unread lists only unread messages")
    }

    /// The tooltip of a row's cell of this mark, which it has (`on`) or not.
    fn toggle_title(self, on: bool) -> &'static str {
        match (self, on) {
            (Self::Unread, true) => "Mark as read",
            (Self::Unread, false) => "Mark as unread",
            (Self::Flagged, true) => "Remove the flag",
            (Self::Flagged, false) => "Flag",
            (Self::Attachments, _) => "",
        }
    }
}

/// The names of the marks `filter` asks for, `unread, flagged`; None if it asks for none.
fn filter_names(filter: &MessageFilter) -> Option<String> {
    let names: Vec<&str> = Mark::FILTERS
        .into_iter()
        .filter(|mark| mark.is_on(filter))
        .map(Mark::filter_name)
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// What the hint by the search box says while the marks of `filter` hide messages:
/// `Filtered: unread, flagged` (the quick filter's text shows in its own field).
fn filter_hint(filter: &MessageFilter) -> Option<String> {
    filter_names(filter).map(|names| format!("Filtered: {names}"))
}

/// The ids of the rows of `page` (of [`PAGE_ROWS`]) of the list.
fn page_ids(order: &[i64], page: usize) -> Vec<i64> {
    order
        .iter()
        .skip(page * PAGE_ROWS)
        .take(PAGE_ROWS)
        .copied()
        .collect()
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
    /// The sender, or in an outgoing mailbox the recipients.
    pub from: String,
    pub date: String,
    /// The folder of a search hit beyond one folder: its name and, for the tooltip, its path.
    pub folder: Option<(String, String)>,
    /// The account, where the list names it too (All unread).
    pub account: Option<String>,
}

impl MessageRow {
    /// `date` is the formatted date (it needs the local time zone); a row of an `outgoing`
    /// mailbox (Sent, Drafts) names the recipients instead of the sender.
    pub(crate) fn new(summary: &MessageSummary, date: String, outgoing: bool) -> Self {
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
            from: if outgoing {
                summary
                    .to
                    .as_deref()
                    .map_or_else(|| "(no recipient)".to_owned(), format::recipients_label)
            } else {
                summary
                    .from
                    .as_deref()
                    .map_or_else(|| "(unknown sender)".to_owned(), format::sender_name)
            },
            date,
            folder: None,
            account: None,
        }
    }

    fn from_summary(summary: &MessageSummary, now: i64, outgoing: bool) -> Self {
        let offset = format::local_offset_seconds(summary.date);
        Self::new(
            summary,
            format::list_date(summary.date, now, offset),
            outgoing,
        )
    }
}

/// What each row names of where its message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Places {
    /// Nothing: the list is of one folder.
    None,
    /// The folder: search hits beyond one folder.
    Folder,
    /// The account and the folder: All unread.
    AccountAndFolder,
}

impl Places {
    fn of(source: Option<&ListSource>) -> Self {
        match source {
            Some(ListSource::Search(search))
                if !matches!(search.scope, SearchScope::Mailbox(_)) =>
            {
                Self::Folder
            }
            Some(ListSource::AllUnread(_)) => Self::AccountAndFolder,
            _ => Self::None,
        }
    }
}

/// Whether the list is one of stored mail that is sorted and filtered here: a mailbox or All
/// unread, not search hits.
fn is_folder_list(source: Option<&ListSource>) -> bool {
    matches!(
        source,
        Some(ListSource::Mailbox(_) | ListSource::AllUnread(_))
    )
}

/// The filter as it applies to `source`: All unread needs none for the unread.
fn filter_of(source: Option<&ListSource>, mut filter: MessageFilter) -> MessageFilter {
    if matches!(source, Some(ListSource::AllUnread(_))) {
        filter.unread = false;
    }
    filter
}

/// Names on `row` where the message of `summary` is, as `places` asks.
fn name_place(
    row: &mut MessageRow,
    summary: &MessageSummary,
    places: Places,
    mailboxes: &HashMap<String, Vec<MailboxSummary>>,
) {
    let Some(mailbox) = summary.mailbox else {
        return;
    };
    match places {
        Places::None => {}
        Places::Folder => row.folder = folder_label(mailboxes, mailbox),
        Places::AccountAndFolder => {
            let found = mailboxes.values().flatten().find(|it| it.id == mailbox);
            if let Some(found) = found {
                row.account = Some(found.account.clone());
                row.folder = folder_label(mailboxes, mailbox)
                    .map(|(name, _)| (name, crate::tree::path_label(found)));
            }
        }
    }
}

/// The folder column of a search hit in `mailbox`: the folder's name as the sidebar shows it
/// (`Inbox`, else the last part of its path) and its whole path; None while its account's
/// mailboxes are not loaded.
fn folder_label(
    mailboxes: &HashMap<String, Vec<MailboxSummary>>,
    mailbox: i64,
) -> Option<(String, String)> {
    let found = mailboxes
        .values()
        .flatten()
        .find(|known| known.id == mailbox)?;
    let name = if found.name.eq_ignore_ascii_case("INBOX") {
        "Inbox".to_owned()
    } else {
        crate::tree::leaf_name(found)
    };
    Some((name, found.display_name.clone()))
}

/// The accessible name of the list, as the sidebar and the search box show what it lists: the
/// folder (`Messages in Inbox, work`) or the hits of a search. Read in a reactive context, it
/// tracks them.
fn list_label(ui: Ui) -> String {
    if !ui.query.with(|query| query.trim().is_empty()) {
        return "Messages found by the search".to_owned();
    }
    if ui.all_unread().is_open() {
        return "All unread messages".to_owned();
    }
    let Some(open) = ui.mailbox.get() else {
        return "Messages".to_owned();
    };
    let name = ui
        .mailboxes
        .with(|all| folder_label(all, open.id))
        .map_or_else(|| open.name.clone(), |(name, _)| name);
    format!("Messages in {name}, {}", open.account)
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
    /// The messages whose unread or flag cell was clicked since the selection last moved: a
    /// filtered list keeps them, as it keeps the selected ones.
    touched: StoredValue<HashSet<i64>>,
}

/// How a mailbox's list is asked for: its order as the headers show it, its filter, and
/// whether it shows recipients (Sent, Drafts).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ListQuery {
    sort: MessageSort,
    filter: MessageFilter,
    outgoing: bool,
}

/// What a load of the list's order gave; kept only if the load is still wanted.
enum Listed {
    /// The ids of a mailbox's messages.
    Mailbox(Vec<i64>),
    /// Those of All unread.
    AllUnread(Vec<i64>),
    /// The first page of a search's hits.
    Hits(SearchPage),
    /// The hits of a search on the servers.
    ServerHits(ServerSearchResult),
}

/// Asks for the order of `source`: a mailbox's as `query` says, with the messages to keep (the
/// first of `kept`); that of All unread also with those listed in this visit (the second); of a
/// search as many hits as were `shown`.
async fn fetch_order(
    source: Option<ListSource>,
    query: ListQuery,
    kept: (&[i64], &[i64]),
    shown: usize,
) -> Result<Listed, String> {
    let (keep, visited) = kept;
    let sort = requested_sort(query.sort, query.outgoing);
    match source {
        None => Ok(Listed::Mailbox(Vec::new())),
        Some(ListSource::AllUnread(_)) => api::list_all_unread(sort, query.filter, visited, keep)
            .await
            .map(Listed::AllUnread),
        Some(ListSource::Mailbox(mailbox)) => {
            api::list_message_ids(mailbox.id, sort, query.filter, keep)
                .await
                .map(Listed::Mailbox)
        }
        Some(ListSource::Search(search)) if search.server => {
            let request = ServerSearchRequest {
                query: search.query.clone(),
                scope: search.scope.clone(),
            };
            api::search_on_server(&request)
                .await
                .map(Listed::ServerHits)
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
                .map(Listed::Hits)
        }
    }
}

impl Loading {
    /// Whether a load started at `generation` is still wanted: nothing newer started and the
    /// list is still on screen (a load may finish after the list is gone, its state with it).
    fn current(self, generation: u32) -> bool {
        self.generation.try_get_value() == Some(generation)
    }

    /// Loads the ids of the list (search hits come with their summaries, a page at a time); a
    /// mailbox's as `query` asks. With `reveal` (the order changed) the focused row is
    /// scrolled into view once the order is in, as is the message of the last time.
    fn load_order(self, ui: Ui, query: ListQuery, container: NodeRef<html::Div>, reveal: bool) {
        let generation = self.generation.get_value() + 1;
        self.generation.set_value(generation);
        self.more.set_value(false);
        let source = self.source.get_untracked();
        let searching = matches!(source, Some(ListSource::Search(_)));
        // A reload (after a change) lists again as many hits as were shown.
        let shown = ui.list().with_untracked(|list| list.order.len());
        let folder = is_folder_list(source.as_ref());
        let keep = self.kept_ids(ui, &query.filter);
        let visited = ui.all_unread().visited();
        leptos::task::spawn_local(async move {
            let listed = fetch_order(source, query, (&keep, &visited), shown).await;
            // Before anything of the answer is kept: a late one to an earlier search must not
            // move the paging of the current one, nor one of All unread count for a later visit.
            if !self.current(generation) {
                return;
            }
            let ids = listed.map(|listed| match listed {
                Listed::Mailbox(ids) => ids,
                Listed::AllUnread(ids) => {
                    ui.all_unread().listed(&ids);
                    ids
                }
                Listed::Hits(page) => self.take_hits(ui, page),
                Listed::ServerHits(result) => self.take_server_hits(ui, result),
            });
            let Some(ids) = settle(ui, searching, ids) else {
                // A refused search lists nothing, so nothing follows either.
                self.next.set_value(None);
                return;
            };
            ui.selection()
                .update(|selection| selection.keep_listed(&ids));
            let restored = ui.restore_message(folder, &ids);
            ui.list().update(|list| list.order = ids);
            self.pages.update_value(HashSet::clear);
            self.loaded.set(true);
            self.epoch.update(|epoch| *epoch += 1);
            if reveal || restored {
                request_animation_frame(move || reveal_focus(ui, container));
            }
        });
    }

    /// The listed messages a filtered list keeps whatever marks its filter asks for: the
    /// selected ones and those whose unread or flag cell was just clicked. The quick filter's
    /// text keeps none: a mark changes under the pointer, the text only as typed.
    fn kept_ids(self, ui: Ui, filter: &MessageFilter) -> Vec<i64> {
        if !filter.has_marks() {
            return Vec::new();
        }
        let touched = self.touched.get_value();
        ui.list().with_untracked(|ListData { order, .. }| {
            ui.selection().with_untracked(|selection| {
                order
                    .iter()
                    .copied()
                    .filter(|id| selection.contains(*id) || touched.contains(id))
                    .collect()
            })
        })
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

    /// Loads the summaries of the pages in `pages` not loaded yet, by the ids in them (a
    /// mailbox or All unread; search hits came with the order).
    fn load_pages(self, ui: Ui, pages: Vec<usize>) {
        if !self
            .source
            .with_untracked(|source| is_folder_list(source.as_ref()))
        {
            return;
        }
        let generation = self.generation.get_value();
        for page in pages {
            if !self
                .pages
                .try_update_value(|loaded| loaded.insert(page))
                .unwrap_or(false)
            {
                continue;
            }
            let ids = ui
                .list()
                .with_untracked(|ListData { order, .. }| page_ids(order, page));
            if ids.is_empty() {
                continue;
            }
            leptos::task::spawn_local(async move {
                let loaded = api::list_message_summaries(&ids).await;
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
        Some(ListSource::Mailbox(mailbox)) => {
            Some((mailbox.account.clone(), mailbox.id.to_string()))
        }
        // No account has an empty id.
        Some(ListSource::AllUnread(_)) => Some((String::new(), String::new())),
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
    outgoing: Memo<bool>,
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
        // Only here, not at every load: while a search is loaded again (a sync) its hits stay
        // listed, and more still follow them.
        loading.next.set_value(None);
        if let Some(element) = container.get_untracked() {
            element.set_scroll_top(0);
        }
        // Emptied, the list may already sit at the top, so no scroll event says so: the rows
        // in view would still be those far down the previous list.
        scroll_top.set(0);
    });
    let revision = Memo::new(move |_| ui.list().with(|list| list.revision));
    let sort = Memo::new(move |_| list_sort());
    Effect::new(move |previous: Option<ListQuery>| {
        let filter = loading
            .source
            .with(|source| filter_of(source.as_ref(), ui.list_filter().get()));
        revision.with(|_| ());
        let query = ListQuery {
            sort: sort.get(),
            filter,
            outgoing: outgoing.get(),
        };
        // Sorted or filtered again: the focused message stays in view (not the scroll
        // position).
        let changed = previous.is_some_and(|previous| {
            (previous.sort, &previous.filter) != (query.sort, &query.filter)
        });
        loading.load_order(ui, query.clone(), container, changed);
        query
    });
}

/// Once the selection moves on, a filtered list lets go of the messages it kept though they
/// no longer pass the filter (marked read in the list of the unread): it loads again if one
/// of them is no longer selected.
fn follow_kept(ui: Ui, loading: Loading) {
    let selection = Memo::new(move |_| ui.selection().get());
    Effect::new(move |previous: Option<()>| {
        // Read, not only tracked: a memo computes when read, and one never read never changes.
        selection.with(|_| ());
        if previous.is_none() {
            return;
        }
        loading.touched.update_value(HashSet::clear);
        let source = loading.source.get_untracked();
        let filter = filter_of(source.as_ref(), ui.list_filter().get_untracked());
        if !filter.has_marks() || !is_folder_list(source.as_ref()) {
            return;
        }
        let stale = ui.list().with_untracked(|ListData { order, rows, .. }| {
            selection.with_untracked(|selection| {
                order.iter().any(|id| {
                    !selection.contains(*id)
                        && rows.get(id).is_some_and(|summary| !filter.matches(summary))
                })
            })
        });
        if stale {
            ui.list().update(|list| list.revision += 1);
        }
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
        ui.restore().clicked(id);
        ui.selection().set(Selection::single(id));
    }
}

/// The hint without an open mailbox: pick one, or that there are none yet.
fn no_mailbox_hint(has_folders: bool) -> (icondata::Icon, String, String, bool) {
    if has_folders {
        (
            icondata::LuInbox,
            "No mailbox open".to_owned(),
            "Pick a mailbox in the sidebar.".to_owned(),
            false,
        )
    } else {
        (
            icondata::LuFolder,
            "No folders yet".to_owned(),
            "They appear in the sidebar once Hermod has connected to the server.".to_owned(),
            false,
        )
    }
}

/// The hint shown instead of rows (icon, title, text, and whether a filter hid every message):
/// no mailbox (or, without `has_folders`, none to pick yet), an empty mailbox, nothing that passes the filter (its marks, the quick filter's
/// text or both), no search results.
fn empty_hint(
    source: Option<&ListSource>,
    empty: bool,
    filter: &MessageFilter,
    has_folders: bool,
    all_read: impl FnOnce() -> (String, String),
) -> Option<(icondata::Icon, String, String, bool)> {
    let text = filter.text.trim();
    let (all_unread, which) = match source {
        Some(ListSource::AllUnread(_)) => (true, "unread messages"),
        _ => (false, "messages in this folder"),
    };
    Some(match source {
        None => no_mailbox_hint(has_folders),
        Some(ListSource::Mailbox(_) | ListSource::AllUnread(_)) if empty => {
            match (filter_names(filter), text.is_empty()) {
                (Some(names), true) => (
                    icondata::LuInbox,
                    "No matching messages".to_owned(),
                    format!("No {which} match the filter ({names})."),
                    true,
                ),
                (Some(names), false) => (
                    icondata::LuListFilter,
                    "No matching messages".to_owned(),
                    format!("No {which} match “{text}” and the filter ({names})."),
                    true,
                ),
                (None, false) => (
                    icondata::LuListFilter,
                    "No matching messages".to_owned(),
                    format!("No {which} match “{text}”."),
                    true,
                ),
                (None, true) if all_unread => {
                    let (title, text) = all_read();
                    (icondata::LuCircleCheck, title, text, false)
                }
                (None, true) => (
                    icondata::LuInbox,
                    "No messages".to_owned(),
                    "This mailbox is empty.".to_owned(),
                    false,
                ),
            }
        }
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
            false,
        ),
        _ => return None,
    })
}

/// The hint shown instead of rows; when a filter hid every message, with a button that shows
/// them all (it clears the quick filter's text and the marks).
#[component]
fn ListEmptyState(source: Memo<Option<ListSource>>, loaded: RwSignal<bool>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    move || {
        let empty = loaded.get() && ui.list().with(|list| list.order.is_empty());
        let has_folders = ui
            .mailboxes
            .with(|all| all.values().any(|folders| !folders.is_empty()));
        let (icon, title, text, filtered) = source.with(|source| {
            let filter = filter_of(source.as_ref(), ui.list_filter().get());
            empty_hint(source.as_ref(), empty, &filter, has_folders, || {
                crate::all_unread::empty_text(ui)
            })
        })?;
        Some(view! {
            <div class="empty-state list-empty">
                <div class="empty-icon"><Icon icon /></div>
                <h2>{title}</h2>
                <p>{text}</p>
                {filtered.then(|| view! {
                    <button type="button" on:click=move |_| ui.list_filter().set(MessageFilter::default())>
                        "Show all messages"
                    </button>
                })}
            </div>
        })
    }
}

/// A row: sender and date over the subject and the markers; its context menu has the actions.
/// In an `outgoing` mailbox it names the recipients; `touched` collects the messages whose
/// unread or flag cell was clicked.
#[component]
fn Row(
    index: usize,
    id: i64,
    outgoing: Memo<bool>,
    places: Memo<Places>,
    touched: StoredValue<HashSet<i64>>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let menus = use_context::<crate::row_menu::RowMenus>();
    let today = expect_context::<Today>();
    let row = Memo::new(move |_| {
        // Followed: after midnight the times of yesterday's mail become dates.
        let now = today.now();
        let outgoing = outgoing.get();
        let places = places.get();
        ui.list().with(|ListData { rows, .. }| {
            rows.get(&id).map(|summary| {
                let mut row = MessageRow::from_summary(summary, now, outgoing);
                if places != Places::None {
                    ui.mailboxes
                        .with(|all| name_place(&mut row, summary, places, all));
                }
                row
            })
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
            on:dragstart=move |event| {
                let subject = row.with_untracked(|row| row.as_ref().map_or_default(|row| row.subject.clone()));
                crate::message_drag::start(ui, id, subject, &event);
            }
            on:click=move |event| click_row(ui, id, &event)
            on:contextmenu=move |event| {
                if let Some(menus) = menus {
                    menus.open(ui, id, &event);
                }
            }
            on:keydown=move |event| {
                if let Some(menus) = menus {
                    menus.open_from_key(ui, id, &event);
                }
            }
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
                    view! { <LineContent row touched places=places.get() /> }.into_any()
                } else {
                    view! { <RowContent row touched /> }.into_any()
                },
            )}
        </div>
    }
}

/// A click on a row's unread or flag cell: marks that message read or unread, flags or
/// unflags it, without selecting or opening it (the keyboard has its shortcuts for the
/// selection). A filtered list keeps it until the selection moves.
fn toggle_mark(
    ui: Ui,
    touched: StoredValue<HashSet<i64>>,
    id: i64,
    mark: Mark,
    event: &web_sys::MouseEvent,
) {
    event.stop_propagation();
    let flag = match mark {
        Mark::Unread => crate::triage::SEEN,
        Mark::Flagged => crate::triage::FLAGGED,
        Mark::Attachments => return,
    };
    let Some(has) = ui.list().with_untracked(|ListData { rows, .. }| {
        rows.get(&id)
            .map(|summary| summary.flags.iter().any(|known| known == flag))
    }) else {
        return;
    };
    touched.update_value(|touched| {
        touched.insert(id);
    });
    crate::triage::set_flag(ui, vec![id], flag, !has, false);
}

/// What a row's cell of `mark` shows: the unread dot or the flag when the message has it, a
/// faint one (shown on hover, to click) when not; the paperclip of a message with
/// attachments.
fn mark_symbol(mark: Mark, on: bool) -> AnyView {
    match (mark, on) {
        (Mark::Unread, true) => {
            view! { <span class="unread-dot" aria-label="Unread"></span> }.into_any()
        }
        (Mark::Unread, false) => {
            view! { <span class="unread-dot ghost" aria-hidden="true"></span> }.into_any()
        }
        (Mark::Flagged, true) => view! {
            <span class="flagged" aria-label="Flagged"><Icon icon=icondata::LuFlag /></span>
        }
        .into_any(),
        (Mark::Flagged, false) => view! {
            <span class="ghost" aria-hidden="true"><Icon icon=icondata::LuFlag /></span>
        }
        .into_any(),
        (Mark::Attachments, true) => view! {
            <span aria-label="Has attachments"><Icon icon=icondata::LuPaperclip /></span>
        }
        .into_any(),
        (Mark::Attachments, false) => ().into_any(),
    }
}

/// A row's unread or flag cell (`on`: the message has the mark): a click toggles the mark of
/// that message. A grid cell of its own in a one-line row; `inline` inside the one cell of a
/// row beside the reader.
#[component]
fn MarkCell(
    id: i64,
    mark: Mark,
    on: bool,
    touched: StoredValue<HashSet<i64>>,
    #[prop(optional)] inline: bool,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let class = match mark {
        Mark::Unread => "mark-toggle unread-toggle",
        Mark::Flagged | Mark::Attachments => "mark-toggle flag-toggle",
    };
    view! {
        <span
            class=class
            class:on=on
            role=(!inline).then_some("gridcell")
            data-tooltip=mark.toggle_title(on)
            on:click=move |event: web_sys::MouseEvent| toggle_mark(ui, touched, id, mark, &event)
            on:dblclick=|event: web_sys::MouseEvent| event.stop_propagation()
        >
            {mark_symbol(mark, on)}
        </span>
    }
}

/// The tooltip of where a message is, `Work · Projects / Atlas`; the folder's path alone without
/// an `account`.
fn place_title(account: Option<&str>, path: &str) -> String {
    account.map_or_else(|| path.to_owned(), |account| format!("{account} · {path}"))
}

/// The combined label of where a message is, `Work · Atlas`. The account gives way first when
/// there is no room for both, so the folder is always named.
fn place_label(account: Option<String>, folder: String) -> impl IntoView {
    view! {
        {account.map(|account| view! {
            <span class="place-account ellipsis">{account}</span>
            <span class="place-dot">" · "</span>
        })}
        <span class="place-folder ellipsis">{folder}</span>
    }
}

/// The cells of a one-line row that say where its message is. In All unread those of the
/// account and the folder's path (too long, it loses its start: the folder itself is its end),
/// and one cell for both that a narrow window shows instead.
fn place_cells(
    places: Places,
    account: Option<String>,
    folder: Option<(String, String)>,
) -> AnyView {
    let (name, path) = folder.unwrap_or_default();
    match places {
        Places::None => ().into_any(),
        Places::Folder => view! {
            <span class="folder ellipsis" role="gridcell" title=path>{name}</span>
        }
        .into_any(),
        Places::AccountAndFolder => {
            // Not known yet: its cells stay, empty.
            let title = account
                .as_deref()
                .map(|account| place_title(Some(account), &path));
            let both = title.is_some().then(|| place_label(account.clone(), name));
            view! {
                <span class="account-name ellipsis" role="gridcell" title=account.clone()>{account.clone()}</span>
                <span class="folder folder-path ellipsis" role="gridcell" title=path.clone()><bdi>{path.clone()}</bdi></span>
                <span class="folder folder-both" role="gridcell" title=title>{both}</span>
            }
            .into_any()
        }
    }
}

/// A row beside the reader: the unread dot at its start, sender and date over the subject
/// and the marks.
#[component]
fn RowContent(row: MessageRow, touched: StoredValue<HashSet<i64>>) -> impl IntoView {
    let MessageRow {
        id,
        unread,
        flagged,
        answered,
        has_attachments,
        subject,
        encrypted_subject,
        from,
        date,
        folder,
        account,
    } = row;
    let (from_tooltip, subject_tooltip) = (from.clone(), subject.clone());
    view! {
        <div class="row" role="gridcell">
            <MarkCell id mark=Mark::Unread on=unread touched inline=true />
            <div class="row-top">
                <span class="sender ellipsis" title=from_tooltip>{from}</span>
                {folder.map(|(name, path)| {
                    let title = place_title(account.as_deref(), &path);
                    view! { <span class="folder-tag" title=title>{place_label(account, name)}</span> }
                })}
                <span class="date">{date}</span>
            </div>
            <div class="row-bottom">
                <span class="subject ellipsis" class:encrypted-subject=encrypted_subject title=subject_tooltip>
                    {encrypted_subject.then(|| view! { <Icon icon=icondata::LuLock /> })}
                    {subject}
                </span>
                <span class="row-icons">
                    {mark_symbol(Mark::Attachments, has_attachments)}
                    {answered.then(|| view! { <span aria-label="Answered"><Icon icon=icondata::LuReply /></span> })}
                    <MarkCell id mark=Mark::Flagged on=flagged touched inline=true />
                </span>
            </div>
        </div>
    }
}

/// A row of the stacked layout, one line of cells under the column headers: unread, flag,
/// sender (or recipients), subject, where it is as `places` asks, attachment, answered, date. A
/// mark's cell stays when the message has not got it, so the columns line up.
#[component]
fn LineContent(
    row: MessageRow,
    touched: StoredValue<HashSet<i64>>,
    places: Places,
) -> impl IntoView {
    let MessageRow {
        id,
        unread,
        flagged,
        answered,
        has_attachments,
        subject,
        encrypted_subject,
        from,
        date,
        folder,
        account,
    } = row;
    let (from_tooltip, subject_tooltip) = (from.clone(), subject.clone());
    view! {
        <div
            class="row line"
            class:with-folder={places == Places::Folder}
            class:with-account={places == Places::AccountAndFolder}
        >
            <MarkCell id mark=Mark::Unread on=unread touched />
            <MarkCell id mark=Mark::Flagged on=flagged touched />
            <span class="sender ellipsis" role="gridcell" title=from_tooltip>{from}</span>
            <span class="subject ellipsis" role="gridcell" class:encrypted-subject=encrypted_subject title=subject_tooltip>
                {encrypted_subject.then(|| view! { <Icon icon=icondata::LuLock /> })}
                {subject}
            </span>
            {place_cells(places, account, folder)}
            <span class="mark" role="gridcell">{mark_symbol(Mark::Attachments, has_attachments)}</span>
            <span class="mark" role="gridcell">
                {answered.then(|| view! { <span aria-label="Answered"><Icon icon=icondata::LuReply /></span> })}
            </span>
            <span class="date" role="gridcell">{date}</span>
        </div>
    }
}

/// The column headers of the stacked layout. A click on a text header sorts a mailbox's list
/// by its column, a second click the other way; the sorted column shows an arrow. The unread,
/// flag and attachment headers (their names read, not shown) each switch a filter on or off;
/// the answered column has no action.
#[component]
fn ColumnHeaders(
    source: Memo<Option<ListSource>>,
    outgoing: Memo<bool>,
    places: Memo<Places>,
) -> impl IntoView {
    view! {
        <div class="list-columns" role="rowgroup">
            <div
                class="row line"
                class:with-folder=move || places.get() == Places::Folder
                class:with-account=move || places.get() == Places::AccountAndFolder
                role="row"
                aria-rowindex="1"
            >
                <FilterHeader source mark=Mark::Unread />
                <FilterHeader source mark=Mark::Flagged />
                <ColumnHeader source outgoing sort_key=SortKey::From />
                <ColumnHeader source outgoing sort_key=SortKey::Subject />
                {move || match places.get() {
                    Places::None => ().into_any(),
                    Places::Folder => view! {
                        <span role="columnheader" class="column-folder">"Folder"</span>
                    }.into_any(),
                    Places::AccountAndFolder => view! {
                        <span role="columnheader" class="column-account">"Account"</span>
                        <span role="columnheader" class="column-folder folder-path">"Folder"</span>
                        <span role="columnheader" class="column-folder folder-both">"Folder"</span>
                    }.into_any(),
                }}
                <FilterHeader source mark=Mark::Attachments />
                <span role="columnheader" class="column-icon" data-tooltip="Answered">
                    <span class="visually-hidden">"Answered"</span>
                    <Icon icon=icondata::LuReply />
                </span>
                <ColumnHeader source outgoing sort_key=SortKey::Date column_class="column-date" />
            </div>
        </div>
    }
}

/// The current order as the headers show it, outside a reactive context (an event handler).
fn untracked_sort() -> MessageSort {
    crate::settings::Settings::current().map_or_else(MessageSort::default, |settings| {
        settings
            .general
            .with_untracked(|general| shown_sort(general.message_sort))
    })
}

/// The arrow of the sort's direction: up for ascending, down for descending.
fn direction_icon(descending: bool) -> impl IntoView {
    if descending {
        view! { <Icon icon=icondata::LuArrowDown /> }.into_any()
    } else {
        view! { <Icon icon=icondata::LuArrowUp /> }.into_any()
    }
}

/// A text column header: a button that sorts by `sort_key`; disabled for search hits, which
/// keep the search's order.
#[component]
fn ColumnHeader(
    source: Memo<Option<ListSource>>,
    outgoing: Memo<bool>,
    sort_key: SortKey,
    #[prop(optional)] column_class: &'static str,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let key = sort_key;
    let sortable = move || source.with(|source| is_folder_list(source.as_ref()));
    let active = move || sortable() && list_sort().key == key;
    view! {
        <span
            role="columnheader"
            class=column_class
            aria-sort=move || if sortable() { aria_sort(list_sort(), key) } else { None }
        >
            <button
                type="button"
                class="column-sort"
                class:active=active
                title=move || sort_title(key, outgoing.get())
                disabled=move || !sortable()
                on:click=move |_| choose_sort(ui, untracked_sort().choose(key))
            >
                <span>{move || key_label(key, outgoing.get())}</span>
                {move || active().then(|| view! {
                    <span class="sort-arrow">{direction_icon(list_sort().descending)}</span>
                })}
            </button>
        </span>
    }
}

/// What a filter's toggle shows: the unread dot, the flag or the paperclip.
fn filter_symbol(mark: Mark) -> AnyView {
    match mark {
        Mark::Unread => view! { <span class="filter-dot"></span> }.into_any(),
        Mark::Flagged => view! { <Icon icon=icondata::LuFlag /> }.into_any(),
        Mark::Attachments => view! { <Icon icon=icondata::LuPaperclip /> }.into_any(),
    }
}

/// A toggle of the filter of `mark`: pressed (and glowing) while the list shows only the
/// messages with it. Off while `enabled` is not (search hits are not filtered).
#[component]
fn FilterToggle(mark: Mark, enabled: Signal<bool>, button_class: &'static str) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let on = move || enabled.get() && ui.list_filter().with(|filter| mark.is_on(filter));
    let title = move || {
        mark.resting_title()
            .filter(|_| ui.all_unread().is_open() && listing_mailbox(ui))
            .unwrap_or_else(|| mark.filter_title(on()))
    };
    view! {
        <button
            type="button"
            class=button_class
            aria-label=mark.label()
            aria-pressed=move || on().to_string()
            data-tooltip=title
            disabled=move || !enabled.get()
            on:click=move |_| ui
                .list_filter()
                .update(|filter| *filter = mark.toggled(std::mem::take(filter)))
        >
            {filter_symbol(mark)}
        </button>
    }
}

/// An icon column header: the toggle of its mark's filter; resting for search hits.
#[component]
fn FilterHeader(source: Memo<Option<ListSource>>, mark: Mark) -> impl IntoView {
    let enabled = Signal::derive(move || {
        source.with(|source| match source {
            Some(ListSource::AllUnread(_)) => mark != Mark::Unread,
            source => is_folder_list(source.as_ref()),
        })
    });
    view! {
        <span role="columnheader" class="column-icon">
            <FilterToggle mark enabled button_class="column-filter" />
        </span>
    }
}

/// The state of the quick filter's field: what is typed, and the text that waits for typing
/// to pause (by its ticket: a newer one, or the text applied meanwhile, makes it do nothing).
#[derive(Clone, Copy)]
struct QuickFilterField {
    ui: Ui,
    typed: RwSignal<String>,
    pending: StoredValue<u32>,
    input: NodeRef<html::Input>,
}

impl QuickFilterField {
    /// The field with the list filter's text; it empties when the filter loses its text.
    fn new(ui: Ui) -> Self {
        let field = Self {
            ui,
            typed: RwSignal::new(
                ui.list_filter()
                    .with_untracked(|filter| filter.text.clone()),
            ),
            pending: StoredValue::new(0),
            input: NodeRef::new(),
        };
        field.follow_reset();
        field
    }

    /// The filter lost its text (another folder opened, "Show all messages"): the field
    /// empties too, and what waits for the pause is dropped.
    fn follow_reset(self) {
        let cleared =
            Memo::new(move |_| self.ui.list_filter().with(|filter| filter.text.is_empty()));
        let folder = Memo::new(move |_| {
            self.ui
                .mailbox
                .with(|open| open.as_ref().map(|open| open.id))
        });
        Effect::new(move |_| {
            folder.with(|_| ());
            if cleared.get() {
                self.cancel();
                self.typed.set(String::new());
            }
        });
    }

    /// Drops the text that waits for the pause; the ticket of the next one.
    fn cancel(self) -> u32 {
        let ticket = self.pending.get_value().wrapping_add(1);
        self.pending.set_value(ticket);
        ticket
    }

    /// Filters the list by `text` (trimmed) at once.
    fn apply(self, text: &str) {
        self.cancel();
        let text = text.trim();
        let filter = self.ui.list_filter();
        if filter.with_untracked(|filter| filter.text != text) {
            filter.update(|filter| text.clone_into(&mut filter.text));
        }
    }

    /// Filters the list by `text` once typing pauses, unless more is typed meanwhile.
    fn apply_soon(self, text: String) {
        let ticket = self.cancel();
        set_timeout(
            move || {
                if self.pending.try_get_value() == Some(ticket) {
                    self.apply(&text);
                }
            },
            crate::search::TYPING_PAUSE,
        );
    }

    /// `text` was typed: an empty field shows the whole folder at once; as in the search box,
    /// a first letter waits for a second one.
    fn typed_text(self, text: String) {
        self.typed.set(text.clone());
        if text.trim().is_empty() {
            self.apply("");
        } else if crate::search::searches_as_typed(&text) {
            self.apply_soon(text);
        }
    }

    /// Empties the field and the filter's text.
    fn clear(self) {
        self.typed.set(String::new());
        self.apply("");
    }

    /// Escape clears the field (in an empty one, leaves it), Enter filters at once, ↓ moves
    /// on to the first row.
    fn key_down(self, event: &web_sys::KeyboardEvent) {
        // An input method's own keys, such as the Escape that drops a composition.
        if keys::is_composing(event) {
            return;
        }
        match event.key().as_str() {
            "Escape" => {
                event.prevent_default();
                if self.typed.with_untracked(String::is_empty) {
                    if let Some(element) = self.input.get_untracked() {
                        let _ = element.blur();
                    }
                } else {
                    self.clear();
                }
            }
            "Enter" => {
                event.prevent_default();
                self.apply(&self.typed.get_untracked());
            }
            "ArrowDown" if crate::search::focus_first_hit(self.ui) => {
                event.prevent_default();
            }
            _ => {}
        }
    }

    /// The × clears the field; the focus stays in it.
    fn clear_and_focus(self) {
        self.clear();
        if let Some(element) = self.input.get_untracked() {
            let _ = element.focus();
        }
    }
}

/// The quick filter: a text field by the search box that narrows the open folder's list as you
/// type, once typing pauses (Enter at once, an emptied field at once). A message stays when
/// every word typed starts a word of its sender, recipients or subject, without case or
/// accents; the list keeps its order and its icon filters. Escape or the × clears it (Escape
/// in the empty field leaves it), ↓ moves on to the first row; another folder clears it too.
#[component]
pub(crate) fn QuickFilter() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let field = QuickFilterField::new(ui);
    let active = move || ui.list_filter().with(|filter| !filter.text.is_empty());
    let label = move || {
        if ui.all_unread().is_open() {
            "Filter this list"
        } else {
            "Filter this folder"
        }
    };
    view! {
        <div class="quick-filter" class:active=active>
            <Icon icon=icondata::LuListFilter />
            <input
                {..crate::technical_text::technical_text()}
                type="text"
                autocomplete="off"
                placeholder=label
                aria-label=label
                node_ref=field.input
                prop:value=move || field.typed.get()
                on:input=move |event| field.typed_text(event_target_value(&event))
                on:keydown=move |event| field.key_down(&event)
            />
            <Show when=move || !field.typed.with(String::is_empty)>
                <button
                    type="button"
                    class="quick-filter-clear"
                    aria-label="Clear the filter"
                    data-tooltip="Clear the filter"
                    on:click=move |_| field.clear_and_focus()
                >
                    <Icon icon=icondata::LuX />
                </button>
            </Show>
        </div>
    }
}

/// What the live region under the list says about the quick filter: how many messages of the
/// folder match its text. Nothing without text, or while the list loads.
fn quick_filter_status(filtering: bool, loaded: bool, count: usize) -> String {
    match (filtering && loaded, count) {
        (false, _) => String::new(),
        (true, 0) => "No messages match the filter".to_owned(),
        (true, 1) => "1 message matches the filter".to_owned(),
        (true, count) => format!("{count} messages match the filter"),
    }
}

/// What the live region under the list says about a search: how many hits (`more` when
/// further pages wait), or that there are none. Nothing while no search is listed.
fn search_status(searching: bool, loaded: bool, count: usize, more: bool) -> String {
    match (searching && loaded, count, more) {
        (false, _, _) => String::new(),
        (true, 0, _) => "No results".to_owned(),
        (true, 1, false) => "1 result".to_owned(),
        (true, count, false) => format!("{count} results"),
        (true, count, true) => format!("More than {count} results"),
    }
}

/// Announces the outcome of a search, or how many messages the quick filter left, to screen
/// readers, politely (a refused query is announced at the search box).
#[component]
fn SearchStatus(loading: Loading) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let text = move || {
        let searching = loading
            .source
            .with(|source| matches!(source, Some(ListSource::Search(_))));
        let count = ui.list().with(|list| list.order.len());
        if !searching {
            let filtering = ui.list_filter().with(|filter| !filter.text.is_empty());
            return quick_filter_status(filtering, loading.loaded.get(), count);
        }
        let more = loading.next.with_value(Option::is_some);
        search_status(searching, loading.loaded.get(), count, more)
    };
    view! { <p class="visually-hidden search-status" role="status" aria-live="polite">{text}</p> }
}

/// Whether the list shows a mailbox or All unread, not search hits. Read in a reactive context,
/// it tracks them.
pub(crate) fn listing_mailbox(ui: Ui) -> bool {
    (ui.mailbox.with(Option::is_some) || ui.all_unread().is_open())
        && ui.query.with(|query| query.trim().is_empty())
}

/// By the quick filter: what the icon filters hide, `Filtered: unread, flagged`, so that a
/// short or empty list explains itself.
#[component]
pub(crate) fn FilterHint() -> impl IntoView {
    let ui = expect_context::<Ui>();
    move || {
        let hint = ui
            .list_filter()
            .with(|filter| {
                let unread = filter.unread && !ui.all_unread().is_open();
                filter_hint(&MessageFilter {
                    unread,
                    ..filter.clone()
                })
            })
            .filter(|_| listing_mailbox(ui))?;
        Some(view! { <span class="list-filter-hint">{hint}</span> })
    }
}

/// By the quick filter beside the reader (where there are no column headers): what a
/// mailbox's list is sorted by and which way, and its filters. Not while searching: search
/// hits keep the search's own order.
#[component]
pub(crate) fn ListControls() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let shown = move || !stacked() && listing_mailbox(ui);
    let outgoing = Memo::new(move |_| showing_outgoing(ui));
    let change_key = move |event: leptos::ev::Event| {
        let sort = untracked_sort();
        match key_of_value(&event_target_value(&event)) {
            Some(key) if key != sort.key => choose_sort(ui, sort.choose(key)),
            _ => {}
        }
    };
    let flip = move |_| {
        let sort = untracked_sort();
        choose_sort(ui, sort.choose(sort.key));
    };
    view! {
        <Show when=shown>
            <div class="list-sort">
                <select class="sort-key" aria-label="Sort by" title="Sort by" on:change=change_key>
                    {MENU_KEYS.into_iter().map(|key| view! {
                        <option value=key_value(key) prop:selected=move || list_sort().key == key>
                            {move || key_label(key, outgoing.get())}
                        </option>
                    }).collect_view()}
                </select>
                <button
                    type="button"
                    class="sort-toggle sort-direction"
                    title=move || direction_label(list_sort())
                    aria-label=move || format!("Order: {}", direction_label(list_sort()).to_lowercase())
                    on:click=flip
                >
                    {move || direction_icon(list_sort().descending)}
                </button>
                <span class="list-filters" role="group" aria-label="Show only">
                    {Mark::FILTERS.into_iter().map(|mark| view! {
                        <FilterToggle
                            mark
                            enabled=Signal::derive(move || mark != Mark::Unread || !ui.all_unread().is_open())
                            button_class="sort-toggle filter-toggle"
                        />
                    }).collect_view()}
                </span>
            </div>
        </Show>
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

/// The list scrolled: it is measured again, and an open row menu, which stays with its row,
/// closes.
fn scrolled(menus: Option<crate::row_menu::RowMenus>, measure: impl Fn()) {
    measure();
    if let Some(menus) = menus {
        menus.close(false);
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
    // The quick filter's row over the list comes and goes with a listed folder (not search
    // hits), and changes the list's height.
    Effect::new(move |_| {
        let _listing = listing_mailbox(ui);
        request_animation_frame(measure);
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

impl Loading {
    /// Nothing loaded yet for `source`.
    fn new(source: Memo<Option<ListSource>>) -> Self {
        Self {
            source,
            generation: StoredValue::new(0),
            pages: StoredValue::new(HashSet::new()),
            epoch: RwSignal::new(0),
            loaded: RwSignal::new(false),
            next: StoredValue::new(None),
            more: StoredValue::new(false),
            touched: StoredValue::new(HashSet::new()),
        }
    }
}

#[component]
pub(crate) fn MessageList() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let menus = use_context::<crate::row_menu::RowMenus>();
    let source = Memo::new(move |_| {
        crate::state::list_source(ui.mailbox.get(), &ui.query.get(), ui.search.get())
            .or_else(|| ui.all_unread().revision().map(ListSource::AllUnread))
    });
    let loading = Loading::new(source);
    let outgoing = Memo::new(move |_| showing_outgoing(ui));
    let places = Memo::new(move |_| source.with(|source| Places::of(source.as_ref())));
    let container = NodeRef::<html::Div>::new();
    let (scroll_top, viewport) = (RwSignal::new(0), RwSignal::new(800));
    follow_source(ui, loading, container, scroll_top, outgoing);
    follow_kept(ui, loading);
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
            aria-label=move || list_label(ui)
            aria-multiselectable="true"
            aria-rowcount=move || count.get() + header_rows()
            on:keydown=move |event| list_keys(ui, loading, &event)
        >
            {move || stacked().then(|| view! { <ColumnHeaders source outgoing places /> })}
            <div class="message-list" node_ref=container on:scroll=move |_| scrolled(menus, measure)>
                <div class="list-spacer" role="rowgroup" style=height>
                    <For
                        each=move || visible.get()
                        key=|row| *row
                        children=move |(index, id)| view! {
                            <Row index id outgoing places touched=loading.touched />
                        }
                    />
                </div>
                <ListEmptyState source loaded=loading.loaded />
            </div>
        </div>
        <SearchStatus loading />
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
            touched: StoredValue::new(HashSet::new()),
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
            to: Some("Bob <bob@example.org>, carol@example.org".to_owned()),
            date: 0,
            flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
            size: 10,
            has_attachments: false,
            mailbox: Some(2),
        }
    }

    #[test]
    fn the_live_region_says_how_many_messages_the_quick_filter_left() {
        assert_eq!(quick_filter_status(false, true, 3), "");
        assert_eq!(quick_filter_status(true, false, 3), "", "still loading");
        assert_eq!(
            quick_filter_status(true, true, 0),
            "No messages match the filter"
        );
        assert_eq!(
            quick_filter_status(true, true, 1),
            "1 message matches the filter"
        );
        assert_eq!(
            quick_filter_status(true, true, 7),
            "7 messages match the filter"
        );
    }

    #[test]
    fn the_live_region_says_how_many_hits_a_search_found() {
        assert_eq!(search_status(false, true, 3, false), "");
        assert_eq!(search_status(true, false, 0, false), "", "still loading");
        assert_eq!(search_status(true, true, 0, false), "No results");
        assert_eq!(search_status(true, true, 1, false), "1 result");
        assert_eq!(search_status(true, true, 42, false), "42 results");
        assert_eq!(
            search_status(true, true, 200, true),
            "More than 200 results"
        );
    }

    #[test]
    fn a_page_loads_the_rows_of_its_ids_in_the_list_order() {
        let order: Vec<i64> = (0..450).rev().collect();
        assert_eq!(page_ids(&order, 0).len(), PAGE_ROWS);
        assert_eq!(page_ids(&order, 0)[0], 449);
        assert_eq!(page_ids(&order, 2), (0..50).rev().collect::<Vec<_>>());
        assert_eq!(page_ids(&order, 3), Vec::<i64>::new());
    }

    #[test]
    fn the_sorted_column_says_its_direction() {
        let newest = MessageSort::default();
        assert_eq!(aria_sort(newest, SortKey::Date), Some("descending"));
        assert_eq!(aria_sort(newest, SortKey::Subject), None);
        let by_subject = newest.choose(SortKey::Subject);
        assert_eq!(aria_sort(by_subject, SortKey::Subject), Some("ascending"));
        assert_eq!(direction_label(by_subject), "A to Z");
        assert_eq!(direction_label(newest), "Newest first");
        assert_eq!(direction_label(newest.choose(SortKey::From)), "A to Z");
        for key in MENU_KEYS {
            assert_eq!(key_of_value(key_value(key)), Some(key));
        }
        assert_eq!(key_of_value("size"), None);
        assert_eq!(key_of_value("unread"), None);
    }

    #[test]
    fn the_correspondent_column_is_to_in_sent_and_drafts() {
        let by_from = MessageSort::default().choose(SortKey::From);
        assert_eq!(requested_sort(by_from, false).key, SortKey::From);
        assert_eq!(requested_sort(by_from, true).key, SortKey::To);
        assert!(!requested_sort(by_from, true).descending);
        let by_date = MessageSort::default();
        assert_eq!(requested_sort(by_date, true), by_date);
        // Saved as To (by hand): the From column is the sorted one, senders outside Sent.
        let by_to = MessageSort {
            key: SortKey::To,
            descending: true,
        };
        assert_eq!(shown_sort(by_to).key, SortKey::From);
        assert_eq!(
            aria_sort(shown_sort(by_to), SortKey::From),
            Some("descending")
        );
        assert_eq!(requested_sort(by_to, false).key, SortKey::From);
        assert_eq!(key_label(SortKey::From, false), "From");
        assert_eq!(key_label(SortKey::From, true), "To");
        assert_eq!(sort_title(SortKey::From, true), "Sort by recipient");
        assert_eq!(key_value(SortKey::To), "from");
    }

    fn mailbox(special_use: Option<&str>) -> MailboxSummary {
        MailboxSummary {
            id: 1,
            account: "work".to_owned(),
            name: "Sent".to_owned(),
            display_name: "Sent".to_owned(),
            delimiter: None,
            special_use: special_use.map(str::to_owned),
            message_count: 0,
            unread_count: 0,
            synced: true,
            in_all_unread: false,
        }
    }

    #[test]
    fn sent_and_drafts_are_outgoing() {
        assert!(is_outgoing(&mailbox(Some("\\Sent"))));
        assert!(is_outgoing(&mailbox(Some("\\drafts"))));
        assert!(!is_outgoing(&mailbox(Some("\\Trash"))));
        assert!(!is_outgoing(&mailbox(None)));
    }

    #[test]
    fn the_icon_headers_toggle_filters_that_say_what_they_do() {
        let none = MessageFilter::default();
        assert_eq!(filter_hint(&none), None);
        let unread = Mark::Unread.toggled(none.clone());
        assert!(Mark::Unread.is_on(&unread));
        assert!(!Mark::Flagged.is_on(&unread));
        let both = Mark::Flagged.toggled(unread);
        assert_eq!(
            filter_hint(&both).as_deref(),
            Some("Filtered: unread, flagged")
        );
        let all = Mark::Attachments.toggled(both);
        assert_eq!(
            filter_hint(&all).as_deref(),
            Some("Filtered: unread, flagged, with attachments")
        );
        assert_eq!(
            Mark::Unread.toggled(Mark::Unread.toggled(none.clone())),
            none
        );
        // The quick filter's text shows in its own field, not in the hint.
        let text_only = MessageFilter {
            text: "mara".to_owned(),
            ..MessageFilter::default()
        };
        assert_eq!(filter_hint(&text_only), None);
        assert_eq!(
            Mark::Unread.filter_title(false),
            "Show only unread messages"
        );
        assert_eq!(
            Mark::Unread.filter_title(true),
            "Showing only unread — click to show all"
        );
        assert_eq!(Mark::Flagged.toggle_title(true), "Remove the flag");
        assert_eq!(Mark::Unread.toggle_title(false), "Mark as unread");
    }

    #[test]
    fn an_account_without_folders_is_not_told_to_pick_one() {
        let title = |has_folders| {
            empty_hint(
                None,
                false,
                &MessageFilter::default(),
                has_folders,
                Default::default,
            )
            .unwrap()
            .1
        };
        assert_eq!(title(true), "No mailbox open");
        assert_eq!(title(false), "No folders yet");
    }

    #[test]
    fn an_empty_list_says_when_the_filter_hid_every_message() {
        let hint = |source: Option<&ListSource>, empty, filter: &MessageFilter| {
            empty_hint(source, empty, filter, true, || {
                ("All read".to_owned(), "No unread mail in Work.".to_owned())
            })
        };
        let open = ListSource::Mailbox(crate::state::OpenMailbox::of(&mailbox(None)));
        let only_flagged = Mark::Flagged.toggled(MessageFilter::default());
        let (_, title, text, filtered) = hint(Some(&open), true, &only_flagged).unwrap();
        assert_eq!(title, "No matching messages");
        assert_eq!(
            text,
            "No messages in this folder match the filter (flagged)."
        );
        assert!(filtered);
        let (_, title, _, filtered) = hint(Some(&open), true, &MessageFilter::default()).unwrap();
        assert_eq!(title, "No messages");
        assert!(!filtered);
        assert!(hint(Some(&open), false, &only_flagged).is_none());
        // The quick filter's text, alone and with a mark.
        let text_only = MessageFilter {
            text: " mara ".to_owned(),
            ..MessageFilter::default()
        };
        let (_, title, text, filtered) = hint(Some(&open), true, &text_only).unwrap();
        assert_eq!(title, "No matching messages");
        assert_eq!(text, "No messages in this folder match “mara”.");
        assert!(filtered);
        let flagged_text = MessageFilter {
            flagged: true,
            ..text_only
        };
        let (_, _, text, _) = hint(Some(&open), true, &flagged_text).unwrap();
        assert_eq!(
            text,
            "No messages in this folder match “mara” and the filter (flagged)."
        );
        // All unread: that everything is read is good news; its filter for the unread rests.
        let all_unread = ListSource::AllUnread(0);
        let unread = Mark::Unread.toggled(MessageFilter::default());
        let filter = filter_of(Some(&all_unread), unread);
        let (_, title, text, filtered) = hint(Some(&all_unread), true, &filter).unwrap();
        assert_eq!((title.as_str(), filtered), ("All read", false));
        assert_eq!(text, "No unread mail in Work.");
        let (_, title, text, _) = hint(Some(&all_unread), true, &only_flagged).unwrap();
        assert_eq!(title, "No matching messages");
        assert_eq!(text, "No unread messages match the filter (flagged).");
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
        let row = MessageRow::new(&summary(&[]), "12:00".to_owned(), false);
        assert!(row.unread);
        assert!(!row.flagged);
        assert_eq!(row.subject, "(no subject)");
        assert_eq!(row.from, "Alice");
        let read = MessageRow::new(&summary(&["\\Seen", "\\Flagged"]), String::new(), false);
        assert!(!read.unread);
        assert!(read.flagged);
    }

    #[test]
    fn rows_of_sent_mail_name_the_recipients() {
        let row = MessageRow::new(&summary(&[]), String::new(), true);
        assert_eq!(row.from, "Bob +1");
        let mut nobody = summary(&[]);
        nobody.to = None;
        assert_eq!(
            MessageRow::new(&nobody, String::new(), true).from,
            "(no recipient)"
        );
    }

    #[test]
    fn search_hits_beyond_one_folder_name_their_folder() {
        let mailbox = |id: i64, name: &str| MailboxSummary {
            id,
            account: "work".to_owned(),
            name: name.to_owned(),
            display_name: name.to_owned(),
            delimiter: Some("/".to_owned()),
            special_use: None,
            message_count: 0,
            unread_count: 0,
            synced: true,
            in_all_unread: false,
        };
        let mailboxes = HashMap::from([(
            "work".to_owned(),
            vec![mailbox(1, "INBOX"), mailbox(2, "Archive/2026")],
        )]);
        assert_eq!(
            folder_label(&mailboxes, 2),
            Some(("2026".to_owned(), "Archive/2026".to_owned()))
        );
        assert_eq!(
            folder_label(&mailboxes, 1),
            Some(("Inbox".to_owned(), "INBOX".to_owned()))
        );
        assert_eq!(folder_label(&mailboxes, 9), None);
        let search = |scope: SearchScope| {
            ListSource::Search(SearchSpec {
                query: "x".to_owned(),
                scope,
                sort: SearchSort::Date,
                server: false,
            })
        };
        let account = SearchScope::Account("work".to_owned());
        assert_eq!(
            Places::of(Some(&search(SearchScope::Everywhere))),
            Places::Folder
        );
        assert_eq!(Places::of(Some(&search(account))), Places::Folder);
        assert_eq!(
            Places::of(Some(&search(SearchScope::Mailbox(1)))),
            Places::None
        );
        assert_eq!(Places::of(None), Places::None);

        // All unread names the account and the path too.
        let places = Places::of(Some(&ListSource::AllUnread(0)));
        let mut hit = summary(&[]);
        hit.mailbox = Some(2);
        let mut row = MessageRow::new(&hit, String::new(), false);
        name_place(&mut row, &hit, places, &mailboxes);
        assert_eq!(row.account.as_deref(), Some("work"));
        let (name, path) = row.folder.unwrap();
        assert_eq!(
            place_title(row.account.as_deref(), &path),
            "work · Archive / 2026"
        );
        assert_eq!((name.as_str(), place_title(None, &path)), ("2026", path));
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
