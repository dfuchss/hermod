//! What Hermod reads from an iCalendar object (RFC 5545) with `calcard`: its UID and the
//! occurrences of its events in a time window, for the agenda.
//!
//! `calcard` expands the recurrences (RRULE, RDATE, EXDATE, overrides by RECURRENCE-ID) and
//! maps VTIMEZONE definitions to IANA zones by their TZID. Some of its habits are corrected
//! here:
//! - it matches an override to its instance only if both have the same SEQUENCE, which
//!   organizers rarely keep (the override would show next to the instance it replaces), so
//!   SEQUENCE is dropped before expanding;
//! - an instance at a local time that does not exist or exists twice (daylight saving time
//!   changes) comes back as a floating time; it is placed in its zone here, a nonexistent time
//!   moved forward by the gap (RFC 5545, 3.3.5);
//! - it leaves the instances of a series that starts in UTC floating; they are placed in UTC;
//! - it ends an event with a start time but neither DTEND nor DURATION at midnight; it ends
//!   where it starts;
//! - it compares an UNTIL in UTC with the local times of a series in a zone, as if UNTIL were
//!   local; UNTIL is turned into the local time first;
//! - it drops a single event whose DTSTART or DTEND does not exist or exists twice in its zone;
//!   such a time is given in UTC instead.
//!
//! The expansion is bounded: objects over [`MAX_OBJECT_BYTES`] or with more recurring events
//! than [`MAX_RECURRING_EVENTS`] are not expanded, the recurrence rules of an object together
//! yield at most [`ITERATION_LIMIT`] instances (counted from DTSTART), and at most
//! [`MAX_OCCURRENCES`] occurrences in the window are kept.

use calcard::common::PartialDateTime;
use calcard::common::timezone::Tz;
use calcard::icalendar::dates::{CalendarEvent, TimeOrDelta};
use calcard::icalendar::timezone::TzResolver;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarEntry, ICalendarParameterName,
    ICalendarProperty, ICalendarValue,
};
use chrono::{DateTime, LocalResult, NaiveDateTime, TimeDelta, TimeZone};
use hermod_store::Occurrence;

/// Larger objects are stored, but not expanded.
pub(crate) const MAX_OBJECT_BYTES: usize = 512 * 1024;
/// Objects with more events that have a recurrence rule are stored, but not expanded.
pub(crate) const MAX_RECURRING_EVENTS: usize = 16;
/// Instances the recurrence rules of one object may yield, from DTSTART on.
pub(crate) const ITERATION_LIMIT: usize = 50_000;
/// Occurrences of one object kept in the window.
pub(crate) const MAX_OCCURRENCES: usize = 3_000;

const DAY: i64 = 86_400;

/// The expansion window around `now` (UTC seconds): a year back, two years ahead.
pub(crate) fn window_around(now: i64) -> (i64, i64) {
    (now - 366 * DAY, now + 731 * DAY)
}

/// The window is expanded anew once its end is this close (the agenda moves with the days).
pub(crate) const WINDOW_RENEWAL: i64 = 7 * DAY;

/// What was read from one calendar object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReadObject {
    pub(crate) uid: Option<String>,
    /// By start.
    pub(crate) occurrences: Vec<Occurrence>,
    /// No readable iCalendar, or too large or too complex to expand.
    pub(crate) unreadable: bool,
    /// More occurrences than [`MAX_OCCURRENCES`]: the first ones are kept.
    pub(crate) truncated: bool,
}

/// Reads `text` and expands its events in `window` (UTC seconds, half-open).
pub(crate) fn read(text: &str, window: (i64, i64)) -> ReadObject {
    if text.len() > MAX_OBJECT_BYTES {
        return ReadObject {
            unreadable: true,
            ..ReadObject::default()
        };
    }
    let Ok(mut calendar) = ICalendar::parse(text) else {
        return ReadObject {
            unreadable: true,
            ..ReadObject::default()
        };
    };
    let uid = uid_of(&calendar);
    let recurring = calendar
        .components
        .iter()
        .filter(|component| component.has_property(&ICalendarProperty::Rrule))
        .count();
    if recurring > MAX_RECURRING_EVENTS {
        return ReadObject {
            uid,
            unreadable: true,
            ..ReadObject::default()
        };
    }
    prepare(&mut calendar);
    let (occurrences, truncated) = expand(&calendar, window);
    ReadObject {
        uid,
        occurrences,
        unreadable: false,
        truncated,
    }
}

