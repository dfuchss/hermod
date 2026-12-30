//! The fields of the event editor and the draft they make: start and end (date and time in a
//! time zone, or whole days), the repetition, the reminder, the attendees.

use crate::date_fields::{DateField, TimeField};
use crate::dates::{self, Style};
use hermod_protocol::{EventDraft, Frequency, Repeat, RepeatEnd};
use jiff::civil::{Date, DateTime, Time};
use leptos::prelude::*;
use std::cell::RefCell;

thread_local! {
    /// The web view's name of the time zone when the window opened, and the system's own.
    static SYSTEM_ZONE: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// Takes the name the system has for its time zone (from the backend, as the window opens).
pub(crate) fn set_system_zone(system: Option<String>) {
    SYSTEM_ZONE.set(web_view_zone().zip(system));
}

/// The time zone of this computer (an IANA name), for new events.
pub(crate) fn system_zone() -> Option<String> {
    let at_start = SYSTEM_ZONE.with_borrow(Clone::clone);
    web_view_zone().map(|zone| named_by_system(zone, at_start))
}

/// The system's name for the web view's `zone`, which may be another one with the same rules;
/// `at_start` has both names when the window opened. Another zone since then keeps its name.
fn named_by_system(zone: String, at_start: Option<(String, String)>) -> String {
    match at_start {
        Some((web_view, system)) if web_view == zone => system,
        _ => zone,
    }
}

/// The time zone as the web view names it.
fn web_view_zone() -> Option<String> {
    let format = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &js_sys::Object::new());
    js_sys::Reflect::get(&format.resolved_options(), &"timeZone".into())
        .ok()?
        .as_string()
        .filter(|zone| !zone.is_empty())
}

/// Zones offered besides the system's and the event's own.
const ZONES: [&str; 12] = [
    "UTC",
    "Europe/London",
    "Europe/Berlin",
    "Europe/Helsinki",
    "America/New_York",
    "America/Chicago",
    "America/Denver",
    "America/Los_Angeles",
    "Asia/Tokyo",
    "Asia/Kolkata",
    "Asia/Singapore",
    "Australia/Sydney",
];

/// The reminders offered, in minutes before the start.
const REMINDERS: [(u32, &str); 7] = [
    (0, "At the start"),
    (5, "5 minutes before"),
    (10, "10 minutes before"),
    (15, "15 minutes before"),
    (30, "30 minutes before"),
    (60, "1 hour before"),
    (1440, "1 day before"),
];

const WEEKDAYS: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];

/// The editor's state, one signal per field.
#[derive(Clone, Copy)]
pub(crate) struct DraftForm {
    pub summary: RwSignal<String>,
    pub location: RwSignal<String>,
    pub description: RwSignal<String>,
    pub calendar: RwSignal<i64>,
    all_day: RwSignal<bool>,
    start_date: RwSignal<String>,
    start_time: RwSignal<String>,
    end_date: RwSignal<String>,
    end_time: RwSignal<String>,
    /// Empty: floating time.
    time_zone: RwSignal<String>,
    /// The repeat rule's fields (behind one handle, so the form stays small to copy).
    repeat: StoredValue<RepeatForm>,
    /// `none` or minutes.
    reminder: RwSignal<String>,
    /// The attendees as an address field holds them (`Name <address>, …`).
    pub attendees: RwSignal<String>,
}

/// The repeat rule's fields of [`DraftForm`].
#[derive(Clone, Copy)]
struct RepeatForm {
    /// `none`, `custom` (a rule the editor cannot show, kept), `daily`, `weekly`, ….
    frequency: RwSignal<String>,
    interval: RwSignal<String>,
    weekdays: RwSignal<Vec<u8>>,
    /// `never`, `until` or `count`.
    end_kind: RwSignal<String>,
    until: RwSignal<String>,
    count: RwSignal<String>,
}

fn split(text: &str) -> (String, String) {
    match text.split_once('T') {
        Some((date, time)) => (date.to_owned(), time.chars().take(5).collect()),
        None => (text.to_owned(), String::new()),
    }
}

fn frequency_name(frequency: Frequency) -> &'static str {
    match frequency {
        Frequency::Daily => "daily",
        Frequency::Weekly => "weekly",
        Frequency::Monthly => "monthly",
        Frequency::Yearly => "yearly",
    }
}

