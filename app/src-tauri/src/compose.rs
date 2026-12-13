//! Compose windows: every message is written in a window of its own, so mail can be read
//! (and several messages written) at the same time.
//!
//! A compose window runs the same UI as the main window, under its own capability
//! (`capabilities/compose.json`) that grants only the commands below, the recipient and key
//! commands and sending: it can neither read mail nor change mailboxes. It gets the main
//! window's navigation guard; the CSP is the app's (applied to every page it serves).
//!
//! Windows share no UI memory: what a window opens with is kept here until the window is gone
//! (a reload starts it again), the draft itself lives in the engine, and the main window hears
//! of saved and discarded drafts through `drafts-changed`.
//!
//! A compose page hears nothing through events (its capability grants no listening: a page
//! listening to any target would get the events sent to every window). The one thing it is
//! told, that the user closes it, goes through the channel it hands over in `compose_start`.

#![expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects windows and `State` and deserializes arguments by value"
)]

use crate::events::MAIN_WINDOW;
use crate::mail::{CommandResult, account_id};
use crate::state::AppState;
use hermod_engine::{MessageId, Protection, SavedDraft, SendOptions};
use hermod_mime::format_mailboxes;
use hermod_protocol::{
    ComposeDraft, ComposeOpen, DraftAttachment, DraftOrigin, DraftSaved, DraftSummary, ReplyKind,
    event,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindow, WindowEvent};

/// Labels of compose windows start with this; `capabilities/compose.json` matches it.
const LABEL_PREFIX: &str = "compose-";

/// At most this many compose windows are open at once: `mailto:` links from outside cannot
/// open an unbounded number.
const MAX_WINDOWS: usize = 20;

/// The open compose windows, what each one opened with, and how to reach its page.
#[derive(Default)]
pub(crate) struct ComposeWindows {
    registry: Mutex<Registry>,
    /// Set while the mail data moves: no compose window opens. Apart from the engine's pause,
    /// which comes later: the open windows still save their drafts (and queue their upload)
    /// while they close.
    blocked: std::sync::atomic::AtomicBool,
    /// Each started page's channel for close requests (from [`compose_start`]): it reaches
    /// that page alone.
    pages: Mutex<HashMap<String, Channel<()>>>,
    /// Hears whether every window closed, while [`close_all`] waits; with the number of that
    /// wait, so a wait that gives up clears only its own.
    closed_all: Mutex<Option<(u64, tokio::sync::oneshot::Sender<bool>)>>,
}

#[derive(Debug, Default)]
struct Registry {
    next: u64,
    /// What each window opens with; a saved window's draft is [`ComposeOpen::Saved`].
    opening: HashMap<String, ComposeOpen>,
    /// Windows whose page was asked to save and close.
    closing: HashSet<String>,
    /// Windows that edit refused mail, and its outbox id: the main window shows no banner
    /// for it meanwhile, so it cannot be retried or discarded besides.
    editing_failed: HashMap<String, i64>,
    /// The app quits once every compose window saved and closed.
    quitting: bool,
    /// Every compose window is to save and close, the app goes on ([`close_all`]).
    closing_all: bool,
}

/// Where a draft is to be written.
#[derive(Debug, PartialEq, Eq)]
enum Placement {
    /// In a new window with this label.
    New(String),
    /// The draft is open in this window already.
    Open(String),
    /// [`MAX_WINDOWS`] are open: none is opened.
    Full,
}

impl Registry {
    fn place(&mut self, open: ComposeOpen) -> Placement {
        let open_already = match &open {
            ComposeOpen::Saved(id) => self.window_of(*id),
            ComposeOpen::OnServer(message) => self.window_taking_over(*message),
            ComposeOpen::New(_) => None,
        };
        if let Some(label) = open_already {
            return Placement::Open(label);
        }
        if self.opening.len() >= MAX_WINDOWS {
            return Placement::Full;
        }
        self.next += 1;
        let label = format!("{LABEL_PREFIX}{}", self.next);
        if let ComposeOpen::New(draft) = &open
            && let Some(failed) = draft.replaces_failed
        {
            self.editing_failed.insert(label.clone(), failed);
        }
        self.opening.insert(label.clone(), open);
        Placement::New(label)
    }