/// Rewrites what `calcard` would expand wrongly (see the module documentation).
fn prepare(calendar: &mut ICalendar) {
    for component in &mut calendar.components {
        component
            .entries
            .retain(|entry| entry.name != ICalendarProperty::Sequence);
    }
    let edits: Vec<(usize, usize, ICalendarValue)> = {
        let zones = calendar.build_tz_resolver();
        calendar
            .components
            .iter()
            .enumerate()
            .filter(|(_, component)| component.component_type == ICalendarComponentType::VEvent)
            .flat_map(|(index, component)| {
                edits_of(component, &zones)
                    .into_iter()
                    .map(move |(entry, value)| (index, entry, value))
            })
            .collect()
    };
    for (component, entry, value) in edits {
        if let Some(entry) = calendar
            .components
            .get_mut(component)
            .and_then(|component| component.entries.get_mut(entry))
        {
            entry
                .params
                .retain(|parameter| parameter.name != ICalendarParameterName::Tzid);
            entry.values = vec![value];
        }
    }
}

/// The new values of an event's properties (by entry index): an UNTIL in UTC as the local time
/// of DTSTART's zone (`calcard` compares it with the instances' local times), and a DTSTART or
/// DTEND of a single event at a local time that does not exist or exists twice in its zone in
/// UTC (`calcard` drops such an event).
fn edits_of(
    component: &ICalendarComponent,
    zones: &TzResolver<&str>,
) -> Vec<(usize, ICalendarValue)> {
    let start_zone = component
        .property(&ICalendarProperty::Dtstart)
        .and_then(|entry| entry_zone(entry, zones));
    let recurring = component.has_property(&ICalendarProperty::Rrule)
        || component.has_property(&ICalendarProperty::Rdate);
    component
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let value = match (&entry.name, entry.values.first()?) {
                (ICalendarProperty::Rrule, ICalendarValue::RecurrenceRule(rule)) => {
                    let until = local_until(rule.until.as_ref()?, start_zone?)?;
                    let mut rule = rule.clone();
                    rule.until = Some(until);
                    ICalendarValue::RecurrenceRule(rule)
                }
                (
                    ICalendarProperty::Dtstart | ICalendarProperty::Dtend,
                    ICalendarValue::PartialDateTime(time),
                ) if !recurring => ICalendarValue::PartialDateTime(Box::new(unplaceable_in_utc(
                    time,
                    entry_zone(entry, zones)?,
                )?)),
                _ => return None,
            };
            Some((index, value))
        })
        .collect()
}

/// An UNTIL with a UTC offset as the local time in `zone`; None if it has no offset.
fn local_until(until: &PartialDateTime, zone: Tz) -> Option<PartialDateTime> {
    if !until.has_zone() {
        return None;
    }
    let until = until.to_date_time()?;
    let offset = TimeDelta::seconds(i64::from(until.offset?.local_minus_utc()));
    let instant = (until.date_time - offset).and_utc();
    let local = instant.with_timezone(&zone).naive_local();
    Some(PartialDateTime::from_naive_timestamp(
        local.and_utc().timestamp(),
    ))
}

/// A local time that does not exist or exists twice in `zone` as its instant in UTC (see
/// [`in_zone`]); None for any other time.
fn unplaceable_in_utc(time: &PartialDateTime, zone: Tz) -> Option<PartialDateTime> {
    if !time.has_time() || time.has_zone() {
        return None;
    }
    let local = time.to_date_time()?.date_time;
    if zone.from_local_datetime(&local).single().is_some() {
        return None;
    }
    Some(PartialDateTime::from_utc_timestamp(
        in_zone(zone, &local)?.timestamp(),
    ))
}

/// The UID of the object's first event (or other component with one).
pub(crate) fn uid_of(calendar: &ICalendar) -> Option<String> {
    calendar
        .components
        .iter()
        .filter(|component| component.component_type == ICalendarComponentType::VEvent)
        .chain(calendar.components.iter())
        .find_map(ICalendarComponent::uid)
        .map(str::trim)
        .filter(|uid| !uid.is_empty())
        .map(str::to_owned)
}

/// One occurrence of a stored object, as editing needs it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Instance {
    /// The component that describes it: an override (with RECURRENCE-ID) or the master.
    pub(crate) component: usize,
    /// The RECURRENCE-ID that names it (RFC 5545, 3.8.4.4), written like the series' DTSTART;
    /// None for an event that does not repeat.
    pub(crate) recurrence_id: Option<ICalendarEntry>,
    /// Its original start as the series' wall clock (UTC for a series in UTC).
    pub(crate) nominal_start: NaiveDateTime,
}

