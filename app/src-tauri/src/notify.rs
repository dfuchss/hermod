//! Desktop notifications for new mail.
//!
//! The engine decides what is new (`EngineEvent::NewMail`: unread mail in an INBOX, never the
//! first sync of an account, a download from scratch, sent mail or drafts). This module groups
//! bursts and words the notifications. They show the sender and the subject, from the headers
//! only: never body text, and nothing decrypted.
//!
//! A click on a notification only activates the app (the operating system does that): the
//! notification plugin reports no clicks on desktop, so the message is not opened.

use crate::state::AppState;
use hermod_mime::parse_mailboxes;
use hermod_protocol::{EngineEvent, NewMailItem};
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::Instant;

/// How long a burst is collected before it is shown.
const GROUP_WINDOW: Duration = Duration::from_secs(3);

/// More new messages than this within [`GROUP_WINDOW`] become one notification.
const MOST_SINGLE_NOTIFICATIONS: usize = 3;

/// Characters of a sender or subject shown; the system cuts the rest in its own way.
const MAX_TEXT: usize = 120;

/// One notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Toast {
    pub title: String,
    pub body: String,
}

/// The notifications for new messages that arrived together: one each, or, for a burst, one
/// "N new messages". Nothing for no messages or for `enabled == false`.
pub(crate) fn plan(messages: &[NewMailItem], enabled: bool) -> Vec<Toast> {
    if !enabled || messages.is_empty() {
        return Vec::new();
    }
    if messages.len() > MOST_SINGLE_NOTIFICATIONS {
        return vec![Toast {
            title: format!("{} new messages", messages.len()),
            body: senders(messages),
        }];
    }
    messages
        .iter()
        .map(|message| Toast {
            title: shorten(&sender_name(&message.from)),
            body: if message.subject.trim().is_empty() {
                "(no subject)".to_owned()
            } else {
                shorten(&message.subject)
            },
        })
        .collect()
}

/// The names of the first senders of a burst, e.g. `Ann, Bob and 3 more`.
fn senders(messages: &[NewMailItem]) -> String {
    let mut names: Vec<String> = Vec::new();
    for message in messages {
        let name = sender_name(&message.from);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    match names.as_slice() {
        [first, second, third, rest @ ..] if !rest.is_empty() => shorten(&format!(
            "{first}, {second}, {third} and {} more",
            rest.len()
        )),
        _ => shorten(&names.join(", ")),
    }
}

/// The name of a `From` value, else its address; "Unknown sender" if it has neither.
fn sender_name(from: &str) -> String {
    let first = parse_mailboxes(from).into_iter().next();
    let name = first.and_then(|mailbox| {
        mailbox
            .name
            .filter(|name| !name.trim().is_empty())
            .or(Some(mailbox.email))
    });
    name.map_or_else(
        || "Unknown sender".to_owned(),
        |name| name.trim().to_owned(),
    )
}

/// One line without control characters, at most [`MAX_TEXT`] characters.
pub(crate) fn shorten(text: &str) -> String {
    let line: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let line = line.trim();
    if line.chars().count() <= MAX_TEXT {
        return line.to_owned();
    }
    let mut cut: String = line.chars().take(MAX_TEXT - 1).collect();
    cut.push('…');
    cut
}

/// Shows the notifications of new mail until the engine is gone.
pub(crate) async fn run(app: AppHandle, mut events: broadcast::Receiver<EngineEvent>) {
    while let Some(mut burst) = first_news(&mut events).await {
        let closed = collect_burst(&mut events, &mut burst).await;
        show(&app, &burst);
        if closed {
            return;
        }
    }
}

/// The messages of the next `NewMail` event; None once the engine is gone.
async fn first_news(events: &mut broadcast::Receiver<EngineEvent>) -> Option<Vec<NewMailItem>> {
    loop {
        match events.recv().await {
            Ok(EngineEvent::NewMail { messages, .. }) => return Some(messages),
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return None,
        }
    }
}

/// Adds the news of the next [`GROUP_WINDOW`] to `burst`; true if the engine is gone.
async fn collect_burst(
    events: &mut broadcast::Receiver<EngineEvent>,
    burst: &mut Vec<NewMailItem>,
) -> bool {
    let deadline = Instant::now() + GROUP_WINDOW;
    loop {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Err(_) => return false,
            Ok(Ok(EngineEvent::NewMail { messages, .. })) => burst.extend(messages),
            Ok(Ok(_) | Err(RecvError::Lagged(_))) => {}
            Ok(Err(RecvError::Closed)) => return true,
        }
    }
}

