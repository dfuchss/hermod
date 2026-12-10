//! The message list: a virtualised table (leptos-struct-table) that loads pages of the open
//! mailbox or of the search hits on demand. Each row shows the sender and date over the
//! subject, with an unread dot and flag and reply marks. j/k or the arrow keys move the
//! selection.

use crate::api;
use crate::format;
use crate::keys;
use crate::state::{ListSource, Ui};
use hermod_protocol::{MessageSummary, OBSCURED_SUBJECT};
use leptos::html;
use leptos::prelude::*;
use leptos_icons::Icon;
use leptos_struct_table::{
    EventHandler, PaginatedTableDataProvider, Selection, SelectionChangeEvent, TableContent,
    TableRow,
};
use std::collections::HashMap;

/// Height of a row in pixels; `--row-h` in styles.css matches.
const ROW_HEIGHT: i32 = 68;

/// One line of the list, with the texts already formatted.
#[derive(TableRow, Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent markers, each shown as its own icon"
)]
pub(crate) struct MessageRow {
    #[table(skip)]
    pub id: i64,
    #[table(skip)]
    pub unread: bool,
    #[table(skip)]
    pub flagged: bool,
    #[table(skip)]
    pub answered: bool,
    #[table(skip)]
    pub has_attachments: bool,
    pub subject: String,
    /// The real subject is inside the encryption (RFC 9788): the row says so.
    #[table(skip)]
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

/// Rows per request to the backend.
const PAGE_ROWS: usize = 200;

/// Loads pages of what [`ListSource`] names; the table reloads whenever it changes. Remembers
/// the message id of every loaded row index, for moving the selection with the keyboard.
struct MessagePages {
    source: Memo<Option<ListSource>>,
    row_ids: StoredValue<HashMap<usize, i64>>,
    /// Whether the first page came back empty, for the empty-state hints.
    first_page_empty: RwSignal<bool>,
    /// The open message and the selected row: the table clears its selection when it
    /// reloads (after a sync or a flag change), so a loaded page selects the open message
    /// again.
    open_message: RwSignal<Option<i64>>,
    selected_index: RwSignal<Option<usize>>,
}

impl PaginatedTableDataProvider<MessageRow, usize> for MessagePages {
    const PAGE_ROW_COUNT: usize = PAGE_ROWS;

    async fn get_page(&self, page_index: usize) -> Result<Vec<MessageRow>, String> {
        let offset = page_index * PAGE_ROWS;
        let summaries = match self.source.get_untracked() {
            None => Vec::new(),
            Some(ListSource::Mailbox(mailbox)) => {
                api::list_messages(mailbox.id, offset, PAGE_ROWS).await?
            }
            Some(ListSource::Search(query)) => api::search(&query, offset, PAGE_ROWS).await?,
        };
        if page_index == 0 {
            self.first_page_empty.set(summaries.is_empty());
        }
        self.row_ids.update_value(|ids| {
            for (position, summary) in summaries.iter().enumerate() {
                ids.insert(offset + position, summary.id);
            }
        });
        if let Some(open) = self.open_message.get_untracked()
            && let Some(position) = summaries.iter().position(|summary| summary.id == open)
        {
            self.selected_index.set(Some(offset + position));
        }
        let now = format::now_seconds();
        Ok(summaries
            .iter()
            .map(|summary| MessageRow::from_summary(summary, now))
            .collect())
    }

    fn row_count(&self) -> impl Future<Output = Option<usize>> {
        let count = match self.source.get_untracked() {
            None => Some(0),
            Some(ListSource::Mailbox(mailbox)) => usize::try_from(mailbox.message_count).ok(),
            // Unknown: the first short page ends the list.
            Some(ListSource::Search(_)) => None,
        };
        std::future::ready(count)
    }

    fn track(&self) {
        self.source.track();
    }
}

/// A row: sender and date over the subject, with the unread dot and the flag and reply marks.
#[expect(
    clippy::too_many_arguments,
    reason = "the signature leptos-struct-table expects of a row renderer"
)]
fn message_row(
    class: Signal<String>,
    row: RwSignal<MessageRow>,
    _index: usize,
    selected: Signal<bool>,
    on_select: EventHandler<web_sys::MouseEvent>,
    _columns: RwSignal<Vec<usize>>,
) -> impl IntoView {
    let classes = move || {
        let mut classes = class.get();
        if row.with(|row| row.unread) {
            classes.push_str(" unread");
        }
        if selected.get() {
            classes.push_str(" selected");
        }
        classes
    };
    move || {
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
        } = row.get();
        let on_select = on_select.clone();
        let (from_tooltip, subject_tooltip) = (from.clone(), subject.clone());
        view! {
            <tr
                class=classes
                aria-selected=move || selected.get().to_string()
                on:click=move |event| on_select.run(event)
            >
                <td>
                    <div class="row">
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
                            <span class="row-icons">
                                {has_attachments.then(|| view! { <span aria-label="Has attachments"><Icon icon=icondata::LuPaperclip /></span> })}
                                {answered.then(|| view! { <span aria-label="Answered"><Icon icon=icondata::LuReply /></span> })}
                                {flagged.then(|| view! { <span class="flagged" aria-label="Flagged"><Icon icon=icondata::LuFlag /></span> })}
                            </span>
                        </div>
                    </div>
                </td>
            </tr>
        }
    }
}