/// The occurrence of the object starting at `start` (as stored: UTC seconds, or with
/// `floating` wall-clock seconds); None if it has none there.
pub(crate) fn instance_at(text: &str, start: i64, floating: bool) -> Option<Instance> {
    let original = ICalendar::parse(text).ok()?;
    let mut calendar = original.clone();
    prepare(&mut calendar);
    let zones = calendar.build_tz_resolver();
    let expansion = calendar.expand_dates(Tz::Floating, ITERATION_LIMIT);
    expansion.events.iter().find_map(|event| {
        let index = usize::try_from(event.comp_id).ok()?;
        let component = calendar.components.get(index)?;
        let found = (component.component_type == ICalendarComponentType::VEvent)
            .then(|| occurrence(component, &zones, event))
            .flatten()?;
        if found.start != start || found.floating != floating {
            return None;
        }
        let nominal_start = event.start.naive_local();
        let described = original.components.get(index)?;
        let recurrence_id = match described.property(&ICalendarProperty::RecurrenceId) {
            Some(entry) => Some(entry.clone()),
            None if is_recurring(described) => recurrence_id_for(described, nominal_start),
            None => None,
        };
        Some(Instance {
            component: index,
            recurrence_id,
            nominal_start,
        })
    })
}

pub(crate) fn is_recurring(component: &ICalendarComponent) -> bool {
    component.has_property(&ICalendarProperty::Rrule)
        || component.has_property(&ICalendarProperty::Rdate)
}

/// A RECURRENCE-ID for the instance of the master that starts at `nominal` (its wall clock):
/// a date, a UTC time, or a local time with DTSTART's TZID, like DTSTART.
pub(crate) fn recurrence_id_for(
    master: &ICalendarComponent,
    nominal: NaiveDateTime,
) -> Option<ICalendarEntry> {
    let start = master.property(&ICalendarProperty::Dtstart)?;
    let value = start.values.first()?.as_partial_date_time()?;
    let seconds = nominal.and_utc().timestamp();
    let id = if !value.has_time() {
        PartialDateTime::from_date_timestamp(seconds)
    } else if value.has_zone() {
        PartialDateTime::from_utc_timestamp(seconds)
    } else {
        PartialDateTime::from_naive_timestamp(seconds)
    };
    Some(
        ICalendarEntry::new(ICalendarProperty::RecurrenceId)
            .with_params(
                start
                    .params
                    .iter()
                    .filter(|parameter| {
                        matches!(
                            parameter.name,
                            ICalendarParameterName::Tzid | ICalendarParameterName::Value
                        )
                    })
                    .cloned()
                    .collect(),
            )
            .with_value(id),
    )
}

/// Which instance of a series a RECURRENCE-ID names, however it is written.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RecurrenceTime {
    /// It has a time of day (else it is a date).
    timed: bool,
    local: NaiveDateTime,
    /// The UTC seconds of a time in UTC or in a known zone.
    instant: Option<i64>,
}

impl RecurrenceTime {
    /// Whether both name the same instance: the same instant, whatever zone each is written
    /// in, else (a date, a floating time, an unknown zone) the same local time.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.timed == other.timed
            && match (self.instant, other.instant) {
                (Some(mine), Some(theirs)) => mine == theirs,
                _ => self.local == other.local,
            }
    }
}

/// What the RECURRENCE-ID of `component`, an event of `calendar`, names; None without a
/// readable one.
pub(crate) fn recurrence_time(
    calendar: &ICalendar,
    component: &ICalendarComponent,
) -> Option<RecurrenceTime> {
    let entry = component.property(&ICalendarProperty::RecurrenceId)?;
    let value = entry.values.first()?.as_partial_date_time()?;
    let time = value.to_date_time()?;
    let local = time.date_time;
    let timed = value.has_time();
    let instant = if !timed {
        None
    } else if let Some(offset) = time.offset {
        let offset = TimeDelta::seconds(i64::from(offset.local_minus_utc()));
        Some((local - offset).and_utc().timestamp())
    } else {
        let zones = calendar.build_tz_resolver();
        entry_zone(entry, &zones)
            .and_then(|zone| in_zone(zone, &local))
            .map(|time| time.timestamp())
    };
    Some(RecurrenceTime {
        timed,
        local,
        instant,
    })
}

/// The event occurrences overlapping `window`, by start, and whether there were more than
/// [`MAX_OCCURRENCES`].
fn expand(calendar: &ICalendar, window: (i64, i64)) -> (Vec<Occurrence>, bool) {
    let zones = calendar.build_tz_resolver();
    let expansion = calendar.expand_dates(Tz::Floating, ITERATION_LIMIT);
    // Floating times read as UTC: let them in a day early and late, whatever the zone.
    let loose = (window.0 - DAY, window.1 + DAY);
    let mut occurrences: Vec<Occurrence> = expansion
        .events
        .iter()
        .filter_map(|event| {
            let component = calendar
                .components
                .get(usize::try_from(event.comp_id).ok()?)?;
            (component.component_type == ICalendarComponentType::VEvent)
                .then(|| occurrence(component, &zones, event))
                .flatten()
        })
        .filter(|occurrence| {
            let (start, end) = if occurrence.floating { loose } else { window };
            overlaps(occurrence, start, end)
        })
        .collect();
    occurrences.sort_by_key(|occurrence| (occurrence.start, occurrence.end));
    occurrences.dedup();
    let truncated = occurrences.len() > MAX_OCCURRENCES;
    occurrences.truncate(MAX_OCCURRENCES);
    (occurrences, truncated)
}