impl DraftForm {
    fn rule(self) -> RepeatForm {
        self.repeat.get_value()
    }

    pub(crate) fn new(draft: &EventDraft) -> Self {
        let (start_date, start_time) = split(&draft.start);
        let (end_date, end_time) = split(&draft.end);
        let repeat = draft.repeat.as_ref();
        let frequency = match repeat {
            Some(repeat) => frequency_name(repeat.frequency),
            None if draft.custom_repeat => "custom",
            None => "none",
        };
        let (end_kind, until, count) = match repeat.map(|repeat| &repeat.end) {
            Some(RepeatEnd::Until(day)) => ("until", day.clone(), "10".to_owned()),
            Some(RepeatEnd::Count(count)) => ("count", String::new(), count.to_string()),
            _ => ("never", String::new(), "10".to_owned()),
        };
        Self {
            summary: RwSignal::new(draft.summary.clone()),
            location: RwSignal::new(draft.location.clone()),
            description: RwSignal::new(draft.description.clone()),
            calendar: RwSignal::new(draft.calendar),
            all_day: RwSignal::new(draft.all_day),
            start_date: RwSignal::new(start_date),
            start_time: RwSignal::new(if start_time.is_empty() {
                "09:00".to_owned()
            } else {
                start_time
            }),
            end_date: RwSignal::new(end_date),
            end_time: RwSignal::new(if end_time.is_empty() {
                "10:00".to_owned()
            } else {
                end_time
            }),
            time_zone: RwSignal::new(draft.time_zone.clone().unwrap_or_default()),
            repeat: StoredValue::new(RepeatForm {
                frequency: RwSignal::new(frequency.to_owned()),
                interval: RwSignal::new(repeat.map_or(1, |repeat| repeat.interval).to_string()),
                weekdays: RwSignal::new(
                    repeat.map_or_else(Vec::new, |repeat| repeat.weekdays.clone()),
                ),
                end_kind: RwSignal::new(end_kind.to_owned()),
                until: RwSignal::new(until),
                count: RwSignal::new(count),
            }),
            reminder: RwSignal::new(
                draft
                    .reminder_minutes
                    .map_or_else(|| "none".to_owned(), |minutes| minutes.to_string()),
            ),
            attendees: RwSignal::new(crate::recipients::people_text(&draft.attendees)),
        }
    }

    /// The draft the fields describe, or what is wrong with them.
    pub(crate) fn draft(self) -> Result<EventDraft, String> {
        let all_day = self.all_day.get_untracked();
        let (start, end) = if all_day {
            (
                self.start_date.get_untracked(),
                self.end_date.get_untracked(),
            )
        } else {
            (
                format!(
                    "{}T{}",
                    self.start_date.get_untracked(),
                    self.start_time.get_untracked()
                ),
                format!(
                    "{}T{}",
                    self.end_date.get_untracked(),
                    self.end_time.get_untracked()
                ),
            )
        };
        check_span(all_day, &start, &end)?;
        let frequency = self.rule().frequency.get_untracked();
        Ok(EventDraft {
            calendar: self.calendar.get_untracked(),
            summary: self.summary.get_untracked().trim().to_owned(),
            location: self.location.get_untracked().trim().to_owned(),
            description: self.description.get_untracked().trim().to_owned(),
            all_day,
            start,
            end,
            time_zone: Some(self.time_zone.get_untracked())
                .filter(|zone| !all_day && !zone.is_empty()),
            repeat: self.repeat()?,
            custom_repeat: frequency == "custom",
            reminder_minutes: self.reminder.get_untracked().parse().ok(),
            attendees: crate::recipients::people(&self.attendees.get_untracked()),
        })
    }

