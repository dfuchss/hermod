//! Message windows: a message opened by itself (a double-click in the list), beside the main
//! window. One window per message: opening it again brings that window forward. A draft opens
//! in a compose window instead.
//!
//! A message window runs the same UI as the main window, under its own capability
//! (`capabilities/message.json`): reading the message and its parts, answering it and the
//! triage commands, nothing else. Like a compose page it hears nothing through events (a page
//! listening to any target would get the events sent to every window); what it is told, that
//! its message changed flags or is gone, goes through the channel it hands over in
//! [`message_window_start`].
//!
//! Every change to mail, made in any window or by a sync, has the open windows checked
//! ([`refresh`]): a message no longer listed where its window opened it (moved, deleted,
//! expunged) is gone, and the window says so. A change made in a message window is told to the
//! main window (`mail-changed`), whose list loads again.

#![expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects windows and `State` and deserializes arguments by value"
)]

use crate::events::MAIN_WINDOW;
use crate::mail::CommandResult;
use crate::state::AppState;
use hermod_engine::{MailboxId, MessageId, MessagePlace};
use hermod_protocol::{ComposeOpen, MessageWindowNotice, WindowAction, event};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindow, WindowEvent};

/// Labels of message windows start with this; `capabilities/message.json` matches it.
pub(crate) const LABEL_PREFIX: &str = "message-";

/// At most this many message windows are open at once.
const MAX_WINDOWS: usize = 20;

/// The open message windows and how to reach their pages.
#[derive(Default)]
pub(crate) struct MessageWindows {
    registry: Mutex<Registry>,
    /// Each started page's channel (from [`message_window_start`]).
    pages: Mutex<HashMap<String, Channel<MessageWindowNotice>>>,
}

#[derive(Debug, Default)]
struct Registry {
    next: u64,
    open: HashMap<String, Opened>,
}

/// What a window shows, as it was last told.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Opened {
    message: i64,
    /// Where the message was listed when the window opened.
    mailbox: MailboxId,
    flags: Vec<String>,
    /// Told that the message is gone; nothing more is told.
    gone: bool,
}

/// Where a message is to be read.
#[derive(Debug, PartialEq, Eq)]
enum Placement {
    /// In a new window with this label.
    New(String),
    /// The message is open in this window already.
    Open(String),
    /// [`MAX_WINDOWS`] are open: none is opened.
    Full,
}

impl Registry {
    fn place(&mut self, message: i64, place: &MessagePlace) -> Placement {
        if let Some(label) = self.window_of(message) {
            return Placement::Open(label);
        }
        if self.open.len() >= MAX_WINDOWS {
            return Placement::Full;
        }
        self.next += 1;
        let label = format!("{LABEL_PREFIX}{}", self.next);
        self.open.insert(
            label.clone(),
            Opened {
                message,
                mailbox: place.mailbox,
                flags: sorted(place.flags.clone()),
                gone: false,
            },
        );
        Placement::New(label)
    }

    /// The window that shows `message` (and still has it).
    fn window_of(&self, message: i64) -> Option<String> {
        self.open
            .iter()
            .find(|(_, opened)| opened.message == message && !opened.gone)
            .map(|(label, _)| label.clone())
    }

    /// What window `label` is to be told now that its message is at `place` (None: gone);
    /// None if nothing changed for it.
    fn notice(&mut self, label: &str, place: Option<&MessagePlace>) -> Option<MessageWindowNotice> {
        let opened = self.open.get_mut(label)?;
        if opened.gone {
            return None;
        }
        match place {
            Some(place) if place.mailbox == opened.mailbox => {
                let flags = sorted(place.flags.clone());
                (flags != opened.flags).then(|| {
                    opened.flags.clone_from(&flags);
                    MessageWindowNotice::Flags(flags)
                })
            }
            _ => {
                opened.gone = true;
                Some(MessageWindowNotice::Gone)
            }
        }
    }

    /// The windows and their messages, to check.
    fn shown(&self) -> Vec<(String, i64)> {
        self.open
            .iter()
            .filter(|(_, opened)| !opened.gone)
            .map(|(label, opened)| (label.clone(), opened.message))
            .collect()
    }
}

fn sorted(mut flags: Vec<String>) -> Vec<String> {
    flags.sort();
    flags.dedup();
    flags
}

