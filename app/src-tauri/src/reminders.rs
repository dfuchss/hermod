//! Desktop notifications for the reminders of calendar events.
//!
//! The engine finds the alarms that came due and remembers which it announced
//! (`EngineEvent::EventReminders`; see its `reminders` module), so each comes once, also
//! across restarts, and missed ones only while they are still of use. This module words them:
//! the event's title, when it is in local time ("In 15 minutes, 14:00–15:00") and where. Like
//! the notifications of new mail, they are off when the user turned them off (Settings, event
//! reminders) or the system refuses them, and a click only activates the app.

use crate::notify::{Toast, shorten, show_toasts};
use crate::state::AppState;
use chrono::DateTime;
use hermod_protocol::{EngineEvent, EventReminder, HourCycle};
use tauri::{AppHandle, Manager};
use tokio::sync::broadcast::{self, error::RecvError};

/// More reminders than this at once become one notification.
const MOST_SINGLE_NOTIFICATIONS: usize = 3;

const DAY: i64 = 86_400;

/// Runs the engine's reminder scheduler until the engine is gone.
pub(crate) fn schedule(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(state) = app.try_state::<AppState>() {
            state.engine.run_reminders().await;
        }
    });
}

/// Shows the reminders the engine announces until it is gone.
pub(crate) async fn run(app: AppHandle, mut events: broadcast::Receiver<EngineEvent>) {
    loop {
        match events.recv().await {
            Ok(EngineEvent::EventReminders { reminders }) => {
                let enabled = app
                    .try_state::<AppState>()
                    .is_some_and(|state| state.engine.preferences().notifications.reminders);
                show_toasts(&app, plan(&reminders, enabled, crate::regional::clock()));
            }
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return,
        }
    }
}

/// The notifications of reminders due together: one each, or for more than
/// [`MOST_SINGLE_NOTIFICATIONS`] one that names them, with times by `cycle`. Nothing for
/// `enabled == false`.
pub(crate) fn plan(reminders: &[EventReminder], enabled: bool, cycle: HourCycle) -> Vec<Toast> {
    if !enabled || reminders.is_empty() {
        return Vec::new();
    }
    if reminders.len() > MOST_SINGLE_NOTIFICATIONS {
        return vec![Toast {
            title: format!("{} event reminders", reminders.len()),
            body: titles(reminders),
        }];
    }
    reminders
        .iter()
        .map(|reminder| Toast {
            title: shorten(&title(reminder)),
            body: body(reminder, cycle),
        })
        .collect()
}

fn title(reminder: &EventReminder) -> String {
    reminder
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|summary| !summary.is_empty())
        .unwrap_or("Untitled event")
        .to_owned()
}

/// The first titles of a burst, e.g. `Standup, Lunch, Review and 2 more`.
fn titles(reminders: &[EventReminder]) -> String {
    let names: Vec<String> = reminders.iter().map(title).collect();
    match names.as_slice() {
        [first, second, third, rest @ ..] if !rest.is_empty() => shorten(&format!(
            "{first}, {second}, {third} and {} more",
            rest.len()
        )),
        _ => shorten(&names.join(", ")),
    }
}

/// When the occurrence is (relative to now and as local times) and, on a line of its own,
/// where.
fn body(reminder: &EventReminder, cycle: HourCycle) -> String {
    let when = if reminder.all_day {
        days(reminder)
    } else {
        format!("{}, {}", soon(reminder), times(reminder, cycle))
    };
    let mut lines = vec![capitalized(&shorten(&when))];
    if let Some(location) = reminder
        .location
        .as_deref()
        .map(str::trim)
        .filter(|location| !location.is_empty())
    {
        lines.push(shorten(location));
    }
    lines.join("\n")
}

