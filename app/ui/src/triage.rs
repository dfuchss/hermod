//! What the triage actions do, shared by the reader toolbar, the bulk bar, the row quick
//! actions and the keyboard: archive, junk, delete and move one or many messages as one action
//! (one Undo covers it), flag and mark them, then select the next message and confirm with a
//! toast that offers Undo for the hold window.

use crate::api;
use crate::roles::{self, Role};
use crate::selection::{Selection, next_after_removal};
use crate::state::{Dialog, ListData, ListSource, NoticeKind, Ui};
use crate::toasts::{NewToast, ToastAction};
use hermod_protocol::{MailboxSummary, MessageFilter, MessageSort, MessageSummary};
use leptos::prelude::*;
use std::collections::{HashMap, HashSet};

pub(crate) const SEEN: &str = "\\Seen";
pub(crate) const FLAGGED: &str = "\\Flagged";

/// An action that takes messages out of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Triage {
    Archive,
    Junk,
    /// Out of Junk, back to the Inbox.
    NotJunk,
    /// To Trash; in Trash, for good.
    Delete,
    /// To the mailbox with this id.
    Move(i64),
}

/// The messages the move dialog is open for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MoveRequest {
    pub ids: Vec<i64>,
    /// Their account, if known (a search may mix accounts).
    pub account: Option<String>,
    /// The mailbox they are in (by server name), left out of the choices.
    pub from: Option<String>,
}

/// "Archived", "Moved 3 messages to Junk": the confirmation of an action on `count` messages.
pub(crate) fn done_text(triage: Triage, count: usize, permanent: bool, to: &str) -> String {
    let what = if count == 1 {
        String::new()
    } else {
        format!(" {count} messages")
    };
    match triage {
        Triage::Archive => format!("Archived{what}"),
        Triage::Junk if count == 1 => "Marked as junk".to_owned(),
        Triage::Junk => format!("Marked{what} as junk"),
        Triage::Delete if permanent => format!("Deleted{what} for good"),
        Triage::Delete => format!("Moved{what} to Trash"),
        Triage::NotJunk => format!("Moved{what} to Inbox"),
        Triage::Move(_) => format!("Moved{what} to {to}"),
    }
}

/// "Flagged", "Marked 3 messages as unread": the confirmation of a flag change.
pub(crate) fn flag_text(flag: &str, set: bool, count: usize) -> String {
    let what = if count == 1 {
        String::new()
    } else {
        format!(" {count} messages")
    };
    match (flag, set) {
        (SEEN, true) => format!("Marked{what} as read"),
        (SEEN, false) => format!("Marked{what} as unread"),
        (FLAGGED, true) => format!("Flagged{what}"),
        (FLAGGED, false) if count == 1 => "Removed the flag".to_owned(),
        (FLAGGED, false) => format!("Removed the flag from{what}"),
        (_, true) => format!("Set {flag} on{what}"),
        (_, false) => format!("Cleared {flag} on{what}"),
    }
}

/// The account of the open mailbox, unless a search lists messages of any account.
pub(crate) fn open_account(ui: Ui) -> Option<String> {
    match crate::state::list_source(
        ui.mailbox.get_untracked(),
        &ui.query.get_untracked(),
        ui.search.get_untracked(),
    ) {
        Some(ListSource::Mailbox(mailbox)) => Some(mailbox.account),
        _ => None,
    }
}

/// Where messages of the list are, as far as the list tells: nothing of search hits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Place {
    /// Their account; None in a search, or of several.
    pub account: Option<String>,
    /// Their mailbox (by server name); None in a search, or of several.
    pub mailbox: Option<String>,
    /// All unread lists them, and they are in several accounts: no folder takes them all.
    pub mixed: bool,
}

/// Why messages of several accounts cannot be moved together.
pub(crate) const MIXED_ACCOUNTS: &str =
    "These messages are in several accounts: move those of one account at a time";

/// Where the listed messages `ids` are: in the open mailbox, or in All unread by their rows.
/// Read in a reactive context, it tracks the list.
pub(crate) fn place_of(ui: Ui, ids: &[i64]) -> Place {
    if !ui.query.with(|query| query.trim().is_empty()) {
        return Place::default();
    }
    if let Some(open) = ui.mailbox.get() {
        return Place {
            account: Some(open.account),
            mailbox: Some(open.name),
            mixed: false,
        };
    }
    if !ui.all_unread().is_open() {
        return Place::default();
    }
    ui.list().with(|ListData { rows, .. }| {
        ui.mailboxes
            .with(|all| place_of_rows(rows, &all.values().flatten().collect::<Vec<_>>(), ids))
    })
}

