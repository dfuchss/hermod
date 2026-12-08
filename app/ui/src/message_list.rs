//! The message list: a virtualised table (leptos-struct-table) that loads pages of the open
//! mailbox or of the search hits on demand.

use crate::api;
use crate::format;
use crate::state::{ListSource, Ui};
use hermod_protocol::MessageSummary;
use leptos::html;
use leptos::prelude::*;
use leptos_struct_table::{
    EventHandler, PaginatedTableDataProvider, Selection, SelectionChangeEvent, TableContent,
    TableRow,
};

/// One line of the list, with the texts already formatted.
#[derive(TableRow, Clone, Debug, PartialEq, Eq)]
pub(crate) struct MessageRow {
    #[table(skip)]
    pub id: i64,
    #[table(skip)]
    pub unread: bool,
    pub subject: String,
    pub from: String,
    pub date: String,
}

impl MessageRow {
    /// `date` is the formatted date (it needs the local time zone).
    pub(crate) fn new(summary: &MessageSummary, date: String) -> Self {
        Self {
            id: summary.id,
            unread: !summary.flags.iter().any(|flag| flag == "\\Seen"),
            subject: summary
                .subject
                .clone()
                .unwrap_or_else(|| "(no subject)".to_owned()),
            from: summary
                .from
                .as_deref()
                .map_or_else(String::new, format::sender_name),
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

/// Loads pages of what [`ListSource`] names; the table reloads whenever it changes.
struct MessagePages {
    source: Memo<Option<ListSource>>,
}

impl PaginatedTableDataProvider<MessageRow, usize> for MessagePages {
    const PAGE_ROW_COUNT: usize = PAGE_ROWS;

    async fn get_page(&self, page_index: usize) -> Result<Vec<MessageRow>, String> {
        let offset = page_index * PAGE_ROWS;
        let summaries = match self.source.get_untracked() {
            None => Vec::new(),
            Some(ListSource::Mailbox(mailbox)) => {
                api::list_messages(&mailbox.account, &mailbox.name, offset, PAGE_ROWS).await?
            }
            Some(ListSource::Search(query)) => api::search(&query, offset, PAGE_ROWS).await?,
        };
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

/// The `<tr>` of the default renderer, with `unread` for bold rows.
#[expect(
    clippy::too_many_arguments,
    reason = "the signature leptos-struct-table expects of a row renderer"
)]
fn message_row(
    class: Signal<String>,
    row: RwSignal<MessageRow>,
    index: usize,
    selected: Signal<bool>,
    on_select: EventHandler<web_sys::MouseEvent>,
    columns: RwSignal<Vec<usize>>,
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
    view! {
        <tr class=classes on:click=move |event| on_select.run(event)>
            {TableRow::render_row(row, index, columns)}
        </tr>
    }
}

#[component]
pub(crate) fn MessageList() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let source = Memo::new(move |_| crate::state::list_source(ui.mailbox.get(), &ui.query.get()));
    let selected_index = RwSignal::new(None::<usize>);
    // Another mailbox or query starts without a selection; a reload of the same list (after a
    // sync or a flag change) keeps it.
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
    });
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
    view! {
        <div class="message-list" node_ref=scroll_container>
            <table class="messages">
                <TableContent
                    rows=MessagePages { source }
                    scroll_container
                    selection=Selection::Single(selected_index)
                    on_selection_change
                    row_renderer=message_row
                />
            </table>
            <Show when=move || source.with(Option::is_none)>
                <p class="empty muted">"Pick a mailbox, or add an account."</p>
            </Show>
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
        }
    }

    #[test]
    fn rows_without_seen_are_unread() {
        let row = MessageRow::new(&summary(&[]), "12:00".to_owned());
        assert!(row.unread);
        assert_eq!(row.subject, "(no subject)");
        assert_eq!(row.from, "Alice");
        assert!(!MessageRow::new(&summary(&["\\Seen"]), String::new()).unread);
    }
}