/// How far off the start is: "in 15 minutes", "now", "started 5 minutes ago", else its day.
fn soon(reminder: &EventReminder) -> String {
    let minutes = (reminder.starts_in.abs() + 30) / 60;
    let plural = if minutes == 1 { "" } else { "s" };
    match reminder.starts_in {
        seconds if seconds.abs() < 60 => "now".to_owned(),
        seconds if seconds > 0 && minutes < 60 => format!("in {minutes} minute{plural}"),
        seconds if seconds < 0 && minutes < 60 => format!("started {minutes} minute{plural} ago"),
        seconds if seconds < 0 => "under way".to_owned(),
        _ => day(reminder.local_now, reminder.local_start),
    }
}

/// `14:00–15:00`; `14:00` without duration; the end's day too if it ends on another.
fn times(reminder: &EventReminder, cycle: HourCycle) -> String {
    let start = clock(reminder.local_start, cycle);
    if reminder.local_end <= reminder.local_start {
        return start;
    }
    let end = clock(reminder.local_end, cycle);
    if reminder.local_end.div_euclid(DAY) == reminder.local_start.div_euclid(DAY) {
        format!("{start}–{end}")
    } else {
        format!(
            "{start} – {} {end}",
            day(reminder.local_now, reminder.local_end)
        )
    }
}

/// The days of an all-day occurrence: "today, all day", or "tomorrow – Wed 17 Dec".
fn days(reminder: &EventReminder) -> String {
    let first = day(reminder.local_now, reminder.local_start);
    // The end is the midnight after the last day.
    let last = (reminder.local_end - DAY).max(reminder.local_start);
    if last.div_euclid(DAY) == reminder.local_start.div_euclid(DAY) {
        format!("{first}, all day")
    } else {
        format!("{first} – {}", day(reminder.local_now, last))
    }
}

/// The local day of `local` as seen from `now`: "today", "tomorrow", "yesterday" or its date.
fn day(now: i64, local: i64) -> String {
    match local.div_euclid(DAY) - now.div_euclid(DAY) {
        0 => "today".to_owned(),
        1 => "tomorrow".to_owned(),
        -1 => "yesterday".to_owned(),
        _ => DateTime::from_timestamp(local, 0)
            .map_or_default(|time| time.format("%a %-d %b").to_string()),
    }
}

/// The wall-clock time of `local` (seconds read as if UTC), `14:00` or `2:00 PM`.
fn clock(local: i64, cycle: HourCycle) -> String {
    let pattern = match cycle {
        HourCycle::H12 => "%-I:%M %p",
        HourCycle::H23 => "%H:%M",
    };
    DateTime::from_timestamp(local, 0).map_or_default(|time| time.format(pattern).to_string())
}

fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seconds of `text` (`2026-03-10 09:00`) read as UTC.
    fn at(text: &str) -> i64 {
        chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
            .unwrap()
            .and_utc()
            .timestamp()
    }

    fn reminder(now: &str, start: &str, end: &str) -> EventReminder {
        EventReminder {
            event: 1,
            summary: Some("Planning".to_owned()),
            location: Some("Room 4".to_owned()),
            all_day: false,
            starts_in: at(start) - at(now),
            local_now: at(now),
            local_start: at(start),
            local_end: at(end),
        }
    }

    fn only(reminder: &EventReminder) -> Toast {
        let mut toasts = plan(std::slice::from_ref(reminder), true, HourCycle::H23);
        assert_eq!(toasts.len(), 1);
        toasts.remove(0)
    }

    #[test]
    fn a_reminder_shows_the_title_when_and_where() {
        let soon = reminder("2026-03-10 13:45", "2026-03-10 14:00", "2026-03-10 15:00");
        assert_eq!(
            only(&soon),
            Toast {
                title: "Planning".to_owned(),
                body: "In 15 minutes, 14:00–15:00\nRoom 4".to_owned()
            }
        );
        let one = reminder("2026-03-10 13:59", "2026-03-10 14:00", "2026-03-10 14:00");
        assert_eq!(only(&one).body, "In 1 minute, 14:00\nRoom 4");
        let now = reminder("2026-03-10 14:00", "2026-03-10 14:00", "2026-03-10 15:00");
        assert_eq!(only(&now).body, "Now, 14:00–15:00\nRoom 4");
        let begun = reminder("2026-03-10 14:05", "2026-03-10 14:00", "2026-03-10 15:00");
        assert_eq!(
            only(&begun).body,
            "Started 5 minutes ago, 14:00–15:00\nRoom 4"
        );
    }

    #[test]
    fn times_follow_the_regions_clock() {
        let lunch = reminder("2026-03-10 11:45", "2026-03-10 12:00", "2026-03-10 13:30");
        let toasts = plan(std::slice::from_ref(&lunch), true, HourCycle::H12);
        assert_eq!(toasts[0].body, "In 15 minutes, 12:00 PM–1:30 PM\nRoom 4");
        assert_eq!(clock(at("2026-03-10 00:05"), HourCycle::H12), "12:05 AM");
        assert_eq!(clock(at("2026-03-10 00:05"), HourCycle::H23), "00:05");
    }

    #[test]
    fn a_later_start_names_its_day() {
        let today = reminder("2026-03-10 09:00", "2026-03-10 14:00", "2026-03-10 15:00");
        assert_eq!(only(&today).body, "Today, 14:00–15:00\nRoom 4");
        let tomorrow = reminder("2026-03-10 20:00", "2026-03-11 09:00", "2026-03-11 10:00");
        assert_eq!(only(&tomorrow).body, "Tomorrow, 09:00–10:00\nRoom 4");
        let later = reminder("2026-03-10 09:00", "2026-03-16 22:00", "2026-03-17 01:00");
        assert_eq!(
            only(&later).body,
            "Mon 16 Mar, 22:00 – Tue 17 Mar 01:00\nRoom 4"
        );
    }

    #[test]
    fn all_day_events_name_their_days() {
        let mut birthday = reminder("2026-03-09 09:00", "2026-03-10 00:00", "2026-03-11 00:00");
        birthday.all_day = true;
        birthday.location = None;
        assert_eq!(only(&birthday).body, "Tomorrow, all day");
        let mut trip = reminder("2026-03-09 09:00", "2026-03-09 00:00", "2026-03-12 00:00");
        trip.all_day = true;
        trip.location = None;
        assert_eq!(only(&trip).body, "Today – Wed 11 Mar");
    }

    #[test]
    fn many_reminders_become_one_and_none_show_when_switched_off() {
        let one = reminder("2026-03-10 13:45", "2026-03-10 14:00", "2026-03-10 15:00");
        let mut untitled = one.clone();
        untitled.summary = Some("  ".to_owned());
        let burst = vec![
            one.clone(),
            untitled.clone(),
            one.clone(),
            one.clone(),
            one.clone(),
        ];
        assert_eq!(
            plan(&burst, true, HourCycle::H23),
            [Toast {
                title: "5 event reminders".to_owned(),
                body: "Planning, Untitled event, Planning and 2 more".to_owned()
            }]
        );
        assert_eq!(plan(&burst[..3], true, HourCycle::H23).len(), 3);
        assert_eq!(plan(&burst, false, HourCycle::H23), Vec::<Toast>::new());
        assert_eq!(plan(&[], true, HourCycle::H23), Vec::<Toast>::new());
    }

    #[test]
    fn markup_and_line_breaks_in_the_event_stay_text() {
        let mut odd = reminder("2026-03-10 13:45", "2026-03-10 14:00", "2026-03-10 15:00");
        odd.summary = Some("<b>Board</b>\r\nmeeting".to_owned());
        odd.location = Some("Room\n4".to_owned());
        let toast = only(&odd);
        assert_eq!(toast.title, "<b>Board</b>  meeting");
        assert_eq!(toast.body, "In 15 minutes, 14:00–15:00\nRoom 4");
    }
}