fn show(app: &AppHandle, burst: &[NewMailItem]) {
    let enabled = app
        .try_state::<AppState>()
        .is_some_and(|state| state.engine.preferences().notifications.enabled);
    show_toasts(app, plan(burst, enabled));
}

/// Shows the notifications; one the system refuses (denied in its settings, say) is dropped.
pub(crate) fn show_toasts(app: &AppHandle, toasts: Vec<Toast>) {
    // The UI test build (feature `ui-bridge`, never the real app) raises no system
    // notification and so plays no sound on the machine it runs on.
    if cfg!(feature = "ui-bridge") {
        return;
    }
    for toast in toasts {
        // Linux notification servers (KDE's above all) read the text as markup, so a sender's
        // `<a href>` would become a link that opens without Hermod asking.
        #[cfg(all(unix, not(target_os = "macos")))]
        let toast = Toast {
            title: markup_escaped(&toast.title),
            body: markup_escaped(&toast.body),
        };
        // A refused notification (e.g. denied in the system settings) is not worth an error.
        let _ = app
            .notification()
            .builder()
            .title(toast.title)
            .body(toast.body)
            .show();
    }
}

/// `text` with `&`, `<` and `>` escaped, so a notification server that reads markup shows it
/// as text.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn markup_escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A subject with markup shows as text on a server that reads markup.
    #[test]
    fn markup_is_escaped() {
        assert_eq!(
            markup_escaped("<a href=\"https://evil.example\">Tom & Jerry</a> <b>"),
            "&lt;a href=\"https://evil.example\"&gt;Tom &amp; Jerry&lt;/a&gt; &lt;b&gt;"
        );
        assert_eq!(markup_escaped("&amp;"), "&amp;amp;");
        assert_eq!(markup_escaped("Lunch?"), "Lunch?");
    }

    fn item(from: &str, subject: &str) -> NewMailItem {
        NewMailItem {
            id: 1,
            from: from.to_owned(),
            subject: subject.to_owned(),
        }
    }

    fn items(count: usize) -> Vec<NewMailItem> {
        (0..count)
            .map(|number| item(&format!("Person {number} <p{number}@example.org>"), "Hi"))
            .collect()
    }

    #[test]
    fn one_message_shows_sender_and_subject() {
        let toasts = plan(&[item("Ann Lee <ann@example.org>", "Lunch?")], true);
        assert_eq!(
            toasts,
            [Toast {
                title: "Ann Lee".to_owned(),
                body: "Lunch?".to_owned()
            }]
        );
    }

    #[test]
    fn up_to_three_messages_get_a_notification_each() {
        assert_eq!(plan(&items(3), true).len(), 3);
        assert_eq!(plan(&items(1), true).len(), 1);
    }

    #[test]
    fn more_than_three_messages_become_one_notification() {
        let toasts = plan(&items(4), true);
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title, "4 new messages");
        assert_eq!(toasts[0].body, "Person 0, Person 1, Person 2 and 1 more");
        assert_eq!(plan(&items(12), true)[0].title, "12 new messages");
    }

    #[test]
    fn a_burst_from_one_sender_names_it_once() {
        let burst: Vec<_> = (0..5).map(|_| item("Ann <ann@example.org>", "x")).collect();
        assert_eq!(plan(&burst, true)[0].body, "Ann");
    }

    #[test]
    fn nothing_is_shown_without_news_or_when_switched_off() {
        assert_eq!(plan(&[], true).len(), 0);
        assert_eq!(plan(&items(2), false).len(), 0);
        assert_eq!(plan(&items(9), false).len(), 0);
    }

    #[test]
    fn a_sender_without_a_name_shows_the_address_and_a_missing_one_a_placeholder() {
        assert_eq!(
            plan(&[item("ann@example.org", "s")], true)[0].title,
            "ann@example.org"
        );
        assert_eq!(plan(&[item("", "s")], true)[0].title, "Unknown sender");
    }

    #[test]
    fn an_empty_subject_is_marked_and_long_text_is_cut_to_one_line() {
        assert_eq!(
            plan(&[item("a@example.org", "  ")], true)[0].body,
            "(no subject)"
        );
        let long = format!("line one\r\nline two {}", "x".repeat(300));
        let body = &plan(&[item("a@example.org", &long)], true)[0].body;
        assert!(!body.contains(['\r', '\n']));
        assert_eq!(body.chars().count(), MAX_TEXT);
        assert!(body.ends_with('…'));
    }
}