    /// The window that writes saved draft `draft` (also one that opened with its fields).
    fn window_of(&self, draft: i64) -> Option<String> {
        self.opening
            .iter()
            .find(|(_, open)| match open {
                ComposeOpen::Saved(id) => *id == draft,
                ComposeOpen::New(fields) => fields.draft == Some(draft),
                ComposeOpen::OnServer(_) => false,
            })
            .map(|(label, _)| label.clone())
    }

    /// The window that takes over server copy `message` (and has not saved it yet).
    fn window_taking_over(&self, message: i64) -> Option<String> {
        self.opening
            .iter()
            .find(|(_, open)| **open == ComposeOpen::OnServer(message))
            .map(|(label, _)| label.clone())
    }

    /// The window's draft was saved as `draft`: it opens with it from now on.
    fn saved(&mut self, label: &str, draft: i64) {
        if let Some(open) = self.opening.get_mut(label) {
            *open = ComposeOpen::Saved(draft);
        }
    }

    /// Whether a close of the window goes to its page first (to save the draft). Asked again,
    /// the window closes: a page that hangs cannot keep it open.
    fn close_via_page(&mut self, label: &str) -> bool {
        self.closing.insert(label.to_owned())
    }

    /// The user quits: None if the app may exit now (no compose window, or asked a second
    /// time), else the windows whose pages are to save and close first.
    fn begin_quit(&mut self) -> Option<Vec<String>> {
        if self.opening.is_empty() || self.quitting {
            return None;
        }
        self.quitting = true;
        let labels: Vec<String> = self.opening.keys().cloned().collect();
        self.closing.extend(labels.iter().cloned());
        Some(labels)
    }

    /// A page could not save its draft: it stays open, and so does the app. Returns whether
    /// that ends a [`close_all`] that waited.
    fn keep_open(&mut self, label: &str) -> bool {
        self.closing.remove(label);
        self.quitting = false;
        std::mem::take(&mut self.closing_all)
    }

    /// Every window is to save and close: the windows to ask, none if none is open.
    fn begin_close_all(&mut self) -> Vec<String> {
        let labels: Vec<String> = self.opening.keys().cloned().collect();
        self.closing.extend(labels.iter().cloned());
        self.closing_all = !labels.is_empty();
        labels
    }

    /// A [`close_all`] gave up waiting: the windows it asked go back to closing through their
    /// page (the next close asks it to save again, never closes unsaved).
    fn abandon_close_all(&mut self) {
        for label in self.opening.keys() {
            self.closing.remove(label);
        }
        self.closing_all = false;
    }

    /// Whether a [`close_all`] that waited is done: the last window is gone.
    fn close_all_done(&mut self) -> bool {
        let done = self.closing_all && self.opening.is_empty();
        if done {
            self.closing_all = false;
        }
        done
    }

    /// Whether the app exits now: it quits and the last compose window is gone.
    fn quit_done(&self) -> bool {
        self.quitting && self.opening.is_empty()
    }

    /// Removes the window; returns whether it edited refused mail.
    fn remove(&mut self, label: &str) -> bool {
        self.opening.remove(label);
        self.closing.remove(label);
        self.editing_failed.remove(label).is_some()
    }
}

impl ComposeWindows {
    /// The refused mail being edited in a compose window.
    pub(crate) fn failed_being_edited(&self) -> HashSet<i64> {
        self.with(|registry| registry.editing_failed.values().copied().collect())
    }

