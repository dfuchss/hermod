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
//! ([`refresh`], one check at a time): a message no longer listed where its window opened it
//! (moved, deleted, expunged) is gone, and the window says so until it is back there (an undone
//! move or delete). A change made in a message window is told to the main window
//! (`mail-changed`), whose list loads again.
//!
//! A message window reads and acts on its own message only: [`guarded`] refuses its commands
//! naming any other message, whatever its capability grants.
//!
//! Its address menu's "Add to contacts…" and "Edit contact" open the contact in the main
//! window, which has the contacts view ([`contact_from_window`], event `window-contact`).

#![expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects windows and `State` and deserializes arguments by value"
)]

use crate::error::CommandResult;
use crate::events::MAIN_WINDOW;
use crate::state::AppState;
use hermod_engine::{MailboxId, MessageId, MessagePlace};
use hermod_protocol::{
    ComposeOpen, MessageWindowNotice, MessageWindowStart, WindowAction, WindowContact, event,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use tauri::ipc::{Channel, Invoke, InvokeBody};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindow, WindowEvent, Wry};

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
    refreshing: Mutex<Refreshing>,
}

/// Whether a check of the windows runs. One runs at a time, so a slow check cannot tell a
/// window older flags after a newer one did; a change during a check has one more run after it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Refreshing {
    #[default]
    Idle,
    Running,
    /// Running, and to run again when done.
    Again,
}

impl Refreshing {
    /// A check is wanted: whether to start one (none runs).
    fn begin(&mut self) -> bool {
        let start = *self == Self::Idle;
        *self = if start { Self::Running } else { Self::Again };
        start
    }