/// [`place_of`] in All unread. A row that is not loaded may be of any account that takes part.
fn place_of_rows(
    rows: &HashMap<i64, MessageSummary>,
    mailboxes: &[&MailboxSummary],
    ids: &[i64],
) -> Place {
    let mut found: Vec<&MailboxSummary> = Vec::new();
    let mut unknown = false;
    for id in ids {
        let mailbox = rows
            .get(id)
            .and_then(|summary| summary.mailbox)
            .and_then(|mailbox| mailboxes.iter().find(|known| known.id == mailbox));
        match mailbox {
            Some(mailbox) if found.iter().any(|known| known.id == mailbox.id) => {}
            Some(mailbox) => found.push(mailbox),
            None => unknown = true,
        }
    }
    if unknown {
        found.extend(mailboxes.iter().filter(|known| known.in_all_unread));
    }
    let Some(first) = found.first() else {
        return Place::default();
    };
    let one_account = found.iter().all(|mailbox| mailbox.account == first.account);
    let one_mailbox = found.iter().all(|mailbox| mailbox.id == first.id);
    Place {
        account: one_account.then(|| first.account.clone()),
        mailbox: one_mailbox.then(|| first.name.clone()),
        mixed: !one_account,
    }
}

/// Whether a role's mailbox can take mail from `current` (a mailbox name) of `account`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Availability {
    Ready,
    /// The account has no such mailbox.
    Missing,
    /// The mail is in it already.
    Here,
}

/// Whether mail of `account` in the mailbox `current` can go to `role` (always Ready without
/// an account: the engine decides per message).
pub(crate) fn availability(
    ui: Ui,
    account: Option<&str>,
    current: Option<&str>,
    role: Role,
) -> Availability {
    let Some(account) = account else {
        return Availability::Ready;
    };
    ui.mailboxes.with(|all| {
        let mailboxes = all.get(account).map_or(&[][..], Vec::as_slice);
        match roles::find(mailboxes, role) {
            None => Availability::Missing,
            Some(found) if current == Some(found.name.as_str()) => Availability::Here,
            Some(_) => Availability::Ready,
        }
    })
}

/// The id of the account's mailbox with `role`.
fn role_mailbox(ui: Ui, account: &str, role: Role) -> Option<i64> {
    ui.mailboxes.with_untracked(|all| {
        all.get(account)
            .and_then(|mailboxes| roles::find(mailboxes, role))
            .map(|mailbox| mailbox.id)
    })
}

/// How a delete ends, as the engine's delete plan says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DeleteOutcome {
    /// Every message is deleted for good (none goes to Trash).
    pub permanent: bool,
    /// Undo can bring all of them back.
    pub undoable: bool,
}

impl DeleteOutcome {
    /// Of `count` messages, `for_good` are deleted for good, `irreversible` of them beyond
    /// undo: then the user is asked first.
    pub(crate) fn of_plan(count: usize, for_good: usize, irreversible: usize) -> Self {
        Self {
            permanent: for_good > 0 && for_good == count,
            undoable: irreversible == 0,
        }
    }

    /// What anything but a delete does: a move that can be undone.
    const MOVE: Self = Self {
        permanent: false,
        undoable: true,
    };
}

/// The selected messages in list order, or `fallback` (the reader's message) without a
/// selection.
pub(crate) fn selected_or(ui: Ui, fallback: Option<i64>) -> Vec<i64> {
    let ids = ui.list().with_untracked(|ListData { order, .. }| {
        ui.selection()
            .with_untracked(|selection| selection.in_order(order))
    });
    if ids.is_empty() {
        fallback.into_iter().collect()
    } else {
        ids
    }
}

/// Runs `triage` on `ids`; a delete asks the engine first what it would do and asks the user
/// before deleting for good without a way back (a search may list mail of any Trash).
pub(crate) fn request(ui: Ui, triage: Triage, ids: Vec<i64>) {
    if ids.is_empty() {
        return;
    }
    if triage != Triage::Delete {
        run(ui, triage, ids, DeleteOutcome::MOVE);
        return;
    }
    leptos::task::spawn_local(async move {
        let Some((for_good, irreversible)) = ui.report(api::delete_plan(&ids).await) else {
            return;
        };
        let outcome = DeleteOutcome::of_plan(ids.len(), for_good, irreversible);
        if outcome.undoable {
            run(ui, Triage::Delete, ids, outcome);
        } else {
            ui.dialog().set(Some(Dialog::ConfirmDelete(ids, outcome)));
        }
    });
}