    fn repeat(self) -> Result<Option<Repeat>, String> {
        let frequency = match self.rule().frequency.get_untracked().as_str() {
            "daily" => Frequency::Daily,
            "weekly" => Frequency::Weekly,
            "monthly" => Frequency::Monthly,
            "yearly" => Frequency::Yearly,
            _ => return Ok(None),
        };
        let interval: u32 = self
            .rule()
            .interval
            .get_untracked()
            .trim()
            .parse()
            .ok()
            .filter(|interval| (1..=999).contains(interval))
            .ok_or("Repeat every 1 to 999 days, weeks, months or years.")?;
        let end = match self.rule().end_kind.get_untracked().as_str() {
            "until" => {
                let day = self.rule().until.get_untracked();
                day.parse::<Date>()
                    .map_err(|_| "Pick the last day of the repetition.".to_owned())?;
                RepeatEnd::Until(day)
            }
            "count" => RepeatEnd::Count(
                self.rule()
                    .count
                    .get_untracked()
                    .trim()
                    .parse()
                    .ok()
                    .filter(|count| (1..=999).contains(count))
                    .ok_or("Repeat 1 to 999 times.")?,
            ),
            _ => RepeatEnd::Never,
        };
        let weekdays = if frequency == Frequency::Weekly {
            self.rule().weekdays.get_untracked()
        } else {
            Vec::new()
        };
        Ok(Some(Repeat {
            frequency,
            interval,
            weekdays,
            end,
        }))
    }
}

/// Whether the event ends after it starts.
fn check_span(all_day: bool, start: &str, end: &str) -> Result<(), String> {
    if all_day {
        let first: Date = start
            .parse()
            .map_err(|_| "Pick the first day.".to_owned())?;
        let last: Date = end.parse().map_err(|_| "Pick the last day.".to_owned())?;
        return (last >= first)
            .then_some(())
            .ok_or_else(|| "The last day is before the first.".to_owned());
    }
    let start: DateTime = start
        .parse()
        .map_err(|_| "Pick a start date and time.".to_owned())?;
    let end: DateTime = end
        .parse()
        .map_err(|_| "Pick an end date and time.".to_owned())?;
    (end >= start)
        .then_some(())
        .ok_or_else(|| "The event ends before it starts.".to_owned())
}

/// When the event is, in words (`Tue 3 March 2026, 18:00–19:30`).
pub(crate) fn draft_summary(draft: &EventDraft) -> String {
    let day = |text: &str| {
        text.get(..10)
            .and_then(|date| date.parse::<Date>().ok())
            .and_then(|date| date.to_zoned_datetime(jiff::tz::TimeZone::UTC).ok())
            .map_or_else(
                || text.to_owned(),
                |date| dates::format(Style::WEEKDAY_DATE, date.timestamp().as_second()),
            )
    };
    let time = |text: &str| {
        text.split_once('T').map_or_else(String::new, |(_, time)| {
            time.parse::<Time>().map_or_else(
                |_| time.to_owned(),
                |time| {
                    let seconds = i64::from(time.hour()) * 3_600 + i64::from(time.minute()) * 60;
                    dates::format(Style::TIME, seconds)
                },
            )
        })
    };
    if draft.all_day {
        return if draft.start == draft.end {
            format!("{}, all day", day(&draft.start))
        } else {
            format!("{} – {}", day(&draft.start), day(&draft.end))
        };
    }
    let zone = draft
        .time_zone
        .as_deref()
        .map_or_else(String::new, |zone| format!(" ({zone})"));
    if draft.start.get(..10) == draft.end.get(..10) {
        format!(
            "{}, {}–{}{zone}",
            day(&draft.start),
            time(&draft.start),
            time(&draft.end)
        )
    } else {
        format!(
            "{}, {} – {}, {}{zone}",
            day(&draft.start),
            time(&draft.start),
            day(&draft.end),
            time(&draft.end)
        )
    }
}

/// Moves the end with the start, keeping the event's length (or one hour if it was negative).
fn follow_start(form: DraftForm, old_start: Option<DateTime>) {
    let parse = |date: RwSignal<String>, time: RwSignal<String>| {
        let date: Date = date.get_untracked().parse().ok()?;
        let time: Time = time.get_untracked().parse().ok()?;
        Some(date.to_datetime(time))
    };
    let (Some(old_start), Some(start), Some(end)) = (
        old_start,
        parse(form.start_date, form.start_time),
        parse(form.end_date, form.end_time),
    ) else {
        return;
    };
    let length = old_start.until(end).ok().filter(jiff::Span::is_positive);
    let new_end = length.map_or_else(
        || start.checked_add(jiff::Span::new().hours(1)),
        |length| start.checked_add(length),
    );
    if let Ok(new_end) = new_end {
        form.end_date.set(new_end.date().to_string());
        form.end_time
            .set(new_end.time().strftime("%H:%M").to_string());
    }
}