/// An occurrence with the event component that describes it, for its alarms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Described {
    /// The component's index: an override (with RECURRENCE-ID) or the master.
    pub(crate) component: usize,
    pub(crate) occurrence: Occurrence,
    /// Which instance of a series it is: its RECURRENCE-ID (or the start the rule gives it) as
    /// the series' wall clock in seconds; None for an event that does not repeat.
    pub(crate) recurrence: Option<i64>,
}

/// The event occurrences overlapping `window` (as [`read`] bounds and corrects them), by
/// start, each with its component, and the object as expanded (its components keep their
/// indexes and alarms). None for an object [`read`] would call unreadable.
pub(crate) fn described(text: &str, window: (i64, i64)) -> Option<(ICalendar, Vec<Described>)> {
    if text.len() > MAX_OBJECT_BYTES {
        return None;
    }
    let mut calendar = ICalendar::parse(text).ok()?;
    let recurring = calendar
        .components
        .iter()
        .filter(|component| component.has_property(&ICalendarProperty::Rrule))
        .count();
    if recurring > MAX_RECURRING_EVENTS {
        return None;
    }
    prepare(&mut calendar);
    let found = described_in(&calendar, window);
    Some((calendar, found))
}

fn described_in(calendar: &ICalendar, window: (i64, i64)) -> Vec<Described> {
    let zones = calendar.build_tz_resolver();
    let expansion = calendar.expand_dates(Tz::Floating, ITERATION_LIMIT);
    let loose = (window.0 - DAY, window.1 + DAY);
    let mut found: Vec<Described> = expansion
        .events
        .iter()
        .filter_map(|event| {
            let index = usize::try_from(event.comp_id).ok()?;
            let component = calendar.components.get(index)?;
            if component.component_type != ICalendarComponentType::VEvent {
                return None;
            }
            let occurrence = occurrence(component, &zones, event)?;
            let (start, end) = if occurrence.floating { loose } else { window };
            if !overlaps(&occurrence, start, end) {
                return None;
            }
            let recurrence = match component.property(&ICalendarProperty::RecurrenceId) {
                Some(entry) => entry
                    .values
                    .first()
                    .and_then(ICalendarValue::as_partial_date_time)
                    .and_then(PartialDateTime::to_date_time)
                    .map(|time| time.date_time.and_utc().timestamp()),
                None if is_recurring(component) => {
                    Some(event.start.naive_local().and_utc().timestamp())
                }
                None => None,
            };
            Some(Described {
                component: index,
                occurrence,
                recurrence,
            })
        })
        .take(MAX_OCCURRENCES)
        .collect();
    found.sort_by_key(|described| (described.occurrence.start, described.occurrence.end));
    found
}

/// Whether the occurrence overlaps `start..end`; one without duration counts at its start.
pub(crate) fn overlaps(occurrence: &Occurrence, start: i64, end: i64) -> bool {
    occurrence.start < end
        && (occurrence.end > start
            || (occurrence.end == occurrence.start && occurrence.start >= start))
}

type Expanded = CalendarEvent<DateTime<Tz>, TimeOrDelta<DateTime<Tz>, TimeDelta>>;

fn occurrence(
    component: &ICalendarComponent,
    zones: &TzResolver<&str>,
    event: &Expanded,
) -> Option<Occurrence> {
    let start_entry = component.property(&ICalendarProperty::Dtstart);
    let all_day = start_entry
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_partial_date_time)
        .is_some_and(|date| !date.has_time());
    // `calcard` leaves the instances of a series starting in UTC (`Z`) floating: they are UTC.
    let in_utc = start_entry
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_partial_date_time)
        .is_some_and(PartialDateTime::has_zone);
    let zone = start_entry
        .and_then(|entry| entry_zone(entry, zones))
        .or(in_utc.then_some(Tz::UTC));
    let start = placed(event.start, zone);
    let floating = start.timezone().is_floating();
    // A start with a time but neither DTEND nor DURATION is the end (RFC 5545, 3.6.1);
    // `calcard` would end it at midnight.
    let open_ended = !all_day
        && !component.has_property(&ICalendarProperty::Dtend)
        && !component.has_property(&ICalendarProperty::Duration);
    let end = match event.end {
        _ if open_ended => start,
        TimeOrDelta::Time(end) => placed(end, zone),
        TimeOrDelta::Delta(duration) => start.checked_add_signed(duration)?,
    };
    let start = seconds(start, floating, zone);
    let end = seconds(end, floating, zone).max(start);
    Some(Occurrence {
        start,
        end,
        floating,
        all_day,
        summary: text(component, &ICalendarProperty::Summary),
        location: text(component, &ICalendarProperty::Location),
        status: text(component, &ICalendarProperty::Status).map(|status| status.to_uppercase()),
    })
}

