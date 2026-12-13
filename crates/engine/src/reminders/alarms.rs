//! The alarms (VALARM, RFC 5545, 3.6.6) of a stored event and when they come due.
//!
//! - DISPLAY alarms count, and AUDIO alarms too, shown the same way (Hermod plays no sounds of
//!   its own). EMAIL and PROCEDURE alarms are not a mail client's to run.
//! - A trigger is relative to the start of an occurrence (the default), to its end
//!   (`RELATED=END`), or an absolute UTC time. Relative to an all-day (DATE) start it counts
//!   from local midnight: such times stay wall-clock times ([`Moment::floating`]) until the
//!   scheduler places them in the local zone. An absolute alarm of a series belongs to the
//!   first occurrence that has not ended by then.
//! - The weeks and days of a relative trigger are nominal (RFC 5545, 3.3.6): `-P1D` is the
//!   same wall-clock time the day before, also across a change of daylight saving time, in
//!   the zone of the event's start, or of its end for `RELATED=END` (the local zone for
//!   floating and all-day times). Its hours,
//!   minutes and seconds are exact: they are added to the instant, so 45 minutes before a
//!   start just after the hour daylight saving time skips are 45 real minutes.
//! - REPEAT and DURATION add repetitions (at most [`MAX_REPEAT`], at least
//!   [`MIN_INTERVAL`] apart).
//! - Bounds against objects made to flood (a shared calendar is anyone's to write): at most
//!   [`MAX_ALARMS`] alarms of a component count, and an object plans at most
//!   [`MAX_PLANNED`] due times: the coming ones from the next, then the past ones from the
//!   latest.
//! - An alarm acknowledged (RFC 9074 `ACKNOWLEDGED`, set by other clients when it is
//!   dismissed there) is not due again before that time.
//! - Each occurrence uses the alarms of the component that describes it: an override has its
//!   own (or none). Cancelled occurrences have none.
//!
//! Whose alarms count: the stored object is the user's copy of the event. When the user
//! answers an invitation, Hermod writes that copy without the organizer's alarms and keeps
//! the user's own (`imip::invited_copy`, `event_edit::merge_override`), so the alarms of an
//! answered invitation are the user's. An invitation the user has not answered (their
//! PARTSTAT is NEEDS-ACTION and someone else organizes it) can still carry the organizer's
//! alarms, put into the calendar by server-side scheduling: they do not fire, as Hermod would
//! otherwise show notifications at times a stranger chose. Occurrences the user declined (or
//! delegated) do not fire either.

use crate::ical;
use crate::imip;
use calcard::common::PartialDateTime;
use calcard::common::timezone::Tz;
use calcard::icalendar::{
    ICalendar, ICalendarAction, ICalendarComponent, ICalendarDuration, ICalendarParameterName,
    ICalendarParameterValue, ICalendarProperty, ICalendarRelated, ICalendarValue,
};
use hermod_protocol::Participation;
use hermod_store::Occurrence;
use std::collections::{HashMap, HashSet};

const DAY: i64 = 86_400;

/// Repetitions of one alarm shown at most (REPEAT).
const MAX_REPEAT: i64 = 12;

/// Seconds between repetitions at least: a shorter DURATION is stretched to it.
const MIN_INTERVAL: i64 = 60;

/// Alarms of one component that count; the others are ignored.
const MAX_ALARMS: usize = 8;

/// Due times one object plans at most ([`nearest_first`]).
pub(crate) const MAX_PLANNED: usize = 64;

/// The times plans are made for (UTC seconds): due times from `from` to `to`, `now` in
/// between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) from: i64,
    pub(crate) now: i64,
    pub(crate) to: i64,
}

/// How long before its occurrence's start (or after its end) an alarm may come due and still
/// be found: occurrences this far around a window are expanded for it.
pub(crate) const MAX_LEAD: i64 = 31 * DAY;

/// The longest duration [`duration_seconds`] reads (a hundred years).
const MAX_DURATION: i64 = 36_525 * DAY;