/// Opens the move dialog for `ids`.
pub(crate) fn request_move(ui: Ui, ids: Vec<i64>, account: Option<String>, from: Option<String>) {
    if !ids.is_empty() {
        ui.dialog()
            .set(Some(Dialog::Move(MoveRequest { ids, account, from })));
    }
}

/// Runs `triage` on `ids` now; `outcome` says how a delete ends.
pub(crate) fn run(ui: Ui, triage: Triage, ids: Vec<i64>, outcome: DeleteOutcome) {
    let DeleteOutcome {
        permanent,
        undoable,
    } = outcome;
    let destination = match triage {
        Triage::Move(mailbox) => Some(mailbox),
        Triage::NotJunk => {
            open_account(ui).and_then(|account| role_mailbox(ui, &account, Role::Inbox))
        }
        _ => None,
    };
    let to = destination.map_or_default(|mailbox| mailbox_label(ui, mailbox));
    let text = done_text(triage, ids.len(), permanent, &to);
    leptos::task::spawn_local(async move {
        let result = match (triage, destination) {
            (Triage::Archive, _) => api::archive_messages(&ids).await,
            (Triage::Junk, _) => api::junk_messages(&ids).await,
            (Triage::Delete, _) => api::delete_messages(&ids).await,
            (Triage::Move(_) | Triage::NotJunk, Some(mailbox)) => {
                api::move_messages(&ids, mailbox).await
            }
            (Triage::Move(_) | Triage::NotJunk, None) => {
                Err("account has no INBOX mailbox".to_owned())
            }
        };
        match result {
            // A message window closes; the main window confirms it.
            Ok(action) if crate::message_window::is_message_window() => {
                crate::message_window::removed(
                    ui,
                    hermod_protocol::WindowAction {
                        text,
                        action,
                        ids,
                        undoable,
                    },
                );
            }
            Ok(action) => removed(
                ui,
                &ids,
                action,
                NewToast::new(NoticeKind::Success, text),
                undoable,
            ),
            Err(error) => ui.error(&error),
        }
    });
}

/// The name a mailbox is shown by.
fn mailbox_label(ui: Ui, id: i64) -> String {
    ui.mailboxes.with_untracked(|all| {
        all.values()
            .flatten()
            .find(|mailbox| mailbox.id == id)
            .map_or_default(|mailbox| {
                if mailbox.name.eq_ignore_ascii_case("INBOX") {
                    "Inbox".to_owned()
                } else {
                    crate::tree::leaf_name(mailbox)
                }
            })
    })
}

/// The messages left the list: the next one is selected, the toast offers Undo for the hold
/// window, and the list and the counts load again.
fn removed(ui: Ui, ids: &[i64], action: i64, toast: NewToast, undoable: bool) {
    let focus = ui.selection().with_untracked(Selection::focus);
    let next = ui
        .list()
        .with_untracked(|ListData { order, .. }| next_after_removal(order, ids, focus));
    let gone: HashSet<i64> = ids.iter().copied().collect();
    ui.list()
        .update(|ListData { order, .. }| order.retain(|id| !gone.contains(id)));
    ui.selection()
        .set(next.map_or_else(Selection::default, Selection::single));
    confirm(ui, ids.to_vec(), action, toast, undoable);
    changed(ui);
}

/// Shows `toast`, offering Undo for the hold window if the action can be undone; `ids` are
/// selected again by it.
fn confirm(ui: Ui, ids: Vec<i64>, action: i64, toast: NewToast, undoable: bool) {
    let window = ui.backend().with_untracked(|backend| backend.undo_window);
    if undoable && !window.is_zero() {
        let undo = ToastAction::Undo { action, ids };
        ui.toast_for(toast.with_action(undo), window);
    } else {
        ui.toast(toast);
    }
}

/// Moves every message of the Junk folder `junk` to the folder `trash` of its account, also
/// those the list has not loaded or filters out, as one action. A move, not a delete: that
/// would delete for good if the Trash folder were gone meanwhile.
pub(crate) fn clear_junk(ui: Ui, junk: MailboxSummary, trash: i64) {
    leptos::task::spawn_local(async move {
        let all = api::list_message_ids(
            junk.id,
            MessageSort::default(),
            MessageFilter::default(),
            &[],
        );
        let Some(ids) = ui.report(all.await) else {
            return;
        };
        if ids.is_empty() {
            ui.changed_locally(junk.account);
            return;
        }
        let Some(action) = ui.report(api::move_messages(&ids, trash).await) else {
            return;
        };
        let text = done_text(Triage::Delete, ids.len(), false, "");
        let toast = NewToast::new(NoticeKind::Success, text);
        if is_listed(ui, junk.id) {
            removed(ui, &ids, action, toast, true);
        } else {
            // Another list is open: its selection stays, also after Undo.
            confirm(ui, Vec::new(), action, toast, true);
            ui.changed_locally(junk.account);
        }
    });
}