/// The zones of the DTSTART and the end of the component at `index`, where a TZID names one;
/// the end's is DTEND's, or the start's without a DTEND.
pub(crate) fn start_and_end_zones(calendar: &ICalendar, index: usize) -> (Option<Tz>, Option<Tz>) {
    let zones = calendar.build_tz_resolver();
    let Some(component) = calendar.components.get(index) else {
        return (None, None);
    };
    let zone = |property| {
        component
            .property(&property)
            .map(|entry| entry_zone(entry, &zones))
    };
    let start = zone(ICalendarProperty::Dtstart).flatten();
    let end = zone(ICalendarProperty::Dtend).unwrap_or(start);
    (start, end)
}

/// The zone of a date-time property's TZID, if it names one.
fn entry_zone(entry: &ICalendarEntry, zones: &TzResolver<&str>) -> Option<Tz> {
    entry
        .tz_id()
        .and_then(|id| zones.resolve(id))
        .filter(|zone| !zone.is_floating())
}

/// A time `calcard` left floating although its component has a zone (a local time that does
/// not exist or exists twice there), placed in that zone.
fn placed(time: DateTime<Tz>, zone: Option<Tz>) -> DateTime<Tz> {
    match zone {
        Some(zone) if time.timezone().is_floating() => {
            in_zone(zone, &time.naive_local()).unwrap_or(time)
        }
        _ => time,
    }
}

/// The local time in `zone`: the earlier of two, or moved forward by the gap of a time that
/// does not exist (the gaps of real zones are at most a few hours).
pub(crate) fn in_zone(zone: Tz, local: &NaiveDateTime) -> Option<DateTime<Tz>> {
    match zone.from_local_datetime(local) {
        LocalResult::Single(time) | LocalResult::Ambiguous(time, _) => Some(time),
        LocalResult::None => (1..=4).find_map(|hours| {
            let later = *local + TimeDelta::hours(hours);
            let before = *local - TimeDelta::hours(hours);
            // The offset before the gap applies: the instant is `local` at that offset.
            zone.from_local_datetime(&before)
                .earliest()
                .and_then(|anchor| {
                    zone.from_local_datetime(&later).earliest()?;
                    anchor.checked_add_signed(TimeDelta::hours(hours))
                })
        }),
    }
}

/// Seconds as stored: the UTC instant, or for floating occurrences the wall-clock time read as
/// UTC.
fn seconds(time: DateTime<Tz>, floating: bool, zone: Option<Tz>) -> i64 {
    if floating {
        time.naive_local().and_utc().timestamp()
    } else if time.timezone().is_floating() {
        // A floating end of a zoned start: at the start's zone, else UTC.
        zone.and_then(|zone| in_zone(zone, &time.naive_local()))
            .map_or_else(
                || time.naive_local().and_utc().timestamp(),
                |time| time.timestamp(),
            )
    } else {
        time.timestamp()
    }
}