/// The same for the objects [`far_alarm_nearness`] picks: an absolute alarm up to a year before
/// its event, or a trigger of more than [`MAX_LEAD`].
pub(crate) const FAR_LEAD: i64 = 366 * DAY;

/// A time as the store keeps it: UTC seconds, or with `floating` a wall-clock time read as if
/// UTC, which is placed in the local zone when it is used; then `exact` seconds later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Moment {
    pub(crate) seconds: i64,
    pub(crate) floating: bool,
    pub(crate) exact: i64,
}

impl Moment {
    pub(crate) fn at(seconds: i64, floating: bool) -> Self {
        Self {
            seconds,
            floating,
            exact: 0,
        }
    }

    /// The time read as if UTC: right for UTC times, off by the zone's offset for floating
    /// ones.
    fn rough(self) -> i64 {
        self.seconds + self.exact
    }
}

/// One due time of an alarm of an occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Planned {
    /// Which instance of a series (see [`ical::Described::recurrence`]); None for a single event.
    pub(crate) recurrence: Option<i64>,
    pub(crate) due: Moment,
    pub(crate) occurrence: Occurrence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// After the start (negative: before).
    Start(Offset),
    /// After the end.
    End(Offset),
    At(Moment),
}

/// A trigger's duration: whole days (nominal: wall-clock days, in seconds) and the rest
/// (exact seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Offset {
    days: i64,
    exact: i64,
}

