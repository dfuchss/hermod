//! Dragging messages from the list onto a folder in the sidebar, with HTML5 drag and drop. The
//! webviews' own file drop handler is off for this (the backend's window guard): it took every
//! drag on Windows and macOS, so a drop never reached the page. Files dropped from elsewhere
//! are refused in every window instead of opening them.

use crate::state::{NoticeKind, Ui};
use crate::triage::{self, Triage};
use leptos::prelude::*;
use std::cell::RefCell;
use std::time::Duration;
use web_sys::DragEvent;

/// The data type of a message drag: the ids, comma-separated. Its text/plain twin names them.
const MESSAGES_TYPE: &str = "application/x-hermod-messages";

/// The page's class while messages are dragged (the folders' contents let the pointer through,
/// so moving over a folder's label is no leaving of the folder).
const DRAGGING_CLASS: &str = "dragging-messages";

/// The messages being dragged, and where they come from (nothing of search hits: the move
/// checks each message).
struct Dragged {
    ids: Vec<i64>,
    from: triage::Place,
}

thread_local! {
    static DRAGGED: RefCell<Option<Dragged>> = const { RefCell::new(None) };
}

/// The folder (mailbox id) the messages are over now, highlighted in the sidebar.
#[derive(Clone, Copy)]
pub(crate) struct DropTarget(RwSignal<Option<i64>>);

impl DropTarget {
    /// Provides the drop target of the main window and ends a drag wherever it ends.
    pub(crate) fn provide() {
        let target = Self(RwSignal::new(None));
        provide_context(target);
        let _ = window_event_listener(leptos::ev::dragend, move |_| {
            end(target);
        });
        let _ = window_event_listener(leptos::ev::drop, move |_| {
            end(target);
        });
        // A drag that lost its row (scrolled out of the list) ends without a dragend there:
        // the next press starts afresh.
        let _ = window_event_listener(leptos::ev::pointerdown, move |_| {
            end(target);
        });
    }

    /// Whether the messages are over the folder `mailbox`.
    pub(crate) fn is(self, mailbox: i64) -> bool {
        self.0.get() == Some(mailbox)
    }
}

/// Refuses files dragged into this window: none of its places takes them, and the webview
/// would open them.
pub(crate) fn refuse_files() {
    let _ = window_event_listener(leptos::ev::dragover, |event| {
        if carries_files(&event) {
            event.prevent_default();
            if let Some(transfer) = event.data_transfer() {
                transfer.set_drop_effect("none");
            }
        }
    });
    let _ = window_event_listener(leptos::ev::drop, |event| {
        if carries_files(&event) {
            event.prevent_default();
        }
    });
}

fn carries_files(event: &DragEvent) -> bool {
    event.data_transfer().is_some_and(|transfer| {
        transfer
            .types()
            .iter()
            .any(|kind| kind.as_string().is_some_and(|kind| kind == "Files"))
    })
}

/// Starts dragging the message `id` (titled `subject`), with the rest of the selection if it is
/// selected. Messages of several accounts (in All unread) cannot be dragged: no folder takes
/// them all.
pub(crate) fn start(ui: Ui, id: i64, subject: String, event: &DragEvent) {
    let ids = ui.selection().with_untracked(|selection| {
        if selection.contains(id) {
            ui.list()
                .with_untracked(|list| selection.in_order(&list.order))
        } else {
            vec![id]
        }
    });
    let from = untrack(|| triage::place_of(ui, &ids));
    if from.mixed {
        event.prevent_default();
        ui.notify(NoticeKind::Info, format!("{}.", triage::MIXED_ACCOUNTS));
        return;
    }
    let label = drag_label(ids.len(), &subject);
    if let Some(transfer) = event.data_transfer() {
        let joined = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        // WebKit starts no drag without data.
        let _ = transfer.set_data(MESSAGES_TYPE, &joined);
        let _ = transfer.set_data("text/plain", &label);
        transfer.set_effect_allowed("move");
        set_badge(&transfer, &label, event);
    }
    DRAGGED.with(|dragged| {
        *dragged.borrow_mut() = Some(Dragged { ids, from });
    });
    set_page_class(true);
}

/// What the drag shows: the subject of one message, the count of several.
fn drag_label(count: usize, subject: &str) -> String {
    match count {
        1 if subject.is_empty() => "1 message".to_owned(),
        1 => subject.to_owned(),
        count => format!("{count} messages"),
    }
}