/// The first value of the property as text, trimmed; None if missing or empty.
pub(crate) fn text(component: &ICalendarComponent, property: &ICalendarProperty) -> Option<String> {
    component
        .property(property)
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_text)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// A calendar color as stored and shown: `#rrggbb` from `#RRGGBB` or `#RRGGBBAA` (as servers
/// send it); None for anything else (it ends up in the UI's styles).
pub(crate) fn calendar_color(color: Option<&str>) -> Option<String> {
    let hex = color?.trim().strip_prefix('#')?;
    let valid =
        (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    valid.then(|| format!("#{}", hex[..6].to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-01-01 00:00 UTC.
    const NEW_YEAR_2026: i64 = 1_767_225_600;

    fn utc(text: &str) -> i64 {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
            .expect("test date")
            .and_utc()
            .timestamp()
    }

    fn window() -> (i64, i64) {
        window_around(NEW_YEAR_2026)
    }

    fn calendar(events: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n{BERLIN}{events}END:VCALENDAR\r\n"
        )
    }

    const BERLIN: &str = "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n\
        BEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nTZNAME:CEST\r\n\
        DTSTART:19700329T020000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\n\
        BEGIN:STANDARD\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nTZNAME:CET\r\n\
        DTSTART:19701025T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\n\
        END:VTIMEZONE\r\n";

    fn starts(object: &ReadObject) -> Vec<i64> {
        object
            .occurrences
            .iter()
            .map(|occurrence| occurrence.start)
            .collect()
    }

    #[test]
    fn a_weekly_meeting_keeps_its_local_time_across_daylight_saving_time() {
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:weekly\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=Europe/Berlin:20260319T090000\r\n\
                 DTEND;TZID=Europe/Berlin:20260319T100000\r\n\
                 RRULE:FREQ=WEEKLY;COUNT=3\r\nSUMMARY:Standup\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        assert_eq!(object.uid.as_deref(), Some("weekly"));
        // 09:00 CET is 08:00 UTC; after 29 March 09:00 CEST is 07:00 UTC.
        assert_eq!(
            starts(&object),
            vec![
                utc("2026-03-19 08:00"),
                utc("2026-03-26 08:00"),
                utc("2026-04-02 07:00")
            ]
        );
        let first = &object.occurrences[0];
        assert_eq!(first.end - first.start, 3_600);
        assert!(!first.floating && !first.all_day);
        assert_eq!(first.summary.as_deref(), Some("Standup"));
    }

    #[test]
    fn exceptions_and_overrides_with_another_sequence_replace_their_instances() {
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:series\r\nSEQUENCE:1\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=Europe/Berlin:20260320T090000\r\nDURATION:PT1H\r\n\
                 RRULE:FREQ=WEEKLY;COUNT=4\r\n\
                 EXDATE;TZID=Europe/Berlin:20260327T090000\r\nSUMMARY:Review\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:series\r\nSEQUENCE:3\r\nDTSTAMP:20260101T000000Z\r\n\
                 RECURRENCE-ID;TZID=Europe/Berlin:20260403T090000\r\n\
                 DTSTART;TZID=Europe/Berlin:20260403T140000\r\n\
                 DTEND;TZID=Europe/Berlin:20260403T150000\r\n\
                 SUMMARY:Review (moved)\r\nLOCATION:Room 2\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        let seen: Vec<(i64, Option<&str>)> = object
            .occurrences
            .iter()
            .map(|occurrence| (occurrence.start, occurrence.summary.as_deref()))
            .collect();
        assert_eq!(
            seen,
            vec![
                (utc("2026-03-20 08:00"), Some("Review")),
                // 27 March is excluded; 3 April moved to the afternoon (CEST).
                (utc("2026-04-03 12:00"), Some("Review (moved)")),
                (utc("2026-04-10 07:00"), Some("Review")),
            ]
        );
        assert_eq!(object.occurrences[1].location.as_deref(), Some("Room 2"));
    }

    #[test]
    fn an_instance_in_the_spring_gap_moves_forward_by_the_gap() {
        // 02:30 does not exist in Berlin on 29 March 2026: it is 03:30 CEST (01:30 UTC).
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:gap\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=Europe/Berlin:20260328T023000\r\nDURATION:PT30M\r\n\
                 RRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        assert_eq!(
            starts(&object),
            vec![
                utc("2026-03-28 01:30"),
                utc("2026-03-29 01:30"),
                utc("2026-03-30 00:30")
            ]
        );
        assert!(
            object
                .occurrences
                .iter()
                .all(|occurrence| !occurrence.floating)
        );
    }

    #[test]
    fn all_day_and_floating_events_keep_their_wall_clock_time() {
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:holiday\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;VALUE=DATE:20260501\r\nDTEND;VALUE=DATE:20260502\r\n\
                 SUMMARY:Holiday\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:floating\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART:20260502T070000\r\nDTEND:20260502T073000\r\n\
                 SUMMARY:Run\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        let [holiday, run] = object.occurrences.as_slice() else {
            panic!("two occurrences: {object:?}");
        };
        assert!(holiday.all_day && holiday.floating);
        assert_eq!(
            (holiday.start, holiday.end),
            (utc("2026-05-01 00:00"), utc("2026-05-02 00:00"))
        );
        assert!(!run.all_day && run.floating);
        assert_eq!(
            (run.start, run.end),
            (utc("2026-05-02 07:00"), utc("2026-05-02 07:30"))
        );
    }

    #[test]
    fn a_hostile_rule_is_bounded() {
        let started = std::time::Instant::now();
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:flood\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART:20260101T000000Z\r\nDURATION:PT1S\r\n\
                 RRULE:FREQ=SECONDLY\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        assert!(object.truncated);
        assert_eq!(object.occurrences.len(), MAX_OCCURRENCES);
        let many: Vec<String> = (0..=MAX_RECURRING_EVENTS)
            .map(|index| {
                format!(
                    "BEGIN:VEVENT\r\nUID:many-{index}\r\nDTSTART:20260101T000000Z\r\n\
                     RRULE:FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30\r\nEND:VEVENT\r\n"
                )
            })
            .collect();
        let many = many.concat();
        assert!(read(&calendar(&many), window()).unreadable);
        assert!(read(&"X".repeat(MAX_OBJECT_BYTES + 1), window()).unreadable);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn occurrences_outside_the_window_are_left_out() {
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:yearly\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART:20000101T120000Z\r\nDURATION:PT1H\r\n\
                 RRULE:FREQ=YEARLY\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        assert_eq!(
            starts(&object),
            // A year back and two ahead of 1 January 2026.
            vec![
                utc("2025-01-01 12:00"),
                utc("2026-01-01 12:00"),
                utc("2027-01-01 12:00"),
                utc("2028-01-01 12:00")
            ]
        );
    }

    #[test]
    fn a_series_in_utc_stays_in_utc() {
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:utc\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART:20260310T120000Z\r\nDURATION:PT1H\r\n\
                 RRULE:FREQ=WEEKLY;COUNT=2\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        assert_eq!(
            starts(&object),
            vec![utc("2026-03-10 12:00"), utc("2026-03-17 12:00")]
        );
        assert!(
            object
                .occurrences
                .iter()
                .all(|occurrence| !occurrence.floating)
        );
    }

    #[test]
    fn an_event_without_end_or_duration_takes_no_time() {
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:call\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=Europe/Berlin:20260310T100000\r\n\
                 RRULE:FREQ=DAILY;COUNT=2\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:reminder\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART:20260312T150000Z\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        let spans: Vec<(i64, i64)> = object
            .occurrences
            .iter()
            .map(|occurrence| (occurrence.start, occurrence.end))
            .collect();
        let at = |text| (utc(text), utc(text));
        assert_eq!(
            spans,
            vec![
                at("2026-03-10 09:00"),
                at("2026-03-11 09:00"),
                at("2026-03-12 15:00")
            ]
        );
    }

    #[test]
    fn until_in_utc_ends_a_local_series_at_that_instant() {
        // 09:00 CEST on 2 April is 07:00 UTC: UNTIL includes it.
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:until\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=Europe/Berlin:20260319T090000\r\nDURATION:PT1H\r\n\
                 RRULE:FREQ=WEEKLY;UNTIL=20260402T070000Z\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        assert_eq!(
            starts(&object),
            vec![
                utc("2026-03-19 08:00"),
                utc("2026-03-26 08:00"),
                utc("2026-04-02 07:00")
            ]
        );
        // One second earlier ends before it.
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:until\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=Europe/Berlin:20260319T090000\r\nDURATION:PT1H\r\n\
                 RRULE:FREQ=WEEKLY;UNTIL=20260402T065959Z\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        assert_eq!(object.occurrences.len(), 2);
    }

    #[test]
    fn a_single_event_at_a_time_that_exists_twice_or_not_at_all_is_kept() {
        // 02:30 exists twice in Berlin on 25 October 2026 (the earlier is 00:30 UTC) and not
        // at all on 29 March 2026 (it is 03:30 CEST, 01:30 UTC).
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:twice\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=Europe/Berlin:20261025T023000\r\n\
                 DTEND;TZID=Europe/Berlin:20261025T040000\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:never\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=Europe/Berlin:20260329T023000\r\n\
                 DURATION:PT30M\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        let spans: Vec<(i64, i64)> = object
            .occurrences
            .iter()
            .map(|occurrence| (occurrence.start, occurrence.end))
            .collect();
        assert_eq!(
            spans,
            vec![
                (utc("2026-03-29 01:30"), utc("2026-03-29 02:00")),
                (utc("2026-10-25 00:30"), utc("2026-10-25 03:00"))
            ]
        );
    }

    fn weekly_new_york(start: &str, until: &str) -> Vec<i64> {
        starts(&read(
            &calendar(&format!(
                "BEGIN:VEVENT\r\nUID:ny\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=America/New_York:{start}\r\nDURATION:PT1H\r\n\
                 RRULE:FREQ=WEEKLY;UNTIL={until}\r\nEND:VEVENT\r\n"
            )),
            window(),
        ))
    }

    #[test]
    fn until_in_utc_ends_a_series_west_of_utc_across_both_changes() {
        // 09:00 EST is 14:00 UTC; from 8 March (spring) and 1 November (fall) on it is EDT
        // (13:00 UTC) and EST again.
        let spring = vec![
            utc("2026-03-01 14:00"),
            utc("2026-03-08 13:00"),
            utc("2026-03-15 13:00"),
        ];
        assert_eq!(
            weekly_new_york("20260301T090000", "20260315T130000Z"),
            spring
        );
        assert_eq!(
            weekly_new_york("20260301T090000", "20260315T125959Z"),
            spring[..2]
        );
        let fall = vec![
            utc("2026-10-25 13:00"),
            utc("2026-11-01 14:00"),
            utc("2026-11-08 14:00"),
        ];
        assert_eq!(weekly_new_york("20261025T090000", "20261108T140000Z"), fall);
        assert_eq!(
            weekly_new_york("20261025T090000", "20261108T135959Z"),
            fall[..2]
        );
    }

    #[test]
    fn a_series_in_utc_takes_exceptions_and_overrides_in_utc_or_in_a_zone() {
        // Daily at 12:00 UTC (13:00 in Berlin): the second instance excluded, the third moved
        // to 15:00 UTC, both named in UTC or in Berlin time.
        for (exdate, recurrence_id, start) in [
            (
                "EXDATE:20260311T120000Z",
                "RECURRENCE-ID:20260312T120000Z",
                "DTSTART:20260312T150000Z",
            ),
            (
                "EXDATE;TZID=Europe/Berlin:20260311T130000",
                "RECURRENCE-ID;TZID=Europe/Berlin:20260312T130000",
                "DTSTART;TZID=Europe/Berlin:20260312T160000",
            ),
        ] {
            let object = read(
                &calendar(&format!(
                    "BEGIN:VEVENT\r\nUID:utc\r\nDTSTAMP:20260101T000000Z\r\n\
                     DTSTART:20260310T120000Z\r\nDURATION:PT1H\r\n\
                     RRULE:FREQ=DAILY;COUNT=4\r\n{exdate}\r\nSUMMARY:Sync\r\nEND:VEVENT\r\n\
                     BEGIN:VEVENT\r\nUID:utc\r\nDTSTAMP:20260101T000000Z\r\n\
                     {recurrence_id}\r\n{start}\r\nDURATION:PT1H\r\n\
                     SUMMARY:Sync (moved)\r\nEND:VEVENT\r\n"
                )),
                window(),
            );
            let seen: Vec<(i64, Option<&str>)> = object
                .occurrences
                .iter()
                .map(|occurrence| (occurrence.start, occurrence.summary.as_deref()))
                .collect();
            assert_eq!(
                seen,
                vec![
                    (utc("2026-03-10 12:00"), Some("Sync")),
                    (utc("2026-03-12 15:00"), Some("Sync (moved)")),
                    (utc("2026-03-13 12:00"), Some("Sync")),
                ],
                "{exdate}"
            );
        }
    }

    #[test]
    fn an_all_day_event_without_end_lasts_one_day() {
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:day\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;VALUE=DATE:20260501\r\nRRULE:FREQ=WEEKLY;COUNT=2\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        let spans: Vec<(i64, i64)> = object
            .occurrences
            .iter()
            .map(|occurrence| (occurrence.start, occurrence.end))
            .collect();
        assert_eq!(
            spans,
            vec![
                (utc("2026-05-01 00:00"), utc("2026-05-02 00:00")),
                (utc("2026-05-08 00:00"), utc("2026-05-09 00:00"))
            ]
        );
    }

    #[test]
    fn a_single_event_west_of_utc_at_a_time_that_exists_twice_or_not_at_all_is_kept() {
        // 02:30 does not exist in New York on 8 March 2026 (it is 03:30 EDT, 07:30 UTC);
        // 01:30 exists twice on 1 November 2026 (the earlier, EDT, is 05:30 UTC).
        let object = read(
            &calendar(
                "BEGIN:VEVENT\r\nUID:never\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=America/New_York:20260308T023000\r\nDURATION:PT30M\r\n\
                 END:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:twice\r\nDTSTAMP:20260101T000000Z\r\n\
                 DTSTART;TZID=America/New_York:20261101T013000\r\n\
                 DTEND;TZID=America/New_York:20261101T020000\r\nEND:VEVENT\r\n",
            ),
            window(),
        );
        let spans: Vec<(i64, i64)> = object
            .occurrences
            .iter()
            .map(|occurrence| (occurrence.start, occurrence.end))
            .collect();
        assert_eq!(
            spans,
            vec![
                (utc("2026-03-08 07:30"), utc("2026-03-08 08:00")),
                (utc("2026-11-01 05:30"), utc("2026-11-01 07:00"))
            ]
        );
    }

    #[test]
    fn calendar_colors_are_plain_rgb() {
        assert_eq!(
            calendar_color(Some("#0082C9FF")).as_deref(),
            Some("#0082c9")
        );
        assert_eq!(calendar_color(Some("#a1b2c3")).as_deref(), Some("#a1b2c3"));
        assert_eq!(calendar_color(Some("red;}")), None);
        assert_eq!(calendar_color(Some("#12345")), None);
        assert_eq!(calendar_color(None), None);
    }

    #[test]
    fn garbage_is_unreadable() {
        assert!(read("not a calendar", window()).unreadable);
    }
}