impl Offset {
    fn of(duration: &ICalendarDuration) -> Self {
        let sign = if duration.neg { -1 } else { 1 };
        Self {
            days: sign * (i64::from(duration.weeks) * 7 + i64::from(duration.days)) * DAY,
            exact: sign
                * (i64::from(duration.hours) * 3_600
                    + i64::from(duration.minutes) * 60
                    + i64::from(duration.seconds)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Alarm {
    trigger: Trigger,
    repeat: i64,
    /// Seconds between repetitions.
    interval: i64,
    /// Not due again up to this time (UTC seconds).
    acknowledged: Option<i64>,
}

/// The due times of the alarms of the object `text` that fall into `window` (UTC seconds;
/// floating ones within a day of it, whatever the zone), nearest to now first. `me`: the user's
/// addresses, lowercase.
pub(crate) fn planned(text: &str, window: Window, me: &[String]) -> Vec<Planned> {
    planned_within(text, window, me, MAX_LEAD)
}

/// [`planned`] for alarms up to [`FAR_LEAD`] from their occurrences.
pub(crate) fn planned_far(text: &str, window: Window, me: &[String]) -> Vec<Planned> {
    planned_within(text, window, me, FAR_LEAD)
}

/// How near to `window.now` (seconds; less is nearer) a shown (DISPLAY or AUDIO) alarm of the
/// object `text` may come due that is further than [`MAX_LEAD`] from its occurrence; None if
/// it has none. Such an alarm has an absolute trigger within `window`, or a duration a day
/// less than [`MAX_LEAD`] or longer, or one that cannot be read. A relative one of an event
/// that does not repeat (one VEVENT, no RECURRENCE-ID) is placed by its start (or end, if it
/// has a DTEND) and counts within `window` only; one of a series, or unreadable, counts as a
/// day off. A quick look at the (unfolded) text, a
/// day around for times without a zone: generous rather than exact.
pub(crate) fn far_alarm_nearness(text: &str, window: Window) -> Option<i64> {
    let unfolded = text
        .replace("\r\n ", "")
        .replace("\r\n\t", "")
        .replace("\n ", "")
        .replace("\n\t", "");
    let mut scan = Scan::default();
    for line in unfolded.lines() {
        scan.line(line.trim_end().to_ascii_uppercase());
    }
    scan.triggers
        .iter()
        .filter_map(|line| scan.nearness(line, window))
        .min()
}

/// Where in an object a line is.
#[derive(Default, PartialEq, Eq)]
enum Within {
    #[default]
    Other,
    Event,
    Alarm,
}

/// What [`far_alarm_nearness`] reads of an object.
#[derive(Default)]
struct Scan {
    within: Within,
    /// The alarm read is a shown one.
    shown: bool,
    /// The TRIGGER lines of the alarm read.
    pending: Vec<String>,
    /// The TRIGGER lines of the shown alarms.
    triggers: Vec<String>,
    /// The first DTSTART and DTEND of an event, read as if UTC.
    start: Option<i64>,
    end: Option<i64>,
    /// VEVENTs read.
    events: usize,
    /// An event repeats or overrides an instance of a series.
    repeats: bool,
}

impl Scan {
    fn line(&mut self, line: String) {
        match line.as_str() {
            "BEGIN:VEVENT" | "END:VALARM" => {
                if self.within == Within::Alarm && self.shown {
                    self.triggers.append(&mut self.pending);
                }
                if line == "BEGIN:VEVENT" {
                    self.events += 1;
                }
                self.within = Within::Event;
            }
            "END:VEVENT" => self.within = Within::Other,
            "BEGIN:VALARM" => {
                self.within = Within::Alarm;
                self.shown = false;
                self.pending.clear();
            }
            _ if self.within == Within::Alarm => {
                if let Some(action) = line.strip_prefix("ACTION:") {
                    self.shown = matches!(action, "DISPLAY" | "AUDIO");
                } else if line.starts_with("TRIGGER") {
                    self.pending.push(line);
                }
            }
            _ if self.within == Within::Event => self.event_line(&line),
            _ => {}
        }
    }

    fn event_line(&mut self, line: &str) {
        let value = || rough_time(line.rsplit(':').next().unwrap_or_default());
        if line.starts_with("RRULE")
            || line.starts_with("RDATE")
            || line.starts_with("RECURRENCE-ID")
        {
            self.repeats = true;
        } else if line.starts_with("DTSTART") && self.start.is_none() {
            self.start = value();
        } else if line.starts_with("DTEND") && self.end.is_none() {
            self.end = value();
        }
    }

    /// [`far_alarm_nearness`] of one TRIGGER line.
    fn nearness(&self, line: &str, window: Window) -> Option<i64> {
        let value = line.rsplit(':').next().unwrap_or_default().trim();
        let near = |at: i64, slack: i64| {
            let inside = at >= window.from - slack && at < window.to + slack;
            inside.then_some(at.abs_diff(window.now).try_into().unwrap_or(i64::MAX))
        };
        if line.contains("VALUE=DATE-TIME") {
            let slack = if value.ends_with('Z') { 0 } else { DAY };
            return near(rough_time(value)?, slack);
        }
        let Some(seconds) = duration_seconds(value) else {
            return Some(DAY);
        };
        if seconds < MAX_LEAD - DAY {
            return None;
        }
        let anchor = if line.contains("RELATED=END") {
            self.end
        } else {
            self.start
        };
        match anchor {
            Some(anchor) if !self.repeats && self.events == 1 => {
                let due = if value.starts_with('-') {
                    anchor.checked_sub(seconds)
                } else {
                    anchor.checked_add(seconds)
                };
                due.map_or(Some(DAY), |due| near(due, DAY))
            }
            _ => Some(DAY),
        }
    }
}

/// A DATE or DATE-TIME value (`20260105`, `20260105T080000Z`) as seconds, read as if UTC.
fn rough_time(value: &str) -> Option<i64> {
    let value = value.trim();
    let time = value.get(9..15).unwrap_or("000000");
    let date_time = format!("{}{time}", value.get(..8)?);
    chrono::NaiveDateTime::parse_from_str(&date_time, "%Y%m%d%H%M%S")
        .ok()
        .map(|date_time| date_time.and_utc().timestamp())
}

/// The length of a duration value (`-P1W`, `PT15M`, `P1DT2H`) in seconds, without its sign;
/// None if it cannot be read or is longer than [`MAX_DURATION`].
fn duration_seconds(value: &str) -> Option<i64> {
    let value = value.trim();
    let body = value
        .strip_prefix(['+', '-'])
        .unwrap_or(value)
        .strip_prefix('P')?;
    let mut total: i64 = 0;
    let mut number = String::new();
    let mut time = false;
    let mut parts = 0;
    for character in body.chars() {
        if character.is_ascii_digit() {
            number.push(character);
            continue;
        }
        if character == 'T' && number.is_empty() && !time {
            time = true;
            continue;
        }
        let unit = match (character, time) {
            ('W', false) => 7 * DAY,
            ('D', false) => DAY,
            ('H', true) => 3_600,
            ('M', true) => 60,
            ('S', true) => 1,
            _ => return None,
        };
        let count: i64 = number.parse().ok()?;
        number.clear();
        total = total.checked_add(count.checked_mul(unit)?)?;
        parts += 1;
    }
    (number.is_empty() && parts > 0 && total <= MAX_DURATION).then_some(total)
}

fn planned_within(text: &str, window: Window, me: &[String], lead: i64) -> Vec<Planned> {
    let reach = (window.from - lead, window.to + lead);
    let Some((calendar, described)) = ical::described(text, reach) else {
        return Vec::new();
    };
    let mut alarms_of: HashMap<usize, (Zones, Vec<Alarm>)> = HashMap::new();
    let mut absolute_taken = HashSet::new();
    let mut planned = Vec::new();
    for found in &described {
        if is_cancelled(&found.occurrence) {
            continue;
        }
        let (zone, alarms) = alarms_of.entry(found.component).or_insert_with(|| {
            let zone = ical::start_and_end_zones(&calendar, found.component);
            if counts(&calendar, found.component, me) {
                (zone, alarms(&calendar, found.component))
            } else {
                (zone, Vec::new())
            }
        });
        for (index, alarm) in alarms.iter().enumerate() {
            if let Trigger::At(at) = alarm.trigger
                && (found.occurrence.end < at.seconds
                    || !absolute_taken.insert((found.component, index)))
            {
                continue;
            }
            planned.extend(
                dues(alarm, &found.occurrence, *zone)
                    .into_iter()
                    .filter(|due| within(*due, window))
                    .map(|due| Planned {
                        recurrence: found.recurrence,
                        due,
                        occurrence: found.occurrence.clone(),
                    }),
            );
        }
    }
    nearest_first(&mut planned, window.now);
    planned.truncate(MAX_PLANNED);
    planned
}

/// Orders due times by how near they are to `now`: those from it on first, the next first, then
/// the past ones from the latest. (A past one has been shown, if it was to be, by the time a
/// plan is cut short again; a coming one has not.)
pub(crate) fn nearest_first(planned: &mut [Planned], now: i64) {
    planned.sort_by_key(|planned| nearness(planned, now));
}

/// The key of [`nearest_first`].
pub(crate) fn nearness(planned: &Planned, now: i64) -> (bool, i64) {
    let at = planned.due.rough();
    if at >= now { (false, at) } else { (true, -at) }
}

fn within(due: Moment, window: Window) -> bool {
    let slack = if due.floating { DAY } else { 0 };
    due.rough() >= window.from - slack && due.rough() < window.to + slack
}

fn is_cancelled(occurrence: &Occurrence) -> bool {
    occurrence.status.as_deref() == Some("CANCELLED")
}

/// The zones of an event's start and end, where they name one.
type Zones = (Option<Tz>, Option<Tz>);

/// The due times of `alarm` for `occurrence` (whose start and end are in `zones`): the
/// trigger and its repetitions, without those acknowledged already.
fn dues(alarm: &Alarm, occurrence: &Occurrence, zones: Zones) -> Vec<Moment> {
    let first = match alarm.trigger {
        Trigger::Start(offset) => relative(occurrence.start, occurrence.floating, offset, zones.0),
        Trigger::End(offset) => relative(occurrence.end, occurrence.floating, offset, zones.1),
        Trigger::At(at) => at,
    };
    (0..=alarm.repeat)
        .map(|repetition| Moment {
            exact: first.exact + repetition * alarm.interval,
            ..first
        })
        // A floating time is compared as if it were UTC: off by the zone's offset at most.
        .filter(|due| alarm.acknowledged.is_none_or(|until| due.rough() > until))
        .collect()
}

/// `offset` after the anchor (UTC seconds, or wall-clock ones if `floating`): its days on the
/// wall clock of `zone` (floating: of the local zone, later), the rest exact.
fn relative(anchor: i64, floating: bool, offset: Offset, zone: Option<Tz>) -> Moment {
    let seconds = match zone {
        Some(zone) if !floating && offset.days != 0 => {
            super::instant_in(&zone, super::local_in(&zone, anchor) + offset.days)
        }
        _ => anchor + offset.days,
    };
    Moment {
        seconds,
        floating,
        exact: offset.exact,
    }
}

/// Whether the alarms of the component are the user's to be reminded of (see the module
/// documentation): not if the user declined or delegated the occurrence, nor if it is an
/// invitation from someone else the user has not answered.
fn counts(calendar: &ICalendar, index: usize, me: &[String]) -> bool {
    let Some(component) = calendar.components.get(index) else {
        return false;
    };
    // An override without attendees has those of the series.
    let event = if component.has_property(&ICalendarProperty::Attendee) {
        component
    } else {
        match imip::master(calendar) {
            Some(master) => master,
            None => return true,
        }
    };
    let is_me = |entry: &calcard::icalendar::ICalendarEntry| {
        imip::person(entry).is_some_and(|person| me.contains(&person.email))
    };
    let Some(mine) = event
        .properties(&ICalendarProperty::Attendee)
        .find(|entry| is_me(entry))
    else {
        return true;
    };
    match imip::participation(mine) {
        Participation::Declined | Participation::Delegated => false,
        Participation::NeedsAction => event
            .property(&ICalendarProperty::Organizer)
            .is_none_or(is_me),
        Participation::Accepted | Participation::Tentative => true,
    }
}

/// The DISPLAY and AUDIO alarms of the component at `index`.
fn alarms(calendar: &ICalendar, index: usize) -> Vec<Alarm> {
    let Ok(id) = u32::try_from(index) else {
        return Vec::new();
    };
    calendar
        .alarms_for_id(id)
        .filter_map(alarm)
        .take(MAX_ALARMS)
        .collect()
}

fn alarm(component: &ICalendarComponent) -> Option<Alarm> {
    let action = component
        .property(&ICalendarProperty::Action)?
        .values
        .first()?;
    if !matches!(
        action,
        ICalendarValue::Action(ICalendarAction::Display | ICalendarAction::Audio)
    ) {
        return None;
    }
    let entry = component.property(&ICalendarProperty::Trigger)?;
    let trigger = match entry.values.first()? {
        ICalendarValue::Duration(duration) => {
            match entry.parameter(&ICalendarParameterName::Related) {
                Some(ICalendarParameterValue::Related(ICalendarRelated::End)) => {
                    Trigger::End(Offset::of(duration))
                }
                _ => Trigger::Start(Offset::of(duration)),
            }
        }
        ICalendarValue::PartialDateTime(time) => Trigger::At(moment(time)?),
        _ => return None,
    };
    let interval = component
        .property(&ICalendarProperty::Duration)
        .and_then(|entry| entry.values.first())
        .and_then(|value| match value {
            ICalendarValue::Duration(duration) => Some(duration.as_seconds()),
            _ => None,
        })
        .filter(|seconds| *seconds > 0)
        .map(|seconds| seconds.max(MIN_INTERVAL));
    let repeat = interval
        .and_then(|_| component.property(&ICalendarProperty::Repeat))
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_integer)
        .unwrap_or_default()
        .clamp(0, MAX_REPEAT);
    let acknowledged = component
        .property(&ICalendarProperty::Acknowledged)
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_partial_date_time)
        .and_then(moment)
        .map(Moment::rough);
    Some(Alarm {
        trigger,
        repeat,
        interval: interval.unwrap_or_default(),
        acknowledged,
    })
}

/// A date-time value as a [`Moment`]: UTC if it has an offset (as an absolute trigger must),
/// else floating.
fn moment(time: &PartialDateTime) -> Option<Moment> {
    let time = time.to_date_time()?;
    let wall = time.date_time.and_utc().timestamp();
    Some(match time.offset {
        Some(offset) => Moment::at(wall - i64::from(offset.local_minus_utc()), false),
        None => Moment::at(wall, true),
    })
}