/// Shows `label` as a badge at the pointer instead of a picture of the row: the badge is in
/// the page only while the browser takes its picture.
fn set_badge(transfer: &web_sys::DataTransfer, label: &str, event: &DragEvent) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let (Ok(badge), Some(body)) = (document.create_element("div"), document.body()) else {
        return;
    };
    badge.set_class_name("drag-badge");
    badge.set_text_content(Some(label));
    let _ = badge.set_attribute(
        "style",
        &format!("left: {}px; top: {}px", event.client_x(), event.client_y()),
    );
    if body.append_child(&badge).is_err() {
        return;
    }
    transfer.set_drag_image(&badge, -12, -12);
    set_timeout(move || badge.remove(), Duration::ZERO);
}

fn set_page_class(on: bool) {
    let Some(body) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.body())
    else {
        return;
    };
    let classes = body.class_list();
    let _ = if on {
        classes.add_1(DRAGGING_CLASS)
    } else {
        classes.remove_1(DRAGGING_CLASS)
    };
}

/// Ends the drag (dropped, cancelled, or lost): the messages that were dragged.
fn end(target: DropTarget) -> Option<Vec<i64>> {
    let dragged = DRAGGED.with(|dragged| dragged.borrow_mut().take());
    if dragged.is_some() {
        set_page_class(false);
    }
    if target.0.get_untracked().is_some() {
        target.0.set(None);
    }
    dragged.map(|dragged| dragged.ids)
}

/// Whether messages from `from` can move to the folder `name` of `account`: not from there,
/// nor from another account.
fn can_take(from: &triage::Place, account: &str, name: &str) -> bool {
    from.account.as_deref().is_none_or(|from| from == account)
        && from.mailbox.as_deref() != Some(name)
}

/// Messages dragged over the folder `mailbox` (`name` of `account`): takes the drop if they can
/// move there, else the pointer says they cannot.
pub(crate) fn over(event: &DragEvent, target: DropTarget, mailbox: i64, account: &str, name: &str) {
    let movable = !carries_files(event)
        && DRAGGED.with(|dragged| {
            dragged
                .borrow()
                .as_ref()
                .is_some_and(|dragged| can_take(&dragged.from, account, name))
        });
    if !movable {
        // Another account's folder, the folder itself, or no messages: not a drop target.
        if target.0.get_untracked() == Some(mailbox) {
            target.0.set(None);
        }
        return;
    }
    event.prevent_default();
    if let Some(transfer) = event.data_transfer() {
        transfer.set_drop_effect("move");
    }
    if target.0.get_untracked() != Some(mailbox) {
        target.0.set(Some(mailbox));
    }
}

/// The drag left the folder `mailbox`.
pub(crate) fn leave(target: DropTarget, mailbox: i64) {
    if target.0.get_untracked() == Some(mailbox) {
        target.0.set(None);
    }
}

/// The messages were dropped on the folder `mailbox`: they move there (with Undo).
pub(crate) fn drop_on(ui: Ui, event: &DragEvent, target: DropTarget, mailbox: i64) {
    event.prevent_default();
    if let Some(ids) = end(target) {
        triage::request(ui, Triage::Move(mailbox), ids);
    }
}

#[cfg(test)]
mod tests {
    use super::{can_take, drag_label};
    use crate::triage::Place;

    #[test]
    fn a_folder_takes_mail_of_its_account_from_other_folders() {
        let from = |account: Option<&str>, mailbox: Option<&str>| Place {
            account: account.map(str::to_owned),
            mailbox: mailbox.map(str::to_owned),
            mixed: false,
        };
        let inbox = from(Some("work"), Some("INBOX"));
        assert!(can_take(&inbox, "work", "Archive"));
        assert!(!can_take(&inbox, "work", "INBOX"));
        assert!(!can_take(&inbox, "club", "INBOX"));
        // Of several folders of one account (All unread), or a search.
        assert!(can_take(&from(Some("work"), None), "work", "INBOX"));
        assert!(!can_take(&from(Some("work"), None), "club", "INBOX"));
        assert!(can_take(&Place::default(), "club", "INBOX"));
    }

    #[test]
    fn a_drag_names_one_message_and_counts_several() {
        assert_eq!(drag_label(1, "Lunch on Friday"), "Lunch on Friday");
        assert_eq!(drag_label(1, ""), "1 message");
        assert_eq!(drag_label(3, "Lunch on Friday"), "3 messages");
    }
}