/// Whether the list shows the folder with this id (and not a search).
pub(crate) fn is_listed(ui: Ui, mailbox: i64) -> bool {
    ui.query.with_untracked(|query| query.trim().is_empty())
        && ui
            .mailbox
            .with_untracked(|open| open.as_ref().is_some_and(|open| open.id == mailbox))
}

/// Loads the mailboxes, the list and the pending count again after a local change (a
/// message window has none of them: the backend tells the main window).
fn changed(ui: Ui) {
    if crate::message_window::is_message_window() {
        return;
    }
    match open_account(ui) {
        Some(account) => ui.changed_locally(account),
        None => ui.changed_anywhere(),
    }
}

/// Whether every one of `ids` (that the list has loaded) has `flag`.
pub(crate) fn all_have(ui: Ui, ids: &[i64], flag: &str) -> bool {
    ui.list().with_untracked(|ListData { rows, .. }| {
        ids.iter().all(|id| {
            rows.get(id)
                .is_none_or(|summary| summary.flags.iter().any(|known| known == flag))
        })
    })
}

/// Sets or clears `flag` on the rows the list shows.
fn patch_rows(ui: Ui, ids: &[i64], flag: &str, set: bool) {
    ui.list().update(|ListData { rows, .. }| {
        for id in ids {
            if let Some(summary) = rows.get_mut(id) {
                summary.flags.retain(|known| known != flag);
                if set {
                    summary.flags.push(flag.to_owned());
                }
            }
        }
    });
}

/// The messages of `ids` a change of a flag to `set` really changes, given which had it
/// `before`: what Undo sets back. One whose state is not known counts as changed.
fn changed_ids(ids: &[i64], before: &HashMap<i64, bool>, set: bool) -> Vec<i64> {
    ids.iter()
        .copied()
        .filter(|id| before.get(id) != Some(&set))
        .collect()
}

/// Whether each of those of `ids` that `before` lacks (rows the list has not loaded) has
/// `flag`, asked of the store. Without an answer they stay unknown.
async fn load_flags(ids: &[i64], before: &HashMap<i64, bool>, flag: &str) -> HashMap<i64, bool> {
    let missing: Vec<i64> = ids
        .iter()
        .copied()
        .filter(|id| !before.contains_key(id))
        .collect();
    if missing.is_empty() {
        return HashMap::new();
    }
    api::list_message_summaries(&missing)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|summary| (summary.id, summary.flags.iter().any(|known| known == flag)))
        .collect()
}

/// Sets or clears `flag` on `ids` at once; with `feedback`, a toast confirms it and offers to
/// set it back where it changed. Returns at once; the list shows the change before the store has
/// it.
pub(crate) fn set_flag(ui: Ui, ids: Vec<i64>, flag: &'static str, set: bool, feedback: bool) {
    if ids.is_empty() {
        return;
    }
    let before: HashMap<i64, bool> = ui.list().with_untracked(|ListData { rows, .. }| {
        ids.iter()
            .filter_map(|id| {
                rows.get(id)
                    .map(|summary| (*id, summary.flags.iter().any(|known| known == flag)))
            })
            .collect()
    });
    patch_rows(ui, &ids, flag, set);
    leptos::task::spawn_local(async move {
        // Asked before the change: afterwards the store no longer knows.
        let mut known = before.clone();
        if feedback {
            known.extend(load_flags(&ids, &before, flag).await);
        }
        match api::set_flags(&ids, flag, set).await {
            Ok(_) => {
                if feedback {
                    let text = flag_text(flag, set, ids.len());
                    let mut toast = NewToast::new(NoticeKind::Success, text);
                    let changed = changed_ids(&ids, &known, set);
                    if !changed.is_empty() {
                        toast = toast.with_action(ToastAction::UndoFlag {
                            ids: changed,
                            flag,
                            set: !set,
                        });
                    }
                    ui.toast(toast);
                }
                changed(ui);
            }
            Err(error) => {
                for (id, had) in before {
                    patch_rows(ui, &[id], flag, had);
                }
                ui.error(&error);
            }
        }
    });
}

/// `s`: flags the messages, or removes the flag if all have it.
pub(crate) fn toggle_flag(ui: Ui, ids: Vec<i64>) {
    let set = !all_have(ui, &ids, FLAGGED);
    set_flag(ui, ids, FLAGGED, set, true);
}