impl MessageWindows {
    fn with<T>(&self, action: impl FnOnce(&mut Registry) -> T) -> T {
        action(&mut self.registry.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn with_pages<T>(
        &self,
        action: impl FnOnce(&mut HashMap<String, Channel<MessageWindowNotice>>) -> T,
    ) -> T {
        action(&mut self.pages.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Opens message `id` in a window of its own, or brings forward the window that shows it; a
/// draft (a message in Drafts) opens in a compose window instead.
#[tauri::command]
pub(crate) async fn open_message_window(
    app: AppHandle,
    state: State<'_, AppState>,
    windows: State<'_, MessageWindows>,
    id: i64,
) -> CommandResult<()> {
    let message = MessageId(id);
    let draft = state
        .engine
        .draft_of_message(message)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(owner) = draft {
        let open = owner.map_or(ComposeOpen::OnServer(id), ComposeOpen::Saved);
        return crate::compose::open(&app, open);
    }
    let place = state
        .engine
        .message_place(message)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("the message is no longer there")?;
    match windows.with(|registry| registry.place(id, &place)) {
        Placement::Open(label) => {
            if let Some(window) = app.get_webview_window(&label) {
                // Not worth an error: the message is open, only not in front.
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            Ok(())
        }
        Placement::Full => Err(format!(
            "{MAX_WINDOWS} messages are open in windows already: close one first"
        )),
        Placement::New(label) => build(&app, &label).map_err(|error| {
            windows.with(|registry| registry.open.remove(&label));
            format!("the message window did not open: {error}")
        }),
    }
}

fn build(app: &AppHandle, label: &str) -> Result<(), Box<dyn std::error::Error>> {
    let url = crate::window::page(WebviewUrl::App("index.html".into()));
    let builder = tauri::WebviewWindowBuilder::new(app, label, url)
        .visible(crate::window::shown())
        .title("Message")
        .inner_size(860.0, 760.0)
        .min_inner_size(480.0, 360.0);
    let window = crate::window::guarded(app, builder)?.build()?;
    let handle = app.clone();
    let label = label.to_owned();
    window.on_window_event(move |window_event| {
        if let WindowEvent::Destroyed = window_event {
            let windows = handle.state::<MessageWindows>();
            windows.with_pages(|pages| pages.remove(&label));
            windows.with(|registry| registry.open.remove(&label));
        }
    });
    Ok(())
}

/// The message the calling window shows. `notices` is how the page hears that its message
/// changed flags or is gone (a reload hands over a new one).
#[tauri::command]
pub(crate) fn message_window_start(
    window: WebviewWindow,
    windows: State<'_, MessageWindows>,
    notices: Channel<MessageWindowNotice>,
) -> CommandResult<i64> {
    let label = window.label().to_owned();
    let message = windows
        .with(|registry| registry.open.get(&label).map(|opened| opened.message))
        .ok_or("this window has no message")?;
    windows.with_pages(|pages| pages.insert(label, notices));
    Ok(message)
}

/// Shows the subject as the title of the calling window.
#[tauri::command]
pub(crate) fn message_window_title(window: WebviewWindow, title: String) -> CommandResult<()> {
    let title = title.trim();
    let title = if title.is_empty() {
        "(no subject)"
    } else {
        title
    };
    window.set_title(title).map_err(|error| error.to_string())
}

/// Closes the calling message window; `done`, the move or delete it made, is confirmed in the
/// main window (with Undo).
#[tauri::command]
pub(crate) fn close_message_window(
    app: AppHandle,
    window: WebviewWindow,
    done: Option<WindowAction>,
) -> CommandResult<()> {
    if !window.label().starts_with(LABEL_PREFIX) {
        return Err("not a message window".to_owned());
    }
    if let Some(done) = done {
        let _ = app.emit_to(MAIN_WINDOW, event::WINDOW_ACTION, done);
    }
    window.destroy().map_err(|error| error.to_string())
}

/// Closes every message window (the mail data moves: the store goes away under them).
pub(crate) fn close_all(app: &AppHandle) {
    for (label, window) in app.webview_windows() {
        if label.starts_with(LABEL_PREFIX) {
            let _ = window.destroy();
        }
    }
}

/// Mail changed by a command of window `caller`: the message windows are checked, and the main
/// window hears of a change made elsewhere.
pub(crate) fn changed(app: &AppHandle, caller: &str) {
    if caller != MAIN_WINDOW {
        let _ = app.emit_to(MAIN_WINDOW, event::MAIL_CHANGED, ());
    }
    refresh_later(app);
}

/// Checks the message windows in the background ([`refresh`]).
pub(crate) fn refresh_later(app: &AppHandle) {
    let open = app
        .try_state::<MessageWindows>()
        .is_some_and(|windows| windows.with(|registry| !registry.open.is_empty()));
    if open {
        tauri::async_runtime::spawn(refresh(app.clone()));
    }
}

/// Tells every message window whose message changed: its new flags, or that it is gone.
pub(crate) async fn refresh(app: AppHandle) {
    let (Some(windows), Some(state)) = (
        app.try_state::<MessageWindows>(),
        app.try_state::<AppState>(),
    ) else {
        return;
    };
    for (label, message) in windows.with(|registry| registry.shown()) {
        let Ok(place) = state.engine.message_place(MessageId(message)).await else {
            // The store could not be read: nothing known, nothing told.
            continue;
        };
        let Some(notice) = windows.with(|registry| registry.notice(&label, place.as_ref())) else {
            continue;
        };
        let page = windows.with_pages(|pages| pages.get(&label).cloned());
        if let Some(page) = page {
            let _ = page.send(notice);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_engine::AccountId;

    fn at(mailbox: i64, flags: &[&str]) -> MessagePlace {
        MessagePlace {
            account: AccountId::new("work").unwrap(),
            mailbox: MailboxId(mailbox),
            flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
        }
    }

    /// A message is read in one window: opening it again brings that one forward.
    #[test]
    fn a_message_opens_in_one_window_only() {
        let mut registry = Registry::default();
        assert_eq!(
            registry.place(7, &at(1, &[])),
            Placement::New("message-1".to_owned())
        );
        assert_eq!(
            registry.place(7, &at(1, &[])),
            Placement::Open("message-1".to_owned())
        );
        assert_eq!(
            registry.place(8, &at(1, &[])),
            Placement::New("message-2".to_owned())
        );
        registry.open.remove("message-1");
        assert_eq!(
            registry.place(7, &at(1, &[])),
            Placement::New("message-3".to_owned())
        );
    }

    #[test]
    fn the_number_of_message_windows_is_capped() {
        let mut registry = Registry::default();
        for message in 0..i64::try_from(MAX_WINDOWS).unwrap() {
            assert!(matches!(
                registry.place(message, &at(1, &[])),
                Placement::New(_)
            ));
        }
        assert_eq!(registry.place(99, &at(1, &[])), Placement::Full);
        assert_eq!(
            registry.place(0, &at(1, &[])),
            Placement::Open("message-1".to_owned())
        );
    }

    /// A window hears of new flags once, and that its message is gone once it is listed
    /// elsewhere or not at all; after that it hears nothing, and opening the message again
    /// opens a new window.
    #[test]
    fn a_window_hears_of_flags_and_of_its_message_going() {
        let mut registry = Registry::default();
        registry.place(7, &at(1, &["\\Seen"]));
        registry.place(8, &at(1, &[]));
        assert_eq!(
            registry.notice("message-1", Some(&at(1, &["\\Seen"]))),
            None
        );
        assert_eq!(
            registry.notice("message-1", Some(&at(1, &["\\Seen", "\\Flagged"]))),
            Some(MessageWindowNotice::Flags(vec![
                "\\Flagged".to_owned(),
                "\\Seen".to_owned()
            ]))
        );
        assert_eq!(
            registry.notice("message-1", Some(&at(1, &["\\Flagged", "\\Seen"]))),
            None,
            "the order of the flags does not count"
        );
        assert_eq!(
            registry.notice("message-1", Some(&at(2, &["\\Seen"]))),
            Some(MessageWindowNotice::Gone),
            "moved"
        );
        assert_eq!(registry.notice("message-1", None), None, "told once");
        assert_eq!(
            registry.notice("message-2", None),
            Some(MessageWindowNotice::Gone),
            "deleted"
        );
        assert_eq!(registry.shown(), Vec::new());
        assert_eq!(registry.notice("message-9", None), None, "no such window");
        assert!(matches!(registry.place(7, &at(2, &[])), Placement::New(_)));
    }
}
