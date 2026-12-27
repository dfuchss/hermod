//! The unread count on the dock icon or taskbar: the unread messages of all INBOXes.
//!
//! macOS and Linux (Unity launcher API) show the number through Tauri's `set_badge_count`;
//! Windows has no number badge, so it gets a small red dot as overlay icon while there is
//! unread mail. Where the platform has no badge at all the calls fail and are ignored.

use crate::mail::account_id;
use crate::state::AppState;
use hermod_protocol::{EngineEvent, MailboxSummary};
use tauri::{AppHandle, Manager};
use tokio::sync::Mutex;
use tokio::sync::broadcast::{self, error::RecvError};

/// Held while a refresh counts and shows: one at a time, so an older count never overwrites a
/// newer one.
static REFRESHING: Mutex<()> = Mutex::const_new(());

/// The unread messages in the INBOXes among `mailboxes`.
pub(crate) fn inbox_unread(mailboxes: &[MailboxSummary]) -> u64 {
    mailboxes
        .iter()
        .filter(|mailbox| mailbox.name.eq_ignore_ascii_case("INBOX"))
        .map(|mailbox| mailbox.unread_count)
        .sum()
}

/// Counts the unread INBOX mail of every account and shows it.
pub(crate) async fn refresh(app: &AppHandle) {
    let _one_at_a_time = REFRESHING.lock().await;
    let engine = &app.state::<AppState>().engine;
    let mut total = 0;
    for account in engine.accounts() {
        let Ok(id) = account_id(&account.id) else {
            continue;
        };
        if let Ok(mailboxes) = engine.mailboxes(&id).await {
            total += inbox_unread(&mailboxes);
        }
    }
    show(app, total);
}

/// Refreshes the badge in the background; for commands that change flags or move mail.
pub(crate) fn refresh_later(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move { refresh(&app).await });
}

/// Refreshes the badge whenever a sync changed a mailbox or a change the server refused was
/// undone, until the engine is gone.
pub(crate) async fn run(app: AppHandle, mut events: broadcast::Receiver<EngineEvent>) {
    refresh(&app).await;
    loop {
        match events.recv().await {
            Ok(EngineEvent::MailboxSynced { counts, .. })
                if counts.new_messages + counts.flag_changes + counts.removed > 0
                    || counts.reset =>
            {
                refresh(&app).await;
            }
            // A lagging receiver may have missed a change.
            Ok(EngineEvent::OperationFailed { .. }) | Err(RecvError::Lagged(_)) => {
                refresh(&app).await;
            }
            Ok(_) => {}
            Err(RecvError::Closed) => return,
        }
    }
}

fn show(app: &AppHandle, unread: u64) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let count = (unread > 0).then(|| i64::try_from(unread).unwrap_or(i64::MAX));
    // Platforms without a badge refuse; there is nothing to do about it.
    let _ = window.set_badge_count(count);
    #[cfg(windows)]
    {
        let dot =
            (unread > 0).then(|| tauri::image::Image::new_owned(dot_rgba(), DOT_SIZE, DOT_SIZE));
        let _ = window.set_overlay_icon(dot);
    }
}

/// Side of the Windows overlay icon in pixels.
#[cfg(any(windows, test))]
const DOT_SIZE: u32 = 16;

/// RGBA pixels of a red disc on a transparent square, the Windows overlay icon.
#[cfg(any(windows, test))]
fn dot_rgba() -> Vec<u8> {
    let centre = f64::from(DOT_SIZE) / 2.0;
    let mut pixels = Vec::with_capacity((DOT_SIZE * DOT_SIZE * 4) as usize);
    for y in 0..DOT_SIZE {
        for x in 0..DOT_SIZE {
            let distance = (f64::from(x) + 0.5 - centre).hypot(f64::from(y) + 0.5 - centre);
            let inside = distance <= centre - 1.0;
            pixels.extend_from_slice(&if inside {
                [0xE5, 0x39, 0x35, 0xFF]
            } else {
                [0; 4]
            });
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(name: &str, unread: u64) -> MailboxSummary {
        MailboxSummary {
            id: 1,
            account: "work".to_owned(),
            name: name.to_owned(),
            display_name: name.to_owned(),
            delimiter: None,
            special_use: None,
            message_count: 10,
            unread_count: unread,
            synced: true,
            in_all_unread: false,
        }
    }

    #[test]
    fn only_inboxes_count() {
        let all = [
            mailbox("INBOX", 3),
            mailbox("Archive", 50),
            mailbox("Trash", 7),
            mailbox("Inbox", 2),
        ];
        assert_eq!(inbox_unread(&all), 5);
        assert_eq!(inbox_unread(&[]), 0);
    }

    #[test]
    fn the_overlay_dot_is_a_filled_disc() {
        let pixels = dot_rgba();
        assert_eq!(pixels.len(), (DOT_SIZE * DOT_SIZE * 4) as usize);
        let at = |x: u32, y: u32| pixels[((y * DOT_SIZE + x) * 4 + 3) as usize];
        assert_eq!(at(0, 0), 0);
        assert_eq!(at(8, 8), 0xFF);
    }
}