    /// A check is done: whether to run another.
    fn finish(&mut self) -> bool {
        let again = *self == Self::Again;
        *self = if again { Self::Running } else { Self::Idle };
        again
    }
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
    /// Told that the message is gone (until it is back where the window opened it).
    gone: bool,
    /// Gone, and the message opened in another window since: gone for good, so no message
    /// shows in two windows.
    retired: bool,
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
        // A window that said its message was gone from here: the next check brings it back.
        if let Some(label) = self.gone_from(message, place.mailbox) {
            return Placement::Open(label);
        }
        if self.open.len() >= MAX_WINDOWS {
            return Placement::Full;
        }
        for opened in self.open.values_mut() {
            if opened.message == message {
                opened.retired = true;
            }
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
                retired: false,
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

    /// A window that told that `message` is gone from `mailbox`.
    fn gone_from(&self, message: i64, mailbox: MailboxId) -> Option<String> {
        self.open
            .iter()
            .find(|(_, opened)| {
                opened.message == message
                    && opened.gone
                    && !opened.retired
                    && opened.mailbox == mailbox
            })
            .map(|(label, _)| label.clone())
    }

    /// The message window `label` shows.
    fn message_of(&self, label: &str) -> Option<i64> {
        self.open.get(label).map(|opened| opened.message)
    }

    /// What the page of window `label` starts with.
    fn started(&self, label: &str) -> Option<MessageWindowStart> {
        self.open.get(label).map(|opened| MessageWindowStart {
            message: opened.message,
            gone: opened.gone,
        })
    }

    /// What window `label` is to be told now that its message is at `place` (None: gone);
    /// None if nothing changed for it. A gone message back where the window opened it shows
    /// again, unless it was opened in another window meanwhile.
    fn notice(&mut self, label: &str, place: Option<&MessagePlace>) -> Option<MessageWindowNotice> {
        let opened = self.open.get_mut(label)?;
        if opened.gone {
            let place = place.filter(|place| place.mailbox == opened.mailbox && !opened.retired)?;
            opened.gone = false;
            opened.flags = sorted(place.flags.clone());
            return Some(MessageWindowNotice::Back(opened.flags.clone()));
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

    /// The windows and their messages, to check (gone ones too: their message may be back).
    fn shown(&self) -> Vec<(String, i64)> {
        self.open
            .iter()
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

    fn with_refreshing<T>(&self, action: impl FnOnce(&mut Refreshing) -> T) -> T {
        action(
            &mut self
                .refreshing
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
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
    let draft = state.engine.draft_of_message(message).await?;
    if let Some(owner) = draft {
        let open = owner.map_or(ComposeOpen::OnServer(id), ComposeOpen::Saved);
        return crate::compose::open(&app, open);
    }
    let place = state
        .engine
        .message_place(message)
        .await?
        .ok_or("the message is no longer there")?;
    match windows.with(|registry| registry.place(id, &place)) {
        Placement::Open(label) => {
            if let Some(window) = app.get_webview_window(&label) {
                // Not worth an error: the message is open, only not in front.
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            // It may have said the message is gone: it shows it again.
            refresh_later(&app);
            Ok(())
        }
        Placement::Full => Err(format!(
            "{MAX_WINDOWS} messages are open in windows already: close one first"
        )
        .into()),
        Placement::New(label) => build(&app, &label).map_err(|error| {
            windows.with(|registry| registry.open.remove(&label));
            format!("the message window did not open: {error}").into()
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

/// The message the calling window shows, and whether it is gone already (a page told nothing
/// before it started). `notices` is how the page hears that its message changed flags, is gone
/// or is back (a reload hands over a new one).
#[tauri::command]
pub(crate) fn message_window_start(
    window: WebviewWindow,
    windows: State<'_, MessageWindows>,
    notices: Channel<MessageWindowNotice>,
) -> CommandResult<MessageWindowStart> {
    let label = window.label().to_owned();
    // Under the registry lock, so no notice falls between the answer and the channel.
    windows.with(|registry| {
        let start = registry
            .started(&label)
            .ok_or("this window has no message")?;
        windows.with_pages(|pages| pages.insert(label.clone(), notices));
        Ok(start)
    })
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
    Ok(window.set_title(title)?)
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
        return Err("not a message window".into());
    }
    if let Some(done) = done {
        let _ = app.emit_to(MAIN_WINDOW, event::WINDOW_ACTION, done);
    }
    Ok(window.destroy()?)
}

/// Opens `contact` in the main window's contacts view (the calling message window's address
/// menu: "Add to contacts…", "Edit contact"), and brings the main window forward.
#[tauri::command]
pub(crate) fn contact_from_window(
    app: AppHandle,
    window: WebviewWindow,
    contact: WindowContact,
) -> CommandResult<()> {
    if !window.label().starts_with(LABEL_PREFIX) {
        return Err("not a message window".into());
    }
    if crate::bring_back_main(&app) {
        // A new page listens only once it has started: it would miss the event.
        return Err("the main window opened again: choose the contact there once more".into());
    }
    Ok(app.emit_to(MAIN_WINDOW, event::WINDOW_CONTACT, contact)?)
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

/// Checks the message windows in the background ([`refresh`]): one check at a time, and one
/// more after it for changes made during it.
pub(crate) fn refresh_later(app: &AppHandle) {
    let Some(windows) = app.try_state::<MessageWindows>() else {
        return;
    };
    if windows.with(|registry| registry.open.is_empty()) {
        return;
    }
    if windows.with_refreshing(Refreshing::begin) {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                refresh(&app).await;
                if !app
                    .state::<MessageWindows>()
                    .with_refreshing(Refreshing::finish)
                {
                    break;
                }
            }
        });
    }
}

/// Tells every message window whose message changed: its new flags, that it is gone, or that
/// it is back.
async fn refresh(app: &AppHandle) {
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
        // Told under the registry lock, so a page starting now learns the state or the notice.
        windows.with(|registry| {
            if let Some(notice) = registry.notice(&label, place.as_ref())
                && let Some(page) = windows.with_pages(|pages| pages.get(&label).cloned())
            {
                let _ = page.send(notice);
            }
        });
    }
}

/// Commands a message window may call with its own message as `id` only.
const OWN_ID: &[&str] = &[
    "get_message",
    "decrypt_message",
    "check_message_authentication",
    "get_invitation",
    "respond_to_invitation",
    "apply_cancellation",
    "apply_reply",
    "open_attachment",
    "save_attachment",
    "save_all_attachments",
    "load_remote_images",
    "download_message",
    "save_message_eml",
    "message_source",
    "reply_draft",
];

/// Commands a message window may call with its own message as `ids` only.
const OWN_IDS: &[&str] = &[
    "set_flags",
    "move_messages",
    "delete_messages",
    "delete_plan",
    "archive_messages",
    "junk_messages",
];

/// The app's command handler, refusing a message window's command that names any message but
/// its own (and a compose window opened on other mail), so script in the window could neither
/// read nor change other mail through the commands its capability grants.
pub(crate) fn guarded(
    handler: impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static,
) -> impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static {
    move |invoke| match admit(&invoke) {
        Ok(()) => handler(invoke),
        Err(error) => {
            invoke.resolver.reject(error);
            true
        }
    }
}

fn admit(invoke: &Invoke<Wry>) -> Result<(), String> {
    let webview = invoke.message.webview_ref();
    if !webview.label().starts_with(LABEL_PREFIX) {
        return Ok(());
    }
    let own = webview
        .try_state::<MessageWindows>()
        .and_then(|windows| windows.with(|registry| registry.message_of(webview.label())))
        .ok_or("this window has no message")?;
    let arguments = match invoke.message.payload() {
        InvokeBody::Json(arguments) => Some(arguments),
        InvokeBody::Raw(_) => None,
    };
    admits(invoke.message.command(), arguments, own)
}

/// Whether a message window showing message `own` may call `command` with `arguments`.
fn admits(command: &str, arguments: Option<&Value>, own: i64) -> Result<(), String> {
    const REFUSED: &str = "a message window acts on its own message only";
    let argument = |name: &str| arguments.and_then(|arguments| arguments.get(name));
    let admitted = if OWN_ID.contains(&command) {
        argument("id").and_then(Value::as_i64) == Some(own)
    } else if OWN_IDS.contains(&command) {
        argument("ids")
            .and_then(Value::as_array)
            .is_some_and(|ids| !ids.is_empty() && ids.iter().all(|id| id.as_i64() == Some(own)))
    } else if command == "contact_from_window" {
        argument("contact")
            .and_then(|contact| serde_json::from_value::<WindowContact>(contact.clone()).ok())
            .is_some_and(|contact| plausible(&contact))
    } else if command == "open_compose" {
        // A reply or forward of its message; no saved draft, no draft from the server.
        let open = argument("open").and_then(|open| serde_json::from_value(open.clone()).ok());
        matches!(open, Some(ComposeOpen::New(draft))
            if draft.draft.is_none()
                && draft.replaces_failed.is_none()
                && draft.original.as_ref().is_none_or(|origin| origin.message == own))
    } else {
        true
    };
    if admitted {
        Ok(())
    } else {
        Err(REFUSED.into())
    }
}

/// At most this many bytes in the name or the address of a contact a message window opens.
const MAX_CONTACT_TEXT: usize = 1000;

/// Whether a contact a message window asks the main window to open looks like one from its
/// address menu: an address, and no text longer than [`MAX_CONTACT_TEXT`].
fn plausible(contact: &WindowContact) -> bool {
    match contact {
        WindowContact::Add { name, address } => {
            !address.trim().is_empty()
                && address.len() <= MAX_CONTACT_TEXT
                && name
                    .as_ref()
                    .is_none_or(|name| name.len() <= MAX_CONTACT_TEXT)
        }
        WindowContact::Edit(_) => true,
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
    /// elsewhere or not at all; opening the message where it is now opens a new window.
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
        assert_eq!(registry.notice("message-9", None), None, "no such window");
        assert!(matches!(registry.place(7, &at(2, &[])), Placement::New(_)));
    }

    /// Deleted, then the delete undone: the window that said the message is gone shows it
    /// again, with its flags now; opening the message brings that window forward.
    #[test]
    fn a_window_shows_its_message_again_when_it_is_back() {
        let mut registry = Registry::default();
        registry.place(7, &at(1, &[]));
        assert_eq!(
            registry.notice("message-1", Some(&at(3, &[]))),
            Some(MessageWindowNotice::Gone)
        );
        let mut shown = registry.shown();
        shown.sort();
        assert_eq!(shown, vec![("message-1".to_owned(), 7)], "still checked");
        assert_eq!(
            registry.place(7, &at(1, &[])),
            Placement::Open("message-1".to_owned()),
            "back here: that window"
        );
        assert_eq!(registry.notice("message-1", Some(&at(3, &[]))), None);
        assert_eq!(
            registry.notice("message-1", Some(&at(1, &["\\Seen"]))),
            Some(MessageWindowNotice::Back(vec!["\\Seen".to_owned()]))
        );
        assert_eq!(
            registry.notice("message-1", Some(&at(1, &["\\Seen"]))),
            None
        );
        assert_eq!(
            registry.notice("message-1", None),
            Some(MessageWindowNotice::Gone),
            "and gone again"
        );
    }

    /// Opened again where it went meanwhile: the old window stays gone even when the message
    /// comes back, so no message shows in two windows.
    #[test]
    fn a_message_opened_elsewhere_stays_gone_in_the_old_window() {
        let mut registry = Registry::default();
        registry.place(7, &at(1, &[]));
        registry.notice("message-1", Some(&at(2, &[])));
        assert_eq!(
            registry.place(7, &at(2, &[])),
            Placement::New("message-2".to_owned())
        );
        // Moved back: the new window says gone, the old one stays gone.
        assert_eq!(registry.notice("message-1", Some(&at(1, &[]))), None);
        assert_eq!(
            registry.notice("message-2", Some(&at(1, &[]))),
            Some(MessageWindowNotice::Gone)
        );
        assert_eq!(registry.notice("message-1", Some(&at(1, &[]))), None);
        assert_eq!(
            registry.place(7, &at(1, &[])),
            Placement::New("message-3".to_owned())
        );
        assert_eq!(
            registry.notice("message-2", Some(&at(2, &[]))),
            None,
            "retired too"
        );
    }

    /// A page that starts after its message went learns it from the start.
    #[test]
    fn a_page_starting_late_learns_that_its_message_is_gone() {
        let mut registry = Registry::default();
        registry.place(7, &at(1, &[]));
        assert_eq!(
            registry.started("message-1"),
            Some(MessageWindowStart {
                message: 7,
                gone: false
            })
        );
        registry.notice("message-1", None);
        assert_eq!(
            registry.started("message-1"),
            Some(MessageWindowStart {
                message: 7,
                gone: true
            })
        );
        assert_eq!(registry.started("message-2"), None);
    }

    /// One check at a time; asked for while one runs, one more runs after it, however often.
    #[test]
    fn checks_of_the_windows_run_one_at_a_time() {
        let mut refreshing = Refreshing::default();
        assert!(refreshing.begin(), "the first starts");
        assert!(!refreshing.begin(), "not while one runs");
        assert!(!refreshing.begin());
        assert!(refreshing.finish(), "one more for the changes meanwhile");
        assert!(!refreshing.finish(), "then done");
        assert_eq!(refreshing, Refreshing::Idle);
        assert!(refreshing.begin());
    }

    /// Whether window of message 7 may call `command` with `arguments`.
    fn admitted(command: &str, arguments: Value) -> bool {
        admits(command, Some(&arguments), 7).is_ok()
    }

    /// A message window's commands name its own message only.
    #[test]
    fn a_message_window_acts_on_its_own_message_only() {
        use serde_json::json;
        assert!(admitted("get_message", json!({ "id": 7 })));
        assert!(!admitted("get_message", json!({ "id": 8 })));
        assert!(!admitted("get_message", json!({})));
        assert!(admits("get_message", None, 7).is_err(), "a raw body");
        assert!(admitted(
            "download_message",
            json!({ "id": 7, "transfer": 1 })
        ));
        assert!(!admitted(
            "save_message_eml",
            json!({ "id": 8, "subject": "x" })
        ));
        assert!(admitted(
            "set_flags",
            json!({ "ids": [7], "flag": "\\Seen", "set": true })
        ));
        assert!(!admitted(
            "set_flags",
            json!({ "ids": [7, 8], "flag": "\\Seen", "set": true })
        ));
        assert!(!admitted("delete_messages", json!({ "ids": [] })));
        assert!(!admitted(
            "move_messages",
            json!({ "ids": [8], "mailbox": 1 })
        ));
        assert!(admitted("list_mailboxes", json!({ "account": "work" })));
    }

    /// A message window asks the main window for a contact of its address menu: a new one
    /// with a plausible name and address, or one by its id; nothing else, nothing absurdly long.
    #[test]
    fn a_message_window_opens_plausible_contacts_only() {
        use serde_json::json;
        let add = |name: Option<&str>, address: &str| {
            json!({ "contact": WindowContact::Add {
                name: name.map(str::to_owned),
                address: address.to_owned(),
            } })
        };
        assert!(admitted(
            "contact_from_window",
            add(Some("Ada Lovelace"), "ada@example.org")
        ));
        assert!(admitted(
            "contact_from_window",
            add(None, "ada@example.org")
        ));
        assert!(admitted(
            "contact_from_window",
            json!({ "contact": WindowContact::Edit(3) })
        ));
        assert!(!admitted("contact_from_window", add(None, " ")));
        let long = "a".repeat(MAX_CONTACT_TEXT + 1);
        assert!(!admitted("contact_from_window", add(None, &long)));
        assert!(!admitted(
            "contact_from_window",
            add(Some(&long), "ada@example.org")
        ));
        assert!(!admitted("contact_from_window", json!({})));
        assert!(!admitted(
            "contact_from_window",
            json!({ "contact": { "kind": "delete", "value": 3 } })
        ));
        assert!(
            admits("contact_from_window", None, 7).is_err(),
            "a raw body"
        );
    }

    /// A message window opens a compose window on its own message only: no saved draft.
    #[test]
    fn a_message_window_composes_answers_to_its_own_message_only() {
        use serde_json::json;
        let reply = |original: i64| {
            json!({ "open": ComposeOpen::New(Box::new(hermod_protocol::ComposeDraft {
                original: Some(hermod_protocol::DraftOrigin {
                    message: original,
                    kind: hermod_protocol::ReplyKind::Reply,
                    encrypted: false,
                }),
                ..Default::default()
            })) })
        };
        assert!(admitted("open_compose", reply(7)));
        assert!(!admitted("open_compose", reply(8)));
        assert!(admitted(
            "open_compose",
            json!({ "open": ComposeOpen::New(Box::default()) })
        ));
        assert!(!admitted(
            "open_compose",
            json!({ "open": ComposeOpen::Saved(3) })
        ));
        assert!(!admitted(
            "open_compose",
            json!({ "open": ComposeOpen::OnServer(7) })
        ));
    }
}