    fn with<T>(&self, action: impl FnOnce(&mut Registry) -> T) -> T {
        action(&mut self.registry.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn with_pages<T>(&self, action: impl FnOnce(&mut HashMap<String, Channel<()>>) -> T) -> T {
        action(&mut self.pages.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Asks the page of window `label` to save its draft and close the window; false if the
    /// page has not started (there is nothing to save yet) or cannot be reached.
    fn ask_page_to_close(&self, label: &str) -> bool {
        self.with_pages(|pages| pages.get(label).cloned())
            .is_some_and(|page| page.send(()).is_ok())
    }

    /// Tells a waiting [`close_all`] whether every window closed.
    fn finish_close_all(&self, closed: bool) {
        let waiting = self
            .closed_all
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((_, waiting)) = waiting {
            let _ = waiting.send(closed);
        }
    }
}

/// Why no compose window opens while the mail data moves.
pub(crate) const WHILE_MOVING: &str = "Hermod is moving its mail data and restarts when the \
                                       move is done; write the message after that.";

/// Keeps new compose windows from opening (`blocked`) while the mail data moves, or lets them
/// open again after a move that failed.
pub(crate) fn block<R: tauri::Runtime>(app: &AppHandle<R>, blocked: bool) {
    app.state::<ComposeWindows>()
        .blocked
        .store(blocked, std::sync::atomic::Ordering::SeqCst);
}

/// Whether no compose window opens now: the mail data moves.
pub(crate) fn blocked<R: tauri::Runtime>(app: &AppHandle<R>) -> bool {
    app.try_state::<ComposeWindows>()
        .is_some_and(|windows| windows.blocked.load(std::sync::atomic::Ordering::SeqCst))
        || app
            .try_state::<AppState>()
            .is_some_and(|state| state.engine.is_relocating())
}

/// Opens a compose window for `open`, or brings forward the one that has the draft already.
pub(crate) fn open(app: &AppHandle, open: ComposeOpen) -> CommandResult<()> {
    // A draft written now would wait for the held store and be lost with the restart.
    if blocked(app) {
        return Err(WHILE_MOVING.to_owned());
    }
    let windows = app.state::<ComposeWindows>();
    match windows.with(|registry| registry.place(open)) {
        Placement::Open(label) => {
            if let Some(window) = app.get_webview_window(&label) {
                // Not worth an error: the draft is open, only not in front.
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            Ok(())
        }
        Placement::Full => Err(format!(
            "{MAX_WINDOWS} messages are open already: send, save or close one first"
        )),
        Placement::New(label) => build(app, &label).map_err(|error| {
            let _ = windows.with(|registry| registry.remove(&label));
            format!("the compose window did not open: {error}")
        }),
    }
}

fn build(app: &AppHandle, label: &str) -> Result<(), Box<dyn std::error::Error>> {
    let url = crate::window::page(WebviewUrl::App("index.html".into()));
    let builder = tauri::WebviewWindowBuilder::new(app, label, url)
        .visible(crate::window::shown())
        .title("New message")
        .inner_size(780.0, 720.0)
        .min_inner_size(560.0, 460.0);
    let window = crate::window::guarded(app, builder)?.build()?;
    let handle = app.clone();
    let label = label.to_owned();
    window.on_window_event(move |window_event| match window_event {
        WindowEvent::CloseRequested { api, .. } => {
            let windows = handle.state::<ComposeWindows>();
            if windows.with(|registry| registry.close_via_page(&label))
                && windows.ask_page_to_close(&label)
            {
                api.prevent_close();
            }
        }
        WindowEvent::Destroyed => {
            let windows = handle.state::<ComposeWindows>();
            windows.with_pages(|pages| pages.remove(&label));
            let edited_failed = windows.with(|registry| registry.remove(&label));
            if edited_failed {
                // Unless it was sent, the refused mail shows in the main window again.
                let _ = handle.emit_to(MAIN_WINDOW, event::FAILED_MAIL_CHANGED, ());
            }
            if windows.with(Registry::close_all_done) {
                windows.finish_close_all(true);
            }
            if handle
                .state::<ComposeWindows>()
                .with(|registry| registry.quit_done())
            {
                handle.exit(0);
            }
        }
        _ => {}
    });
    Ok(())
}

/// Opens a compose window: a new message, a saved draft or one from the server.
#[tauri::command]
pub(crate) async fn open_compose(app: AppHandle, open: ComposeOpen) -> CommandResult<()> {
    self::open(&app, open)
}

/// What the calling compose window opens with: the fields of a new message, or a saved draft
/// (decrypted; gpg may ask for the passphrase). A draft from the server is taken over first.
/// `close` is how the window's page is asked to save and close (a reload hands over a new one).
#[tauri::command]
pub(crate) async fn compose_start(
    window: WebviewWindow,
    state: State<'_, AppState>,
    windows: State<'_, ComposeWindows>,
    close: Channel<()>,
) -> CommandResult<ComposeDraft> {
    let label = window.label().to_owned();
    windows.with_pages(|pages| pages.insert(label.clone(), close));
    let opening = windows.with(|registry| registry.opening.get(&label).cloned());
    let id = match opening.ok_or("this window has nothing to compose")? {
        ComposeOpen::New(draft) => {
            return Ok(crate::mail::with_protection_defaults(&state.engine, *draft));
        }
        ComposeOpen::Saved(id) => id,
        ComposeOpen::OnServer(message) => {
            let id = state
                .engine
                .adopt_draft(MessageId(message))
                .await
                .map_err(|error| error.to_string())?;
            windows.with(|registry| registry.saved(&label, id));
            let _ = window.emit_to(MAIN_WINDOW, event::DRAFTS_CHANGED, ());
            id
        }
    };
    let saved = state
        .engine
        .draft(id)
        .await
        .map_err(|error| error.to_string())?;
    Ok(compose_draft(saved))
}

/// Saves the calling window's draft (sealed if it will be encrypted); the server's Drafts
/// mailbox follows.
#[tauri::command]
pub(crate) async fn save_draft(
    window: WebviewWindow,
    state: State<'_, AppState>,
    windows: State<'_, ComposeWindows>,
    draft: ComposeDraft,
) -> CommandResult<DraftSaved> {
    let account = account_id(&draft.account)?;
    let id = draft.draft;
    let options = crate::mail::send_options(&draft);
    let saved = state
        .engine
        .save_draft(&account, id, crate::mail::draft_of(draft), options)
        .await
        .map_err(|error| error.to_string())?;
    windows.with(|registry| registry.saved(window.label(), saved));
    let _ = window.emit_to(MAIN_WINDOW, event::DRAFTS_CHANGED, ());
    let encrypted = state
        .engine
        .draft_sealed(saved)
        .await
        .map_err(|error| error.to_string())?;
    Ok(DraftSaved {
        draft: saved,
        saved_at: unix_now(),
        encrypted,
    })
}

/// Sends the calling window's message (its saved draft goes once it is sent); the main
/// window hears of it, to offer undo. Returns the action for `undo_send`.
#[tauri::command]
pub(crate) async fn send_compose(
    app: AppHandle,
    state: State<'_, AppState>,
    draft: ComposeDraft,
) -> CommandResult<i64> {
    let action = crate::mail::send(&state.engine, draft).await?;
    let _ = app.emit_to(MAIN_WINDOW, event::MAIL_QUEUED, action);
    let _ = app.emit_to(MAIN_WINDOW, event::DRAFTS_CHANGED, ());
    Ok(action)
}

/// Deletes a saved draft here and on the server.
#[tauri::command]
pub(crate) async fn discard_draft(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<()> {
    state
        .engine
        .discard_draft(id)
        .await
        .map_err(|error| error.to_string())?;
    let _ = app.emit_to(MAIN_WINDOW, event::DRAFTS_CHANGED, ());
    Ok(())
}

/// The Drafts mailbox of the account (nothing decrypted).
#[tauri::command]
pub(crate) async fn list_drafts(
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<Vec<DraftSummary>> {
    state
        .engine
        .drafts(&account_id(&account)?)
        .await
        .map_err(|error| error.to_string())
}

/// Shows the subject as the title of the calling window.
#[tauri::command]
pub(crate) fn compose_title(window: WebviewWindow, title: String) -> CommandResult<()> {
    let title = title.trim();
    let title = if title.is_empty() {
        "New message"
    } else {
        title
    };
    window.set_title(title).map_err(|error| error.to_string())
}

/// Closes the calling window once its page saved or sent the draft; `close` false: the page
/// keeps it open (the draft could not be saved), and the next close goes to the page again.
#[tauri::command]
pub(crate) fn close_compose(
    window: WebviewWindow,
    windows: State<'_, ComposeWindows>,
    close: bool,
) -> CommandResult<()> {
    if close {
        window.destroy().map_err(|error| error.to_string())
    } else {
        if windows.with(|registry| registry.keep_open(window.label())) {
            windows.finish_close_all(false);
        }
        Ok(())
    }
}

/// Quits the app once every compose window saved its draft and closed: each page is asked to
/// close as if its close button was pressed. A draft that cannot be saved keeps its window,
/// and the app, open ("Close without saving" is offered there); quitting again exits anyway.
pub(crate) fn quit(app: &AppHandle) {
    let windows = app.state::<ComposeWindows>();
    match windows.with(Registry::begin_quit) {
        None => app.exit(0),
        Some(labels) => {
            for label in labels {
                if !windows.ask_page_to_close(&label)
                    && let Some(window) = app.get_webview_window(&label)
                {
                    // Not started: nothing to save.
                    let _ = window.destroy();
                }
            }
        }
    }
}

/// How long [`close_all`] waits for the pages to save their drafts.
const CLOSE_ALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Asks every compose window to save its draft and close, as quitting does, and waits until
/// all are closed; the app goes on. False if a draft could not be saved (its window stays
/// open) or a page did not answer in time.
pub(crate) async fn close_all(app: &AppHandle) -> bool {
    static WAITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let wait = WAITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let windows = app.state::<ComposeWindows>();
    let (done, closed) = tokio::sync::oneshot::channel();
    {
        let mut waiting = windows
            .closed_all
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // One at a time: a second would take the first one's answer.
        if waiting.is_some() {
            return false;
        }
        *waiting = Some((wait, done));
    }
    let labels = windows.with(Registry::begin_close_all);
    if labels.is_empty() {
        windows.finish_close_all(true);
    }
    for label in labels {
        if !windows.ask_page_to_close(&label)
            && let Some(window) = app.get_webview_window(&label)
        {
            // Not started: nothing to save.
            let _ = window.destroy();
        }
    }
    let all_closed = matches!(
        tokio::time::timeout(CLOSE_ALL_TIMEOUT, closed).await,
        Ok(Ok(true))
    );
    if !all_closed {
        let mut waiting = windows
            .closed_all
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Answered meanwhile (empty) or still this wait's: no other wait has started.
        if waiting.as_ref().is_none_or(|(waiting, _)| *waiting == wait) {
            waiting.take();
            windows.with(Registry::abandon_close_all);
        }
    }
    all_closed
}

/// Now, Unix seconds.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// The compose fields of a saved draft.
fn compose_draft(saved: SavedDraft) -> ComposeDraft {
    let SavedDraft {
        id,
        account,
        draft,
        options,
        original_encrypted,
        ..
    } = saved;
    let SendOptions {
        original,
        protection:
            Protection {
                scheme,
                sign,
                encrypt,
            },
        unencrypted_chosen,
        signature,
        ..
    } = options;
    ComposeDraft {
        account: account.to_string(),
        from: draft.from.as_ref().map(|from| from.email.clone()),
        to: format_mailboxes(&draft.to),
        cc: format_mailboxes(&draft.cc),
        bcc: format_mailboxes(&draft.bcc),
        subject: draft.subject,
        body_markdown: draft.body_markdown,
        html_alternative: draft.html_alternative,
        in_reply_to: draft.in_reply_to,
        references: draft.references,
        attachments: draft
            .attachments
            .into_iter()
            .map(|attachment| DraftAttachment {
                filename: attachment.filename,
                mime_type: attachment.mime_type,
                data: attachment.data,
            })
            .collect(),
        original: original.map(|(message, kind)| DraftOrigin {
            message: message.0,
            kind: match kind {
                hermod_mime::ReplyKind::Reply => ReplyKind::Reply,
                hermod_mime::ReplyKind::ReplyAll => ReplyKind::ReplyAll,
                hermod_mime::ReplyKind::Forward => ReplyKind::Forward,
            },
            encrypted: original_encrypted,
        }),
        replaces_failed: None,
        scheme,
        sign,
        encrypt,
        encryption_choice: hermod_protocol::EncryptionChoice::of(unencrypted_chosen),
        draft: Some(id),
        // Which block is the user's own, as the window saved it (older drafts: looked for).
        signed: signature,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_message() -> ComposeOpen {
        ComposeOpen::New(Box::default())
    }

    #[test]
    fn every_message_gets_a_window_of_its_own() {
        let mut registry = Registry::default();
        let first = registry.place(new_message());
        let second = registry.place(new_message());
        assert_eq!(first, Placement::New("compose-1".to_owned()));
        assert_eq!(second, Placement::New("compose-2".to_owned()));
        assert_eq!(registry.opening.get("compose-2"), Some(&new_message()));
    }

    /// A saved draft is written in one window: opening it again brings that one forward,
    /// also once a new message there was saved.
    #[test]
    fn a_draft_opens_in_one_window_only() {
        let mut registry = Registry::default();
        assert_eq!(
            registry.place(ComposeOpen::Saved(7)),
            Placement::New("compose-1".to_owned())
        );
        assert_eq!(
            registry.place(ComposeOpen::Saved(7)),
            Placement::Open("compose-1".to_owned())
        );

        let Placement::New(label) = registry.place(new_message()) else {
            panic!("a new message opens a window");
        };
        registry.saved(&label, 9);
        assert_eq!(
            registry.place(ComposeOpen::Saved(9)),
            Placement::Open(label)
        );

        // Mail taken back from the outbox goes on with its saved draft.
        let undone = ComposeOpen::New(Box::new(ComposeDraft {
            draft: Some(11),
            ..ComposeDraft::default()
        }));
        let Placement::New(label) = registry.place(undone) else {
            panic!("a new window");
        };
        assert_eq!(
            registry.place(ComposeOpen::Saved(11)),
            Placement::Open(label)
        );

        let _ = registry.remove("compose-1");
        assert_eq!(
            registry.place(ComposeOpen::Saved(7)),
            Placement::New("compose-4".to_owned())
        );
    }

    /// A copy on the server is taken over in one window: opening it again while that window
    /// starts brings it forward.
    #[test]
    fn a_server_draft_opens_in_one_window_only() {
        let mut registry = Registry::default();
        let Placement::New(label) = registry.place(ComposeOpen::OnServer(5)) else {
            panic!("a new window");
        };
        assert_eq!(
            registry.place(ComposeOpen::OnServer(5)),
            Placement::Open(label.clone())
        );
        assert!(matches!(
            registry.place(ComposeOpen::OnServer(6)),
            Placement::New(_)
        ));
        registry.saved(&label, 12);
        assert_eq!(
            registry.place(ComposeOpen::Saved(12)),
            Placement::Open(label)
        );
    }

    /// However many messages are asked for, at most [`MAX_WINDOWS`] windows open; a saved
    /// draft already open is still brought forward.
    #[test]
    fn the_number_of_compose_windows_is_capped() {
        let mut registry = Registry::default();
        registry.place(ComposeOpen::Saved(1));
        for _ in 1..MAX_WINDOWS {
            assert!(matches!(registry.place(new_message()), Placement::New(_)));
        }
        assert_eq!(registry.place(new_message()), Placement::Full);
        assert_eq!(
            registry.place(ComposeOpen::Saved(1)),
            Placement::Open("compose-1".to_owned())
        );
        let _ = registry.remove("compose-2");
        assert!(matches!(registry.place(new_message()), Placement::New(_)));
    }

    /// Refused mail being edited is known until its window is gone, also once the edit was
    /// saved as a draft.
    #[test]
    fn refused_mail_being_edited_is_known_until_its_window_closes() {
        let mut registry = Registry::default();
        let edit = ComposeOpen::New(Box::new(ComposeDraft {
            replaces_failed: Some(4),
            ..ComposeDraft::default()
        }));
        let Placement::New(label) = registry.place(edit) else {
            panic!("a new window");
        };
        registry.place(new_message());
        registry.saved(&label, 9);
        assert_eq!(
            registry
                .editing_failed
                .values()
                .copied()
                .collect::<Vec<_>>(),
            [4]
        );
        assert!(!registry.remove("compose-2"));
        assert!(registry.remove(&label));
        assert!(registry.editing_failed.is_empty());
    }

    /// Quitting asks every compose window to save and close, and exits once the last one is
    /// gone; a draft that cannot be saved stops it, and quitting twice exits anyway.
    #[test]
    fn quitting_waits_for_every_compose_window() {
        let mut registry = Registry::default();
        assert_eq!(registry.begin_quit(), None, "nothing open: exit at once");
        registry.place(new_message());
        registry.place(new_message());
        let mut asked = registry.begin_quit().expect("windows to close first");
        asked.sort();
        assert_eq!(asked, ["compose-1", "compose-2"]);
        assert!(!registry.close_via_page("compose-1"), "asked already");
        let _ = registry.remove("compose-1");
        assert!(!registry.quit_done());
        let _ = registry.remove("compose-2");
        assert!(registry.quit_done());

        let mut registry = Registry::default();
        registry.place(new_message());
        assert!(registry.begin_quit().is_some());
        registry.keep_open("compose-1");
        let _ = registry.remove("compose-1");
        assert!(!registry.quit_done(), "a failed save cancelled the quit");
        registry.place(new_message());
        assert!(registry.begin_quit().is_some());
        assert_eq!(registry.begin_quit(), None, "quitting again exits");
    }

    /// Closing every window for a move waits for the last one; a draft that cannot be saved
    /// ends the wait without quitting.
    #[test]
    fn closing_all_waits_for_every_window_and_stops_at_a_kept_one() {
        let mut registry = Registry::default();
        assert_eq!(registry.begin_close_all(), Vec::<String>::new());
        assert!(!registry.close_all_done(), "nothing waited for");
        registry.place(new_message());
        registry.place(new_message());
        assert_eq!(registry.begin_close_all().len(), 2);
        let _ = registry.remove("compose-1");
        assert!(!registry.close_all_done());
        let _ = registry.remove("compose-2");
        assert!(registry.close_all_done());
        assert!(!registry.quit_done(), "the app goes on");
        registry.place(new_message());
        assert_eq!(registry.begin_close_all().len(), 1);
        assert!(registry.keep_open("compose-3"), "ends the wait");
        assert!(!registry.close_all_done());
    }

    /// After a close-all that timed out, the next close asks the page again (a second close
    /// would close without saving).
    #[test]
    fn a_close_all_that_gave_up_leaves_closing_to_the_page() {
        let mut registry = Registry::default();
        registry.place(new_message());
        assert_eq!(registry.begin_close_all(), ["compose-1"]);
        assert!(!registry.close_via_page("compose-1"), "asked already");
        registry.abandon_close_all();
        assert!(registry.close_via_page("compose-1"), "asks the page again");
        let _ = registry.remove("compose-1");
        assert!(!registry.close_all_done());
    }

    /// The first close asks the page to save; a second one closes even if the page hangs.
    #[test]
    fn closing_goes_through_the_page_once() {
        let mut registry = Registry::default();
        assert!(registry.close_via_page("compose-1"));
        assert!(!registry.close_via_page("compose-1"));
        // Mail taken back from the outbox goes on with its saved draft.
        let undone = ComposeOpen::New(Box::new(ComposeDraft {
            draft: Some(11),
            ..ComposeDraft::default()
        }));
        let Placement::New(label) = registry.place(undone) else {
            panic!("a new window");
        };
        assert_eq!(
            registry.place(ComposeOpen::Saved(11)),
            Placement::Open(label)
        );

        let _ = registry.remove("compose-1");
        assert!(registry.close_via_page("compose-1"));
    }

    /// While the data moves no compose window opens; after a failed move they open again.
    #[test]
    fn compose_is_blocked_only_while_the_data_moves() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(ComposeWindows::default());
        assert!(!blocked(app.handle()));
        block(app.handle(), true);
        assert!(blocked(app.handle()));
        block(app.handle(), false);
        assert!(!blocked(app.handle()));
    }
}