/// `u`: marks the messages unread, or read if all are unread.
pub(crate) fn toggle_read(ui: Ui, ids: Vec<i64>) {
    let all_unread = ui.list().with_untracked(|ListData { rows, .. }| {
        ids.iter().all(|id| {
            rows.get(id)
                .is_some_and(|summary| !summary.flags.iter().any(|known| known == SEEN))
        })
    });
    set_flag(ui, ids, SEEN, all_unread, true);
}

/// Queued mail: a toast offers to take it back for the hold window.
pub(crate) fn sent(ui: Ui, action: i64) {
    let window = ui.backend().with_untracked(|backend| backend.undo_window);
    let toast = NewToast::new(NoticeKind::Success, "Message queued for sending");
    if window.is_zero() {
        ui.toast(toast);
    } else {
        ui.toast_for(toast.with_action(ToastAction::UndoSend { action }), window);
    }
    leptos::task::spawn_local(ui.load_pending());
}

/// Does what a toast's button says.
pub(crate) fn run_toast_action(ui: Ui, action: ToastAction) {
    match action {
        ToastAction::Undo { action, ids } => leptos::task::spawn_local(async move {
            if ui.report(api::undo_action(action).await).is_some() {
                if !ids.is_empty() {
                    let mut selection = Selection::default();
                    for id in &ids {
                        selection.toggle(*id);
                    }
                    ui.selection().set(selection);
                }
                ui.notify(NoticeKind::Info, "Undone");
                ui.changed_anywhere();
            }
        }),
        ToastAction::UndoSend { action } => leptos::task::spawn_local(async move {
            if let Some(open) = ui.report(api::undo_send(action).await) {
                if ui
                    .report(crate::compose_api::open_compose(&open).await)
                    .is_some()
                {
                    ui.notify(NoticeKind::Info, "Not sent: the message is open again");
                }
                ui.load_pending().await;
            }
        }),
        ToastAction::UndoFlag { ids, flag, set } => set_flag(ui, ids, flag, set, false),
        ToastAction::Reconnect => leptos::task::spawn_local(async move {
            ui.report(api::sync_now().await);
        }),
        ToastAction::EnterPassword(account) => ui.request_password(account),
        ToastAction::UseAddress { account, target } => ui.request_redirect(account, target),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delete_asks_first_only_when_some_mail_is_gone_for_good() {
        let to_trash = DeleteOutcome::of_plan(3, 0, 0);
        assert!(!to_trash.permanent && to_trash.undoable);
        let held = DeleteOutcome::of_plan(2, 2, 0);
        assert!(held.permanent && held.undoable);
        // A search hit in a POP3 Trash among others: asked, and worded as a move.
        let mixed = DeleteOutcome::of_plan(3, 1, 1);
        assert!(!mixed.permanent && !mixed.undoable);
    }

    #[test]
    fn undoing_a_flag_leaves_messages_that_already_had_the_state() {
        let before = HashMap::from([(1, true), (2, false), (3, true)]);
        assert_eq!(changed_ids(&[1, 2, 3], &before, true), [2]);
        assert_eq!(changed_ids(&[1, 2, 3], &before, false), [1, 3]);
        // Nothing changed: nothing to undo.
        assert_eq!(changed_ids(&[1, 3], &before, true), [] as [i64; 0]);
        // Unknown before: it may have changed.
        assert_eq!(changed_ids(&[1, 4], &before, true), [4]);
    }

    #[test]
    fn confirmations_name_the_action_and_the_count() {
        assert_eq!(done_text(Triage::Archive, 1, false, ""), "Archived");
        assert_eq!(
            done_text(Triage::Archive, 3, false, ""),
            "Archived 3 messages"
        );
        assert_eq!(done_text(Triage::Junk, 1, false, ""), "Marked as junk");
        assert_eq!(
            done_text(Triage::Delete, 2, false, ""),
            "Moved 2 messages to Trash"
        );
        assert_eq!(done_text(Triage::Delete, 1, true, ""), "Deleted for good");
        assert_eq!(
            done_text(Triage::Move(4), 1, false, "Receipts"),
            "Moved to Receipts"
        );
        assert_eq!(
            done_text(Triage::NotJunk, 2, false, ""),
            "Moved 2 messages to Inbox"
        );
        assert_eq!(flag_text(SEEN, false, 1), "Marked as unread");
        assert_eq!(flag_text(FLAGGED, true, 4), "Flagged 4 messages");
        assert_eq!(
            flag_text(FLAGGED, false, 2),
            "Removed the flag from 2 messages"
        );
    }
}