#[component]
pub(crate) fn TimeFields(form: DraftForm) -> impl IntoView {
    let start_before = move || {
        let date: Date = form.start_date.get_untracked().parse().ok()?;
        let time: Time = form.start_time.get_untracked().parse().ok()?;
        Some(date.to_datetime(time))
    };
    let set_start = move |date: Option<String>, time: Option<String>| {
        let before = start_before();
        if let Some(date) = date {
            form.start_date.set(date);
        }
        if let Some(time) = time {
            form.start_time.set(time);
        }
        follow_start(form, before);
    };
    view! {
        <div class="event-times">
            <div class="event-time-row">
                <span class="event-time-label">"Starts"</span>
                <DateField label="Start date" value=form.start_date
                    on_change=move |date: String| set_start(Some(date), None) />
                <Show when=move || !form.all_day.get()>
                    <TimeField label="Start time" value=form.start_time
                        on_change=move |time: String| set_start(None, Some(time)) />
                </Show>
            </div>
            <div class="event-time-row">
                <span class="event-time-label">"Ends"</span>
                <DateField label="End date" value=form.end_date
                    on_change=move |date: String| form.end_date.set(date) />
                <Show when=move || !form.all_day.get()>
                    <TimeField label="End time" value=form.end_time
                        on_change=move |time: String| form.end_time.set(time) />
                </Show>
            </div>
            <div class="event-time-row">
                <label class="check-row"><input type="checkbox" bind:checked=form.all_day />"All day"</label>
                <Show when=move || !form.all_day.get()>
                    <ZoneChoice zone=form.time_zone />
                </Show>
            </div>
        </div>
    }
}

#[component]
fn ZoneChoice(zone: RwSignal<String>) -> impl IntoView {
    let mut zones: Vec<String> = Vec::new();
    for candidate in system_zone()
        .into_iter()
        .chain(Some(zone.get_untracked()).filter(|zone| !zone.is_empty()))
        .chain(ZONES.iter().map(|zone| (*zone).to_owned()))
    {
        if !zones.contains(&candidate) {
            zones.push(candidate);
        }
    }
    let current = zone.get_untracked();
    view! {
        <select class="zone-choice" aria-label="Time zone" on:change=move |event| zone.set(event_target_value(&event))>
            <option value="" selected=current.is_empty()>"Floating (same clock time everywhere)"</option>
            {zones.into_iter().map(|name| {
                let selected = name == current;
                view! { <option value=name.clone() selected=selected>{name.replace('_', " ")}</option> }
            }).collect_view()}
        </select>
    }
}

#[component]
pub(crate) fn RepeatFields(form: DraftForm) -> impl IntoView {
    let frequency = form.rule().frequency;
    let current = frequency.get_untracked();
    let custom = current == "custom";
    let option = move |value: &'static str, label: &'static str| {
        view! { <option value=value selected=current == value>{label}</option> }
    };
    let repeating = move || !matches!(frequency.get().as_str(), "none" | "custom");
    view! {
        <div class="event-repeat">
            <label>
                "Repeat"
                <select on:change=move |event| frequency.set(event_target_value(&event))>
                    {option("none", "Does not repeat")}
                    {custom.then(|| option("custom", "Custom rule (kept as it is)"))}
                    {option("daily", "Daily")}
                    {option("weekly", "Weekly")}
                    {option("monthly", "Monthly")}
                    {option("yearly", "Yearly")}
                </select>
            </label>
            <Show when=repeating>
                <RepeatDetails form />
            </Show>
        </div>
    }
}

#[component]
fn RepeatDetails(form: DraftForm) -> impl IntoView {
    let unit = move || match form.rule().frequency.get().as_str() {
        "daily" => "days",
        "weekly" => "weeks",
        "monthly" => "months",
        _ => "years",
    };
    let end_kind = form.rule().end_kind;
    let current = end_kind.get_untracked();
    view! {
        <div class="repeat-details">
            <label class="inline-field">"Every" <input class="narrow" type="number" min="1" max="999" bind:value=form.rule().interval /> {unit}</label>
            <Show when=move || form.rule().frequency.get() == "weekly">
                <WeekdayChoice weekdays=form.rule().weekdays />
            </Show>
            <div class="inline-field">
                "Ends"
                <select on:change=move |event| end_kind.set(event_target_value(&event))>
                    <option value="never" selected=current == "never">"Never"</option>
                    <option value="until" selected=current == "until">"On"</option>
                    <option value="count" selected=current == "count">"After"</option>
                </select>
                <Show when=move || end_kind.get() == "until">
                    <DateField label="Last day" value=form.rule().until
                        on_change=move |day: String| form.rule().until.set(day) />
                </Show>
                <Show when=move || end_kind.get() == "count">
                    <input class="narrow" type="number" min="1" max="999" aria-label="Occurrences" bind:value=form.rule().count />
                    "times"
                </Show>
            </div>
        </div>
    }
}