/// Scrolls the list so the row at `index` is fully visible.
fn scroll_into_view(container: NodeRef<html::Div>, index: usize) {
    let Some(element) = container.get_untracked() else {
        return;
    };
    let top = i32::try_from(index)
        .unwrap_or(i32::MAX)
        .saturating_mul(ROW_HEIGHT);
    let bottom = top.saturating_add(ROW_HEIGHT);
    let visible_top = element.scroll_top();
    let visible_bottom = visible_top + element.client_height();
    if top < visible_top {
        element.set_scroll_top(top);
    } else if bottom > visible_bottom {
        element.set_scroll_top(bottom - element.client_height());
    }
}

/// j/k and the arrow keys (outside the reader, where they scroll) move the selection.
fn navigate_with_keys(
    selected_index: RwSignal<Option<usize>>,
    select_row: impl Fn(usize) + 'static,
) {
    let listener = window_event_listener(leptos::ev::keydown, move |event| {
        if !keys::is_plain_shortcut(&event) {
            return;
        }
        let current = selected_index.get_untracked();
        let next = match event.key().as_str() {
            "j" => current.map_or(0, |index| index + 1),
            "ArrowDown" if !keys::in_reader(&event) => current.map_or(0, |index| index + 1),
            "k" => current.map_or(0, |index| index.saturating_sub(1)),
            "ArrowUp" if !keys::in_reader(&event) => {
                current.map_or(0, |index| index.saturating_sub(1))
            }
            _ => return,
        };
        event.prevent_default();
        select_row(next);
    });
    on_cleanup(move || listener.remove());
}

/// The hint shown instead of rows: no mailbox, an empty mailbox, no search results.
#[component]
fn ListEmptyState(
    source: Memo<Option<ListSource>>,
    first_page_empty: RwSignal<bool>,
) -> impl IntoView {
    move || {
        let (icon, title, text) = match source.get() {
            None => (
                icondata::LuInbox,
                "No mailbox open".to_owned(),
                "Pick a mailbox in the sidebar.".to_owned(),
            ),
            Some(ListSource::Mailbox(mailbox)) if mailbox.message_count == 0 => (
                icondata::LuInbox,
                "No messages".to_owned(),
                "This mailbox is empty.".to_owned(),
            ),
            Some(ListSource::Search(query)) if first_page_empty.get() => (
                icondata::LuSearchX,
                "No results".to_owned(),
                format!("Nothing in your mail matches “{query}”."),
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

/// Another mailbox or query starts without a selection; a reload of the same list (after a
/// sync or a flag change) keeps it.
fn reset_on_new_list(
    source: Memo<Option<ListSource>>,
    selected_index: RwSignal<Option<usize>>,
    row_ids: StoredValue<HashMap<usize, i64>>,
    first_page_empty: RwSignal<bool>,
) {
    let list_identity = Memo::new(move |_| {
        source.with(|source| match source {
            Some(ListSource::Mailbox(mailbox)) => {
                Some((mailbox.account.clone(), mailbox.name.clone()))
            }
            Some(ListSource::Search(query)) => Some((String::new(), query.clone())),
            None => None,
        })
    });
    Effect::new(move |_| {
        list_identity.track();
        selected_index.set(None);
        row_ids.update_value(HashMap::clear);
        first_page_empty.set(false);
    });
}

#[component]
pub(crate) fn MessageList() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let source = Memo::new(move |_| crate::state::list_source(ui.mailbox.get(), &ui.query.get()));
    let selected_index = RwSignal::new(None::<usize>);
    let row_ids = StoredValue::new(HashMap::new());
    let first_page_empty = RwSignal::new(false);
    reset_on_new_list(source, selected_index, row_ids, first_page_empty);
    // A message moved or deleted from the reader leaves the list: so does the selection.
    Effect::new(move |_| {
        if ui.message.with(Option::is_none) {
            selected_index.set(None);
        }
    });
    let on_selection_change = move |event: SelectionChangeEvent<MessageRow>| {
        let message = event
            .selected
            .then(|| event.row.with_untracked(|row| row.id));
        ui.message.set(message);
    };
    let scroll_container = NodeRef::<html::Div>::new();
    let select_row = move |index: usize| {
        let Some(id) = row_ids.with_value(|ids| ids.get(&index).copied()) else {
            return;
        };
        selected_index.set(Some(index));
        ui.message.set(Some(id));
        scroll_into_view(scroll_container, index);
    };
    navigate_with_keys(selected_index, select_row);
    view! {
        <div class="message-list" node_ref=scroll_container aria-label="Messages">
            <table class="messages">
                <TableContent
                    rows=MessagePages {
                        source,
                        row_ids,
                        first_page_empty,
                        open_message: ui.message,
                        selected_index,
                    }
                    scroll_container
                    selection=Selection::Single(selected_index)
                    on_selection_change
                    row_renderer=message_row
                />
            </table>
            <ListEmptyState source first_page_empty />
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