#[component]
fn WeekdayChoice(weekdays: RwSignal<Vec<u8>>) -> impl IntoView {
    view! {
        <div class="weekday-choice" role="group" aria-label="On these days">
            {(0_u8..7).map(|day| {
                let pressed = move || weekdays.with(|days| days.contains(&day));
                let toggle = move |_| weekdays.update(|days| {
                    if let Some(index) = days.iter().position(|known| *known == day) {
                        days.remove(index);
                    } else {
                        days.push(day);
                        days.sort_unstable();
                    }
                });
                view! {
                    <button type="button" aria-pressed=move || pressed().to_string() on:click=toggle>
                        {WEEKDAYS[usize::from(day)]}
                    </button>
                }
            }).collect_view()}
        </div>
    }
}

#[component]
pub(crate) fn ReminderField(form: DraftForm) -> impl IntoView {
    let current = form.reminder.get_untracked();
    let known = current == "none"
        || REMINDERS
            .iter()
            .any(|(minutes, _)| minutes.to_string() == current);
    view! {
        <label>
            "Reminder"
            <select on:change=move |event| form.reminder.set(event_target_value(&event))>
                <option value="none" selected=current == "none">"None"</option>
                {REMINDERS.iter().map(|(minutes, label)| {
                    let value = minutes.to_string();
                    let selected = value == current;
                    view! { <option value=value selected=selected>{*label}</option> }
                }).collect_view()}
                {(!known).then(|| view! { <option value=current.clone() selected=true>{format!("{current} minutes before")}</option> })}
            </select>
        </label>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_must_not_end_before_it_starts() {
        assert!(check_span(false, "2026-03-02T18:00", "2026-03-02T19:00").is_ok());
        assert!(check_span(false, "2026-03-02T18:00", "2026-03-02T17:00").is_err());
        assert!(check_span(true, "2026-03-02", "2026-03-02").is_ok());
        assert!(check_span(true, "2026-03-03", "2026-03-02").is_err());
        assert!(check_span(false, "2026-03-02T", "2026-03-02T19:00").is_err());
    }

    #[test]
    fn a_new_event_gets_the_systems_name_of_its_time_zone() {
        let at_start = Some(("Arctic/Longyearbyen".to_owned(), "Europe/Berlin".to_owned()));
        let named = |zone: &str, at_start| named_by_system(zone.to_owned(), at_start);
        assert_eq!(
            named("Arctic/Longyearbyen", at_start.clone()),
            "Europe/Berlin"
        );
        // The computer went elsewhere since the window opened.
        assert_eq!(named("Asia/Tokyo", at_start), "Asia/Tokyo");
        assert_eq!(named("Europe/Berlin", None), "Europe/Berlin");
    }

    #[test]
    fn the_summary_reads_like_a_date() {
        let draft = EventDraft {
            calendar: 1,
            summary: String::new(),
            location: String::new(),
            description: String::new(),
            all_day: false,
            start: "2026-03-03T18:00".to_owned(),
            end: "2026-03-03T19:30".to_owned(),
            time_zone: Some("Europe/Berlin".to_owned()),
            repeat: None,
            custom_repeat: false,
            reminder_minutes: None,
            attendees: Vec::new(),
        };
        assert_eq!(
            draft_summary(&draft),
            "Tue 3 March 2026, 18:00–19:30 (Europe/Berlin)"
        );
        // The times are parsed and formatted, not copied from the fields.
        let with_seconds = EventDraft {
            start: "2026-03-03T09:05:00".to_owned(),
            end: "2026-03-04T10:00:30".to_owned(),
            time_zone: None,
            ..draft
        };
        assert_eq!(
            draft_summary(&with_seconds),
            "Tue 3 March 2026, 09:05 – Wed 4 March 2026, 10:00"
        );
    }
}
