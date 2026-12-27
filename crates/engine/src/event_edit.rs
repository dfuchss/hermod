//! The fields of an event the editor shows ([`EventDraft`]), read from and written into the
//! parsed iCalendar object with `calcard`: only what the user changed is touched, every other
//! property, parameter and component stays. Times are written as RFC 5545 expects: a timed
//! event with a TZID of an IANA zone (and its VTIMEZONE), an all-day event as DATE values with
//! an exclusive DTEND. Every change bumps SEQUENCE and sets DTSTAMP and LAST-MODIFIED (RFC
//! 5545, 3.8.7; RFC 5546, 2.1.4).
//!
//! One occurrence of a series is changed through an override (a VEVENT with its RECURRENCE-ID)
//! and deleted through an EXDATE on the series (RFC 5545, 3.8.5.1).

use crate::ical::{Instance, in_zone, is_recurring, recurrence_id_for};
use crate::imip;
use calcard::common::PartialDateTime;
use calcard::common::timezone::Tz;
use calcard::icalendar::{
    ICalendar, ICalendarAction, ICalendarComponent, ICalendarComponentType, ICalendarDay,
    ICalendarDuration, ICalendarEntry, ICalendarFrequency, ICalendarParameter, ICalendarProperty,
    ICalendarRecurrenceRule, ICalendarValue, ICalendarValueType, ICalendarWeekday,
};
use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone};
use hermod_protocol::{EventDraft, Frequency, Repeat, RepeatEnd};
use std::str::FromStr;

const DATE: &str = "%Y-%m-%d";
const DATE_TIME: &str = "%Y-%m-%dT%H:%M";
const PRODID: &str = "-//Hermod//Hermod Mail//EN";
/// The description of the display alarm Hermod writes (DISPLAY alarms need one).
const REMINDER: &str = "Reminder";

/// What the editor shows of the event: the fields of the series (`instance` None) or of one
/// occurrence (its override, else the series' fields at the occurrence's time); None if
/// `text` has no event.
pub(crate) fn draft(text: &str, calendar: i64, instance: Option<&Instance>) -> Option<EventDraft> {
    let parsed = ICalendar::parse(text).ok()?;
    let master = master_index(&parsed).or_else(|| first_event(&parsed))?;
    let Some(instance) = instance else {
        return draft_of(&parsed, master, calendar);
    };
    let mut draft = draft_of(&parsed, instance.component, calendar)?;
    draft.repeat = None;
    draft.custom_repeat = false;
    if instance.component == master && instance.recurrence_id.is_some() {
        // An occurrence the series describes: the series' fields at its time.
        let (start, end) = span(&draft)?;
        let length = end - start;
        let start = instance.nominal_start;
        (draft.start, draft.end) = format_span(draft.all_day, start, start + length);
    }
    Some(draft)
}

/// A new iCalendar object for the draft, with a random UID.
pub(crate) fn new_event(draft: &EventDraft, now: i64) -> Result<String, String> {
    let uid = uuid::Uuid::new_v4();
    let text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:{PRODID}\r\nCALSCALE:GREGORIAN\r\n\
         BEGIN:VEVENT\r\nUID:{uid}\r\nSEQUENCE:0\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let mut calendar = ICalendar::parse(&text).map_err(|_| "cannot write the event")?;
    let index = master_index(&calendar).ok_or("cannot write the event")?;
    let created = ICalendarEntry::new(ICalendarProperty::Created).with_value(utc(now));
    calendar.components[index].entries.push(created);
    let blank = EventDraft {
        summary: String::new(),
        location: String::new(),
        description: String::new(),
        repeat: None,
        custom_repeat: false,
        reminder_minutes: None,
        ..draft.clone()
    };
    let index = apply(&mut calendar, index, &blank, draft, Times::Always)?;
    stamp(&mut calendar.components[index], now, false);
    Ok(finish(calendar))
}

/// The object with the series changed to `draft` (`before` is what the editor showed).
pub(crate) fn edit_series(text: &str, draft: &EventDraft, now: i64) -> Result<String, String> {
    let mut calendar = parse(text)?;
    let index = master_index(&calendar).ok_or("the event has no series to change")?;
    let before = draft_of(&calendar, index, draft.calendar).ok_or("the event cannot be read")?;
    let draft = &follow_weekdays(&before, draft);
    if moves_off_kept_rule(&calendar.components[index], &before, draft) {
        return Err(
            "Hermod cannot move a series with this repeat rule to another day; \
            change the rule first"
                .to_owned(),
        );
    }
    let index = apply(&mut calendar, index, &before, draft, Times::IfChanged)?;
    follow_series_start(&mut calendar, index, &before, draft, now)?;
    stamp(&mut calendar.components[index], now, true);
    Ok(finish(calendar))
}

/// `after` with the weekdays of a weekly rule whose days the user left as they were moved by
/// as many days as the series' start moved (on its wall clock, where BYDAY counts): the rule
/// keeps matching DTSTART (RFC 5545 leaves the occurrences of a DTSTART off its rule
/// undefined; calcard drops it) and the moved EXDATEs and overrides.
fn follow_weekdays(before: &EventDraft, after: &EventDraft) -> EventDraft {
    let mut after = after.clone();
    let days = moved_days(before, &after).rem_euclid(7);
    let old_days = before
        .repeat
        .as_ref()
        .filter(|repeat| repeat.frequency == Frequency::Weekly)
        .map(|repeat| &repeat.weekdays);
    if let Some(repeat) = &mut after.repeat
        && repeat.frequency == Frequency::Weekly
        && days != 0
        && old_days == Some(&repeat.weekdays)
    {
        for day in &mut repeat.weekdays {
            *day = u8::try_from((i64::from(*day) + days) % 7).unwrap_or(*day);
        }
    }
    after
}

/// By how many days the start's wall-clock date moved (0 if a start cannot be read).
fn moved_days(before: &EventDraft, after: &EventDraft) -> i64 {
    match (span(before), span(after)) {
        (Some((old, _)), Some((new, _))) => (new.date() - old.date()).num_days(),
        _ => 0,
    }
}

/// The start moves to another day while a rule the editor cannot show stays as it is and
/// names days (BYDAY such as 2TU, BYMONTHDAY, ...): the rule would no longer match DTSTART.
fn moves_off_kept_rule(
    master: &ICalendarComponent,
    before: &EventDraft,
    after: &EventDraft,
) -> bool {
    let names_days = |rule: &ICalendarRecurrenceRule| {
        !(rule.byday.is_empty()
            && rule.bymonthday.is_empty()
            && rule.byyearday.is_empty()
            && rule.byweekno.is_empty()
            && rule.bymonth.is_empty())
    };
    after.repeat.is_none()
        && after.custom_repeat
        && moved_days(before, after) != 0
        && master
            .properties(&ICalendarProperty::Rrule)
            .any(|entry| match entry.values.first() {
                Some(ICalendarValue::RecurrenceRule(rule)) => names_days(rule),
                _ => false,
            })
}

/// After the series' start moved (or changed between all-day and timed, or to another zone):
/// its EXDATEs and the RECURRENCE-IDs of its overrides name occurrences by the old start, so
/// they move by the same amount and are written like the new DTSTART (RFC 5545, 3.8.4.4 and
/// 3.8.5.1); a deleted occurrence stays deleted and a changed one stays changed. An override
/// at its occurrence's original time moves along; one the user moved keeps its time.
fn follow_series_start(
    calendar: &mut ICalendar,
    master: usize,
    before: &EventDraft,
    after: &EventDraft,
    now: i64,
) -> Result<(), String> {
    let unmoved = (before.all_day, &before.start, &before.time_zone)
        == (after.all_day, &after.start, &after.time_zone);
    if unmoved || !is_recurring(&calendar.components[master]) {
        return Ok(());
    }
    let (old_start, _) = span(before).ok_or("the event cannot be read")?;
    let (new_start, new_end) = span(after).ok_or("the start or end is no valid date or time")?;
    let shift = Shift {
        zone: zone(before)?,
        by: new_start - old_start,
        master: calendar.components[master].clone(),
    };
    let exdates: Vec<usize> = positions(&calendar.components[master], &ICalendarProperty::Exdate);
    for position in exdates {
        let entry = &calendar.components[master].entries[position];
        if let Some(moved) = shift.entry(entry, &ICalendarProperty::Exdate) {
            calendar.components[master].entries[position] = moved;
        }
    }
    let overrides: Vec<usize> = (0..calendar.components.len())
        .filter(|&index| {
            let component = &calendar.components[index];
            component.component_type == ICalendarComponentType::VEvent
                && component.has_property(&ICalendarProperty::RecurrenceId)
        })
        .collect();
    for index in overrides {
        let own = draft_of(calendar, index, after.calendar)
            .and_then(|draft| span(&draft))
            .map(|(start, end)| end - start);
        let length = match own {
            Some(own) if before.all_day == after.all_day => own,
            _ => new_end - new_start,
        };
        shift.move_override(&mut calendar.components[index], after, length)?;
        stamp(&mut calendar.components[index], now, true);
    }
    Ok(())
}

/// How the occurrences of a series moved: by `by` on the wall clock of the old `zone`; the
/// `master` with its new DTSTART.
struct Shift {
    zone: Option<Tz>,
    by: TimeDelta,
    master: ICalendarComponent,
}

impl Shift {
    /// The occurrence time `value` (named by the old start) moved, as the series' wall clock.
    fn moved(&self, value: &ICalendarValue) -> Option<NaiveDateTime> {
        Some(local(value.as_partial_date_time()?, self.zone)? + self.by)
    }

    /// A RECURRENCE-ID or EXDATE (`property`) with every time moved and written like the
    /// new DTSTART; None if a value is no time.
    fn entry(
        &self,
        entry: &ICalendarEntry,
        property: &ICalendarProperty,
    ) -> Option<ICalendarEntry> {
        let mut moved: Option<ICalendarEntry> = None;
        for value in &entry.values {
            let id = recurrence_id_for(&self.master, self.moved(value)?)?;
            match &mut moved {
                Some(known) => known.values.extend(id.values),
                None => {
                    moved = Some(ICalendarEntry {
                        name: property.clone(),
                        ..id
                    });
                }
            }
        }
        moved
    }

    /// Renames the override after its moved occurrence; if it was at that occurrence's time,
    /// it moves along (keeping `length`, its own if the kind of time stayed).
    fn move_override(
        &self,
        event: &mut ICalendarComponent,
        after: &EventDraft,
        length: TimeDelta,
    ) -> Result<(), String> {
        let Some(old) = event.property(&ICalendarProperty::RecurrenceId).cloned() else {
            return Ok(());
        };
        let Some(renamed) = self.entry(&old, &ICalendarProperty::RecurrenceId) else {
            return Ok(());
        };
        let original = old.values.first().and_then(|value| self.moved(value));
        let at_original = event
            .property(&ICalendarProperty::Dtstart)
            .and_then(|entry| entry.values.first())
            .and_then(|value| self.moved(value))
            .is_some_and(|start| Some(start) == original);
        replace(event, renamed);
        let Some(start) = original.filter(|_| at_original) else {
            return Ok(());
        };
        let (start_text, end_text) = format_span(after.all_day, start, start + length);
        let draft = EventDraft {
            start: start_text,
            end: end_text,
            ..after.clone()
        };
        write_times(event, &draft)
    }
}

/// The positions of `property` among the entries of `component`.
fn positions(component: &ICalendarComponent, property: &ICalendarProperty) -> Vec<usize> {
    component
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| &entry.name == property)
        .map(|(index, _)| index)
        .collect()
}

/// The object with one occurrence changed to `draft`: its override changed, or a new one
/// made from the series.
pub(crate) fn edit_occurrence(
    text: &str,
    instance: &Instance,
    draft: &EventDraft,
    now: i64,
) -> Result<String, String> {
    let mut calendar = parse(text)?;
    let recurrence_id = instance
        .recurrence_id
        .clone()
        .ok_or("the event does not repeat")?;
    let master = master_index(&calendar).ok_or("the event has no series")?;
    let index = match override_index(&calendar, &recurrence_id) {
        Some(index) => index,
        None => add_override(&mut calendar, master, recurrence_id),
    };
    let before = draft_of(&calendar, index, draft.calendar).ok_or("the event cannot be read")?;
    let draft = EventDraft {
        repeat: None,
        custom_repeat: false,
        ..draft.clone()
    };
    let index = apply(&mut calendar, index, &before, &draft, Times::Always)?;
    let master = master_index(&calendar).ok_or("the event has no series")?;
    let sequence =
        sequence(&calendar.components[master]).max(sequence(&calendar.components[index]));
    set(
        &mut calendar.components[index],
        ICalendarProperty::Sequence,
        Some(sequence.into()),
    );
    stamp(&mut calendar.components[index], now, true);
    Ok(finish(calendar))
}

/// The object without one occurrence: an EXDATE on the series, and its override removed.
pub(crate) fn delete_occurrence(
    text: &str,
    instance: &Instance,
    now: i64,
) -> Result<String, String> {
    let mut calendar = parse(text)?;
    let recurrence_id = instance
        .recurrence_id
        .clone()
        .ok_or("the event does not repeat")?;
    if let Some(index) = override_index(&calendar, &recurrence_id) {
        calendar.remove_component_ids(&[u32::try_from(index).map_err(|_| "too large")?]);
    }
    let master = master_index(&calendar).ok_or("the event has no series")?;
    let exception = ICalendarEntry {
        name: ICalendarProperty::Exdate,
        ..recurrence_id
    };
    calendar.components[master].entries.push(exception);
    stamp(&mut calendar.components[master], now, true);
    Ok(finish(calendar))
}

/// The object with an override for the occurrence (a copy of the series if it has none), and
/// the override's RECURRENCE-ID: for answering one occurrence of an invitation.
pub(crate) fn with_override(
    text: &str,
    instance: &Instance,
) -> Result<(ICalendar, ICalendarValue), String> {
    let mut calendar = parse(text)?;
    let recurrence_id = instance
        .recurrence_id
        .clone()
        .ok_or("the event does not repeat")?;
    let value = recurrence_id
        .values
        .first()
        .cloned()
        .ok_or("the occurrence has no RECURRENCE-ID")?;
    if override_index(&calendar, &recurrence_id).is_none() {
        let master = master_index(&calendar).ok_or("the event has no series")?;
        let index = add_override(&mut calendar, master, recurrence_id.clone());
        place_override(
            &mut calendar.components[index],
            recurrence_id,
            instance.nominal_start,
        )
        .ok_or("the event cannot be read")?;
    }
    Ok((calendar, value))
}

/// Gives a new override (a copy of the series) the time of its occurrence, which starts at
/// `start` on the series' wall clock: its RECURRENCE-ID is written like DTSTART, and DTEND
/// moves by as much.
fn place_override(
    event: &mut ICalendarComponent,
    recurrence_id: ICalendarEntry,
    start: NaiveDateTime,
) -> Option<()> {
    let time = |property: &ICalendarProperty| {
        let value = event.property(property)?.values.first()?;
        value.as_partial_date_time()
    };
    let by = start - time(&ICalendarProperty::Dtstart)?.to_date_time()?.date_time;
    if let Some(old) = time(&ICalendarProperty::Dtend) {
        let end = (old.to_date_time()?.date_time + by).and_utc().timestamp();
        let moved = if !old.has_time() {
            PartialDateTime::from_date_timestamp(end)
        } else if old.has_zone() {
            PartialDateTime::from_utc_timestamp(end)
        } else {
            PartialDateTime::from_naive_timestamp(end)
        };
        let value = ICalendarValue::PartialDateTime(Box::new(moved));
        set(event, ICalendarProperty::Dtend, Some(value));
    }
    let dtstart = ICalendarEntry {
        name: ICalendarProperty::Dtstart,
        ..recurrence_id
    };
    replace(event, dtstart);
    Some(())
}

/// The stored object with the override from an invitation of one occurrence in place of its
/// own override for that occurrence (if any).
pub(crate) fn merge_override(stored: &ICalendar, invitation: &ICalendar) -> Option<ICalendar> {
    let incoming = invitation.components.iter().find(|component| {
        component.component_type == ICalendarComponentType::VEvent
            && component.has_property(&ICalendarProperty::RecurrenceId)
    })?;
    let recurrence_id = incoming.property(&ICalendarProperty::RecurrenceId)?.clone();
    let mut merged = stored.clone();
    let mut own_alarms = Vec::new();
    if let Some(index) = override_index(&merged, &recurrence_id) {
        own_alarms = imip::alarms_of(&merged, index);
        merged.remove_component_ids(&[u32::try_from(index).ok()?]);
    }
    let mut copy = incoming.clone();
    // Alarms of the organizer's are not the user's; the user's own of the override it
    // replaces stay.
    copy.component_ids = Vec::new();
    let id = push(&mut merged, copy);
    merged.components.first_mut()?.component_ids.push(id);
    imip::add_alarms(&mut merged, id as usize, own_alarms);
    Some(merged)
}

/// Only the override for `occurrence` (with the time zones): what a reply about one
/// occurrence describes.
pub(crate) fn only_occurrence(calendar: &ICalendar, occurrence: &ICalendarValue) -> ICalendar {
    let mut single = calendar.clone();
    let others: Vec<u32> = single
        .components
        .iter()
        .enumerate()
        .filter(|(_, component)| {
            component.component_type == ICalendarComponentType::VEvent
                && component
                    .property(&ICalendarProperty::RecurrenceId)
                    .and_then(|entry| entry.values.first())
                    != Some(occurrence)
        })
        .filter_map(|(index, _)| u32::try_from(index).ok())
        .collect();
    single.remove_component_ids(&others);
    single
}

/// Whether any occurrence is left after `text` lost one (an EXDATE on every instance).
pub(crate) fn has_occurrences(text: &str) -> bool {
    !crate::ical::read(text, (i64::MIN / 4, i64::MAX / 4))
        .occurrences
        .is_empty()
}

fn parse(text: &str) -> Result<ICalendar, String> {
    ICalendar::parse(text).map_err(|_| "the event is no valid iCalendar object".to_owned())
}

/// The object as text, with a VTIMEZONE for every TZID it uses.
fn finish(mut calendar: ICalendar) -> String {
    calendar.add_missing_timezones();
    calendar.to_string()
}

fn first_event(calendar: &ICalendar) -> Option<usize> {
    calendar
        .components
        .iter()
        .position(|component| component.component_type == ICalendarComponentType::VEvent)
}

/// The event without RECURRENCE-ID.
pub(crate) fn master_index(calendar: &ICalendar) -> Option<usize> {
    calendar.components.iter().position(|component| {
        component.component_type == ICalendarComponentType::VEvent
            && !component.has_property(&ICalendarProperty::RecurrenceId)
    })
}

/// The override for the occurrence named by `recurrence_id` (compared as instants or dates).
fn override_index(calendar: &ICalendar, recurrence_id: &ICalendarEntry) -> Option<usize> {
    let wanted = recurrence_id.values.first()?.as_partial_date_time()?;
    calendar.components.iter().position(|component| {
        component.component_type == ICalendarComponentType::VEvent
            && component
                .property(&ICalendarProperty::RecurrenceId)
                .and_then(|entry| entry.values.first())
                .and_then(ICalendarValue::as_partial_date_time)
                .is_some_and(|known| same_moment(known, wanted))
    })
}

fn same_moment(left: &PartialDateTime, right: &PartialDateTime) -> bool {
    match (left.to_date_time(), right.to_date_time()) {
        (Some(left), Some(right)) => left.date_time == right.date_time,
        _ => left == right,
    }
}

/// A new override of the series for the occurrence `recurrence_id`: a copy of the series
/// event (with copies of its alarms) without its recurrence rules. Returns its index.
fn add_override(calendar: &mut ICalendar, master: usize, recurrence_id: ICalendarEntry) -> usize {
    let mut copy = calendar.components[master].clone();
    copy.entries.retain(|entry| {
        !matches!(
            entry.name,
            ICalendarProperty::Rrule
                | ICalendarProperty::Rdate
                | ICalendarProperty::Exdate
                | ICalendarProperty::Exrule
        )
    });
    copy.entries.push(recurrence_id);
    copy.component_ids = Vec::new();
    let children = calendar.components[master].component_ids.clone();
    let id = push(calendar, copy);
    let index = id as usize;
    // Children after their parent, as parsed objects have them (removing one then never
    // moves the parent).
    for child in children {
        if let Some(component) = calendar.components.get(child as usize).cloned() {
            let copied = push(calendar, component);
            calendar.components[index].component_ids.push(copied);
        }
    }
    if let Some(root) = calendar.components.first_mut() {
        root.component_ids.push(id);
    }
    index
}

/// Appends a component; returns its id.
fn push(calendar: &mut ICalendar, component: ICalendarComponent) -> u32 {
    calendar.components.push(component);
    u32::try_from(calendar.components.len() - 1).unwrap_or(u32::MAX)
}

/// When `apply` writes DTSTART and DTEND.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Times {
    /// Only if the times in the draft changed.
    IfChanged,
    /// Always (a new event or override).
    Always,
}

/// Writes what differs between `before` and `after` into the event `index`.
fn apply(
    calendar: &mut ICalendar,
    index: usize,
    before: &EventDraft,
    after: &EventDraft,
    times: Times,
) -> Result<usize, String> {
    let texts = [
        (ICalendarProperty::Summary, &before.summary, &after.summary),
        (
            ICalendarProperty::Location,
            &before.location,
            &after.location,
        ),
        (
            ICalendarProperty::Description,
            &before.description,
            &after.description,
        ),
    ];
    for (property, old, new) in texts {
        if old.trim() != new.trim() {
            let value =
                (!new.trim().is_empty()).then(|| ICalendarValue::Text(new.trim().to_owned()));
            set(&mut calendar.components[index], property, value);
        }
    }
    let moved = (
        before.all_day,
        &before.start,
        &before.end,
        &before.time_zone,
    ) != (after.all_day, &after.start, &after.end, &after.time_zone);
    if moved || times == Times::Always {
        write_times(&mut calendar.components[index], after)?;
    }
    if (moved || before.repeat != after.repeat) && (after.repeat.is_some() || !after.custom_repeat)
    {
        write_repeat(&mut calendar.components[index], before, after)?;
    }
    if before.reminder_minutes == after.reminder_minutes {
        return Ok(index);
    }
    Ok(write_reminder(calendar, index, after.reminder_minutes))
}

/// Replaces the property (keeping the parameters of the first one) or (None) removes it.
fn set(
    component: &mut ICalendarComponent,
    property: ICalendarProperty,
    value: Option<ICalendarValue>,
) {
    let first = component
        .entries
        .iter()
        .position(|entry| entry.name == property);
    match (first, value) {
        (Some(index), Some(value)) => {
            component.entries[index].values = vec![value];
            let mut seen = false;
            component.entries.retain(|entry| {
                let duplicate = entry.name == property && seen;
                seen |= entry.name == property;
                !duplicate
            });
        }
        (None, Some(value)) => component
            .entries
            .push(ICalendarEntry::new(property).with_value(value)),
        (_, None) => component.entries.retain(|entry| entry.name != property),
    }
}

/// Replaces the property with a new entry (its parameters too).
fn replace(component: &mut ICalendarComponent, entry: ICalendarEntry) {
    let position = component
        .entries
        .iter()
        .position(|known| known.name == entry.name);
    component.entries.retain(|known| known.name != entry.name);
    let at = position
        .unwrap_or(component.entries.len())
        .min(component.entries.len());
    component.entries.insert(at, entry);
}

/// DTSTAMP and LAST-MODIFIED now; with `bump`, SEQUENCE one higher.
fn stamp(component: &mut ICalendarComponent, now: i64, bump: bool) {
    set(component, ICalendarProperty::Dtstamp, Some(utc(now)));
    set(component, ICalendarProperty::LastModified, Some(utc(now)));
    if bump {
        let next = sequence(component) + 1;
        set(component, ICalendarProperty::Sequence, Some(next.into()));
    }
}

fn sequence(component: &ICalendarComponent) -> i64 {
    component
        .property(&ICalendarProperty::Sequence)
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_integer)
        .unwrap_or_default()
}

fn utc(seconds: i64) -> ICalendarValue {
    ICalendarValue::PartialDateTime(Box::new(PartialDateTime::from_utc_timestamp(seconds)))
}

/// The draft's start and end as wall-clock times (all-day: midnights, end exclusive).
fn span(draft: &EventDraft) -> Option<(NaiveDateTime, NaiveDateTime)> {
    if draft.all_day {
        let first = NaiveDate::parse_from_str(&draft.start, DATE).ok()?;
        let last = NaiveDate::parse_from_str(&draft.end, DATE).ok()?;
        Some((
            first.and_time(NaiveTime::MIN),
            last.succ_opt()?.and_time(NaiveTime::MIN),
        ))
    } else {
        Some((
            NaiveDateTime::parse_from_str(&draft.start, DATE_TIME).ok()?,
            NaiveDateTime::parse_from_str(&draft.end, DATE_TIME).ok()?,
        ))
    }
}

/// Start and end as the draft writes them (all-day: the last day inclusive).
fn format_span(all_day: bool, start: NaiveDateTime, end: NaiveDateTime) -> (String, String) {
    if all_day {
        let last = (end - TimeDelta::days(1)).max(start);
        (
            start.format(DATE).to_string(),
            last.format(DATE).to_string(),
        )
    } else {
        (
            start.format(DATE_TIME).to_string(),
            end.format(DATE_TIME).to_string(),
        )
    }
}

/// The IANA zone of the draft; None for floating times.
fn zone(draft: &EventDraft) -> Result<Option<Tz>, String> {
    match draft.time_zone.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(name) => match Tz::from_str(name) {
            Ok(zone) if !zone.is_floating() => Ok(Some(zone)),
            _ => Err(format!("{name:?} is no time zone Hermod knows")),
        },
    }
}

fn write_times(event: &mut ICalendarComponent, draft: &EventDraft) -> Result<(), String> {
    let (start, end) = span(draft).ok_or("the start or end is no valid date or time")?;
    if end < start || (draft.all_day && end == start) {
        return Err("the event ends before it starts".to_owned());
    }
    let zone = zone(draft)?;
    event
        .entries
        .retain(|entry| entry.name != ICalendarProperty::Duration);
    replace(
        event,
        time_entry(ICalendarProperty::Dtstart, start, draft.all_day, zone),
    );
    replace(
        event,
        time_entry(ICalendarProperty::Dtend, end, draft.all_day, zone),
    );
    Ok(())
}

/// DTSTART or DTEND: a DATE, a local time with the zone's TZID, or a floating time.
fn time_entry(
    property: ICalendarProperty,
    time: NaiveDateTime,
    all_day: bool,
    zone: Option<Tz>,
) -> ICalendarEntry {
    let seconds = time.and_utc().timestamp();
    if all_day {
        return ICalendarEntry::new(property)
            .with_param(ICalendarParameter::value(ICalendarValueType::Date))
            .with_value(PartialDateTime::from_date_timestamp(seconds));
    }
    let entry =
        ICalendarEntry::new(property).with_value(PartialDateTime::from_naive_timestamp(seconds));
    match zone.and_then(|zone| zone.name()) {
        Some(name) => entry.with_param(ICalendarParameter::tzid(name.into_owned())),
        None => entry,
    }
}

fn write_repeat(
    event: &mut ICalendarComponent,
    before: &EventDraft,
    draft: &EventDraft,
) -> Result<(), String> {
    let Some(repeat) = &draft.repeat else {
        event
            .entries
            .retain(|entry| entry.name != ICalendarProperty::Rrule);
        return Ok(());
    };
    let mut rule = rule_of(repeat, draft)?;
    rule.wkst = week_start(event, before, draft);
    let entry = ICalendarEntry::new(ICalendarProperty::Rrule).with_value(rule);
    replace(event, entry);
    Ok(())
}

/// The WKST of a weekly rule that replaces the weekly rule of `event`: the old one, as it
/// decides which weeks an interval skips. If the days of such a rule moved with the start (see
/// [`follow_weekdays`]), the week moves along, so that the days in one week stay together.
fn week_start(
    event: &ICalendarComponent,
    before: &EventDraft,
    after: &EventDraft,
) -> Option<ICalendarWeekday> {
    let old = event
        .properties(&ICalendarProperty::Rrule)
        .find_map(|entry| match entry.values.first() {
            Some(ICalendarValue::RecurrenceRule(rule)) => Some(rule),
            _ => None,
        })?;
    let repeat = after.repeat.as_ref()?;
    if old.freq != ICalendarFrequency::Weekly || repeat.frequency != Frequency::Weekly {
        return None;
    }
    let days = moved_days(before, after).rem_euclid(7);
    let followed = before.repeat.as_ref().is_some_and(|before| {
        before.weekdays.len() == repeat.weekdays.len()
            && before
                .weekdays
                .iter()
                .zip(&repeat.weekdays)
                .all(|(old, new)| (i64::from(*old) + days) % 7 == i64::from(*new))
    });
    if days == 0 || !followed || repeat.interval <= 1 || repeat.weekdays.len() <= 1 {
        return old.wkst;
    }
    let first = day_number(old.wkst.unwrap_or(ICalendarWeekday::Monday));
    u8::try_from((i64::from(first) + days) % 7)
        .ok()
        .map(weekday)
}

fn rule_of(repeat: &Repeat, draft: &EventDraft) -> Result<ICalendarRecurrenceRule, String> {
    let interval =
        u16::try_from(repeat.interval.max(1)).map_err(|_| "the interval is too large")?;
    let byday = if repeat.frequency == Frequency::Weekly {
        let mut days: Vec<u8> = repeat
            .weekdays
            .iter()
            .copied()
            .filter(|day| *day < 7)
            .collect();
        days.sort_unstable();
        days.dedup();
        days.into_iter()
            .map(|day| ICalendarDay {
                ordwk: None,
                weekday: weekday(day),
            })
            .collect()
    } else {
        Vec::new()
    };
    let (until, count) = match &repeat.end {
        RepeatEnd::Never => (None, None),
        RepeatEnd::Count(count) => (None, Some((*count).max(1))),
        RepeatEnd::Until(day) => (Some(until(day, draft)?), None),
    };
    Ok(ICalendarRecurrenceRule {
        freq: match repeat.frequency {
            Frequency::Daily => ICalendarFrequency::Daily,
            Frequency::Weekly => ICalendarFrequency::Weekly,
            Frequency::Monthly => ICalendarFrequency::Monthly,
            Frequency::Yearly => ICalendarFrequency::Yearly,
        },
        interval: (interval > 1).then_some(interval),
        byday,
        until,
        count,
        ..ICalendarRecurrenceRule::default()
    })
}

/// UNTIL for the last local day `day`: a DATE for all-day events, the end of that day in UTC
/// for a zoned start (RFC 5545, 3.3.10 asks for UTC then), else the local end of that day.
fn until(day: &str, draft: &EventDraft) -> Result<PartialDateTime, String> {
    let date = NaiveDate::parse_from_str(day, DATE).map_err(|_| format!("{day:?} is no date"))?;
    if draft.all_day {
        return Ok(PartialDateTime::from_date_timestamp(
            date.and_time(NaiveTime::MIN).and_utc().timestamp(),
        ));
    }
    let end = date
        .and_hms_opt(23, 59, 59)
        .ok_or("the last day is no valid date")?;
    Ok(match zone(draft)? {
        Some(zone) => PartialDateTime::from_utc_timestamp(
            in_zone(zone, &end).map_or_else(|| end.and_utc().timestamp(), |time| time.timestamp()),
        ),
        None => PartialDateTime::from_naive_timestamp(end.and_utc().timestamp()),
    })
}

fn weekday(day: u8) -> ICalendarWeekday {
    match day {
        0 => ICalendarWeekday::Monday,
        1 => ICalendarWeekday::Tuesday,
        2 => ICalendarWeekday::Wednesday,
        3 => ICalendarWeekday::Thursday,
        4 => ICalendarWeekday::Friday,
        5 => ICalendarWeekday::Saturday,
        _ => ICalendarWeekday::Sunday,
    }
}

fn day_number(day: ICalendarWeekday) -> u8 {
    match day {
        ICalendarWeekday::Monday => 0,
        ICalendarWeekday::Tuesday => 1,
        ICalendarWeekday::Wednesday => 2,
        ICalendarWeekday::Thursday => 3,
        ICalendarWeekday::Friday => 4,
        ICalendarWeekday::Saturday => 5,
        ICalendarWeekday::Sunday => 6,
    }
}

/// The first display alarm of the event, by its index among the calendar's components.
fn display_alarm(calendar: &ICalendar, index: usize) -> Option<u32> {
    calendar.components[index]
        .component_ids
        .iter()
        .copied()
        .find(|child| {
            calendar
                .components
                .get(*child as usize)
                .is_some_and(|alarm| {
                    alarm.component_type == ICalendarComponentType::VAlarm
                        && alarm
                            .property(&ICalendarProperty::Action)
                            .and_then(|entry| entry.values.first())
                            == Some(&ICalendarValue::Action(ICalendarAction::Display))
                })
        })
}

/// Minutes before the start of the first display alarm, if it is relative to the start.
fn reminder_of(calendar: &ICalendar, index: usize) -> Option<u32> {
    let alarm = &calendar.components[display_alarm(calendar, index)? as usize];
    let trigger = alarm.property(&ICalendarProperty::Trigger)?;
    match trigger.values.first()? {
        ICalendarValue::Duration(duration) if duration.as_seconds() <= 0 => {
            u32::try_from(duration.as_seconds().unsigned_abs() / 60).ok()
        }
        _ => None,
    }
}

/// Replaces the first display alarm (or adds one) with one `minutes` before the start; None
/// removes it. Other alarms stay. Returns the event's index (a removal may move it).
fn write_reminder(calendar: &mut ICalendar, mut index: usize, minutes: Option<u32>) -> usize {
    if let Some(alarm) = display_alarm(calendar, index) {
        calendar.remove_component_ids(&[alarm]);
        if (alarm as usize) < index {
            index -= 1;
        }
    }
    let Some(minutes) = minutes else {
        return index;
    };
    let mut alarm = ICalendarComponent::new(ICalendarComponentType::VAlarm);
    alarm.add_property(ICalendarProperty::Action, ICalendarAction::Display);
    alarm.add_property(ICalendarProperty::Description, REMINDER);
    alarm.add_property(
        ICalendarProperty::Trigger,
        ICalendarDuration {
            neg: minutes > 0,
            minutes,
            ..ICalendarDuration::default()
        },
    );
    let id = push(calendar, alarm);
    calendar.components[index].component_ids.push(id);
    index
}

/// The draft of the event `index`.
fn draft_of(calendar: &ICalendar, index: usize, calendar_id: i64) -> Option<EventDraft> {
    let event = calendar.components.get(index)?;
    let text =
        |property: ICalendarProperty| crate::ical::text(event, &property).unwrap_or_default();
    let start_entry = event.property(&ICalendarProperty::Dtstart)?;
    let start_value = start_entry.values.first()?.as_partial_date_time()?;
    let all_day = !start_value.has_time();
    let zones = calendar.build_tz_resolver();
    let zone = start_entry
        .tz_id()
        .and_then(|id| zones.resolve(id))
        .filter(|zone| !zone.is_floating())
        .or(start_value.has_zone().then_some(Tz::UTC));
    let start = local(start_value, zone)?;
    let end = end_of(event, start, all_day, zone);
    let (start_text, end_text) = format_span(all_day, start, end);
    let (repeat, custom_repeat) = repeat_of(event, zone);
    Some(EventDraft {
        calendar: calendar_id,
        summary: text(ICalendarProperty::Summary),
        location: text(ICalendarProperty::Location),
        description: text(ICalendarProperty::Description),
        all_day,
        start: start_text,
        end: end_text,
        time_zone: zone
            .and_then(|zone| zone.name())
            .map(std::borrow::Cow::into_owned),
        repeat,
        custom_repeat,
        reminder_minutes: reminder_of(calendar, index),
        attendees: event
            .properties(&ICalendarProperty::Attendee)
            .filter_map(imip::person)
            .collect(),
    })
}

/// A DATE or DATE-TIME as the wall clock of `zone` (a UTC time moved into it).
fn local(value: &PartialDateTime, zone: Option<Tz>) -> Option<NaiveDateTime> {
    let parsed = value.to_date_time()?;
    match (parsed.offset, zone) {
        (Some(offset), Some(zone)) => {
            let instant =
                parsed.date_time - TimeDelta::seconds(i64::from(offset.local_minus_utc()));
            Some(zone.from_utc_datetime(&instant).naive_local())
        }
        _ => Some(parsed.date_time),
    }
}

/// DTEND, else DTSTART plus DURATION, else (RFC 5545, 3.6.1) the start, or one day.
fn end_of(
    event: &ICalendarComponent,
    start: NaiveDateTime,
    all_day: bool,
    zone: Option<Tz>,
) -> NaiveDateTime {
    let end = event
        .property(&ICalendarProperty::Dtend)
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_partial_date_time)
        .and_then(|value| local(value, zone));
    let duration = event
        .property(&ICalendarProperty::Duration)
        .and_then(|entry| entry.values.first())
        .and_then(|value| match value {
            ICalendarValue::Duration(duration) => duration.to_time_delta(),
            _ => None,
        });
    match (end, duration) {
        (Some(end), _) => end.max(start),
        (None, Some(duration)) => start + duration,
        (None, None) if all_day => start + TimeDelta::days(1),
        (None, None) => start,
    }
}

/// The RRULE as the editor offers it; else (None, true) for a rule it cannot show.
fn repeat_of(event: &ICalendarComponent, zone: Option<Tz>) -> (Option<Repeat>, bool) {
    let rules: Vec<&ICalendarRecurrenceRule> = event
        .properties(&ICalendarProperty::Rrule)
        .filter_map(|entry| match entry.values.first() {
            Some(ICalendarValue::RecurrenceRule(rule)) => Some(rule.as_ref()),
            _ => None,
        })
        .collect();
    let [rule] = rules.as_slice() else {
        return (None, !rules.is_empty() || is_recurring(event));
    };
    let start = event
        .property(&ICalendarProperty::Dtstart)
        .and_then(|entry| entry.values.first()?.as_partial_date_time())
        .and_then(|value| local(value, zone));
    match simple_repeat(rule, start, zone) {
        Some(repeat) if !event.has_property(&ICalendarProperty::Rdate) => (Some(repeat), false),
        _ => (None, true),
    }
}

/// The last day of a rule that ends at `until`, for a series starting at `start`: the day
/// before if it ends earlier in the day than its occurrences start.
fn last_day(
    until: &PartialDateTime,
    start: Option<NaiveDateTime>,
    zone: Option<Tz>,
) -> Option<NaiveDate> {
    let end = local(until, zone)?;
    let day = end.date();
    if until.has_time() && start.is_some_and(|start| end.time() < start.time()) {
        day.pred_opt()
    } else {
        Some(day)
    }
}

fn simple_repeat(
    rule: &ICalendarRecurrenceRule,
    start: Option<NaiveDateTime>,
    zone: Option<Tz>,
) -> Option<Repeat> {
    let frequency = match rule.freq {
        ICalendarFrequency::Daily => Frequency::Daily,
        ICalendarFrequency::Weekly => Frequency::Weekly,
        ICalendarFrequency::Monthly => Frequency::Monthly,
        ICalendarFrequency::Yearly => Frequency::Yearly,
        _ => return None,
    };
    let plain = rule.bysecond.is_empty()
        && rule.byminute.is_empty()
        && rule.byhour.is_empty()
        && rule.bymonthday.is_empty()
        && rule.byyearday.is_empty()
        && rule.byweekno.is_empty()
        && rule.bymonth.is_empty()
        && rule.bysetpos.is_empty()
        && rule.rscale.is_none()
        && (rule.byday.is_empty()
            || (frequency == Frequency::Weekly
                && rule.byday.iter().all(|day| day.ordwk.is_none())));
    if !plain {
        return None;
    }
    let end = match (&rule.until, rule.count) {
        (Some(until), _) => {
            RepeatEnd::Until(last_day(until, start, zone)?.format(DATE).to_string())
        }
        (None, Some(count)) => RepeatEnd::Count(count),
        (None, None) => RepeatEnd::Never,
    };
    Some(Repeat {
        frequency,
        interval: u32::from(rule.interval.unwrap_or(1)),
        weekdays: rule
            .byday
            .iter()
            .map(|day| day_number(day.weekday))
            .collect(),
        end,
    })
}

/// The weekday (0 = Monday) of the draft's start, for a weekly rule without days.
pub(crate) fn start_weekday(draft: &EventDraft) -> Option<u8> {
    let (start, _) = span(draft)?;
    u8::try_from(start.weekday().num_days_from_monday()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ical::{instance_at, read};

    fn draft(start: &str, end: &str) -> EventDraft {
        EventDraft {
            calendar: 1,
            summary: "Rowing".to_owned(),
            location: "Boathouse".to_owned(),
            description: String::new(),
            all_day: false,
            start: start.to_owned(),
            end: end.to_owned(),
            time_zone: Some("Europe/Berlin".to_owned()),
            repeat: None,
            custom_repeat: false,
            reminder_minutes: Some(15),
            attendees: Vec::new(),
        }
    }

    fn utc_of(text: &str) -> i64 {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
            .expect("time")
            .and_utc()
            .timestamp()
    }

    const NOW: i64 = 1_767_225_600;

    fn window() -> (i64, i64) {
        (NOW - 400 * 86_400, NOW + 800 * 86_400)
    }

    #[test]
    fn a_new_event_has_a_zone_an_alarm_and_reads_back() {
        let text = new_event(&draft("2026-03-27T18:00", "2026-03-27T19:30"), NOW).expect("new");
        for expected in [
            "DTSTART;TZID=Europe/Berlin:20260327T180000",
            "DTEND;TZID=Europe/Berlin:20260327T193000",
            "BEGIN:VTIMEZONE",
            "TZID:Europe/Berlin",
            "BEGIN:VALARM",
            "TRIGGER:-PT15M",
            "SEQUENCE:0",
            "SUMMARY:Rowing",
        ] {
            assert!(text.contains(expected), "{expected} missing:\n{text}");
        }
        let read = read(&text, window());
        assert_eq!(read.occurrences.len(), 1);
        assert_eq!(read.occurrences[0].start, utc_of("2026-03-27 17:00"));
        let back = super::draft(&text, 1, None).expect("draft");
        assert_eq!(back, draft("2026-03-27T18:00", "2026-03-27T19:30"));
    }

    #[test]
    fn an_all_day_event_across_daylight_saving_time_keeps_whole_days() {
        let mut holiday = draft("2026-03-28", "2026-03-30");
        holiday.all_day = true;
        holiday.time_zone = None;
        holiday.reminder_minutes = None;
        let text = new_event(&holiday, NOW).expect("new");
        assert!(text.contains("DTSTART;VALUE=DATE:20260328"), "{text}");
        assert!(text.contains("DTEND;VALUE=DATE:20260331"), "{text}");
        let occurrence = &read(&text, window()).occurrences[0];
        assert!(occurrence.all_day && occurrence.floating);
        assert_eq!(occurrence.end - occurrence.start, 3 * 86_400);
        assert_eq!(super::draft(&text, 1, None), Some(holiday));
    }

    #[test]
    fn a_series_edit_bumps_sequence_and_keeps_unknown_properties() {
        let mut series = draft("2026-03-02T18:00", "2026-03-02T19:00");
        series.repeat = Some(Repeat {
            frequency: Frequency::Weekly,
            interval: 1,
            weekdays: vec![0, 3],
            end: RepeatEnd::Until("2026-04-30".to_owned()),
        });
        let created = new_event(&series, NOW).expect("new");
        let text = created.replace("END:VEVENT", "X-CUSTOM;X-PARAM=1:keep me\r\nEND:VEVENT");
        assert!(
            text.contains("RRULE:FREQ=WEEKLY;UNTIL=20260430T215959Z;BYDAY=MO,TH"),
            "{text}"
        );
        let mut changed = series.clone();
        changed.summary = "Rowing (indoor)".to_owned();
        let edited = edit_series(&text, &changed, NOW + 60).expect("edit");
        assert!(edited.contains("SEQUENCE:1"), "{edited}");
        assert!(edited.contains("X-CUSTOM;X-PARAM=1:keep me"), "{edited}");
        assert!(edited.contains("SUMMARY:Rowing (indoor)"), "{edited}");
        assert_eq!(super::draft(&edited, 1, None), Some(changed));
    }

    #[test]
    fn one_occurrence_is_changed_by_an_override_and_deleted_by_an_exdate() {
        let mut series = draft("2026-03-02T18:00", "2026-03-02T19:00");
        series.repeat = Some(Repeat {
            frequency: Frequency::Daily,
            interval: 1,
            weekdays: Vec::new(),
            end: RepeatEnd::Count(5),
        });
        let text = new_event(&series, NOW).expect("new");
        // 3 March 18:00 CET is 17:00 UTC.
        let third = instance_at(&text, utc_of("2026-03-03 17:00"), false).expect("instance");
        let shown = super::draft(&text, 1, Some(&third)).expect("occurrence draft");
        assert_eq!(shown.start, "2026-03-03T18:00");
        assert_eq!(shown.repeat, None);
        let moved = EventDraft {
            start: "2026-03-03T20:00".to_owned(),
            end: "2026-03-03T21:00".to_owned(),
            ..shown
        };
        let edited = edit_occurrence(&text, &third, &moved, NOW + 60).expect("override");
        assert!(
            edited.contains("RECURRENCE-ID;TZID=Europe/Berlin:20260303T180000"),
            "{edited}"
        );
        let starts: Vec<i64> = read(&edited, window())
            .occurrences
            .iter()
            .map(|o| o.start)
            .collect();
        assert_eq!(starts.len(), 5);
        assert!(starts.contains(&utc_of("2026-03-03 19:00")));
        assert!(!starts.contains(&utc_of("2026-03-03 17:00")));

        let moved_instance =
            instance_at(&edited, utc_of("2026-03-03 19:00"), false).expect("moved");
        let gone = delete_occurrence(&edited, &moved_instance, NOW + 120).expect("exdate");
        assert!(
            gone.contains("EXDATE;TZID=Europe/Berlin:20260303T180000"),
            "{gone}"
        );
        assert!(!gone.contains("RECURRENCE-ID"), "{gone}");
        assert_eq!(read(&gone, window()).occurrences.len(), 4);
        assert!(
            gone.contains("SEQUENCE:2") || gone.contains("SEQUENCE:1"),
            "{gone}"
        );
    }

    /// A daily series at 18:00 in Berlin (2 to 6 March): the 3rd changed (`moved_to`: its new
    /// start and end, else only its title), the 4th deleted.
    fn series_with_exceptions(moved_to: Option<(&str, &str)>) -> String {
        let mut series = draft("2026-03-02T18:00", "2026-03-02T19:00");
        series.reminder_minutes = None;
        series.repeat = Some(Repeat {
            frequency: Frequency::Daily,
            interval: 1,
            weekdays: Vec::new(),
            end: RepeatEnd::Count(5),
        });
        let text = new_event(&series, NOW).expect("new");
        let third = instance_at(&text, utc_of("2026-03-03 17:00"), false).expect("third");
        let mut changed = super::draft(&text, 1, Some(&third)).expect("draft");
        changed.summary = "Rowing (changed)".to_owned();
        if let Some((start, end)) = moved_to {
            (changed.start, changed.end) = (start.to_owned(), end.to_owned());
        }
        let text = edit_occurrence(&text, &third, &changed, NOW).expect("override");
        let fourth = instance_at(&text, utc_of("2026-03-04 17:00"), false).expect("fourth");
        delete_occurrence(&text, &fourth, NOW).expect("exdate")
    }

    fn occurrences(text: &str) -> Vec<(i64, Option<String>)> {
        read(text, window())
            .occurrences
            .into_iter()
            .map(|occurrence| (occurrence.start, occurrence.summary))
            .collect()
    }

    #[test]
    fn moving_the_series_moves_its_exceptions_along() {
        let text = series_with_exceptions(None);
        let mut moved = super::draft(&text, 1, None).expect("series");
        (moved.start, moved.end) = ("2026-03-02T20:00".to_owned(), "2026-03-02T21:00".to_owned());
        let edited = edit_series(&text, &moved, NOW + 60).expect("moved");
        for expected in [
            "EXDATE;TZID=Europe/Berlin:20260304T200000",
            "RECURRENCE-ID;TZID=Europe/Berlin:20260303T200000",
            "DTSTART;TZID=Europe/Berlin:20260303T200000",
        ] {
            assert!(edited.contains(expected), "{expected} missing:\n{edited}");
        }
        let seen = occurrences(&edited);
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(seen.contains(&(
            utc_of("2026-03-03 19:00"),
            Some("Rowing (changed)".to_owned())
        )));
        assert!(
            !seen
                .iter()
                .any(|(start, _)| *start == utc_of("2026-03-04 19:00"))
        );

        // To all-day: the exceptions become dates.
        let mut all_day = super::draft(&edited, 1, None).expect("series");
        all_day.all_day = true;
        all_day.time_zone = None;
        (all_day.start, all_day.end) = ("2026-03-02".to_owned(), "2026-03-02".to_owned());
        let edited = edit_series(&edited, &all_day, NOW + 120).expect("all-day");
        for expected in [
            "EXDATE;VALUE=DATE:20260304",
            "RECURRENCE-ID;VALUE=DATE:20260303",
            "DTSTART;VALUE=DATE:20260303",
        ] {
            assert!(edited.contains(expected), "{expected} missing:\n{edited}");
        }
        let seen = occurrences(&edited);
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(seen.contains(&(
            utc_of("2026-03-03 00:00"),
            Some("Rowing (changed)".to_owned())
        )));
    }

    #[test]
    fn a_weekly_series_moved_to_another_day_repeats_on_the_new_weekday() {
        let mut series = draft("2026-06-02", "2026-06-02");
        (series.all_day, series.time_zone, series.reminder_minutes) = (true, None, None);
        series.repeat = Some(Repeat {
            frequency: Frequency::Weekly,
            interval: 1,
            weekdays: vec![1],
            end: RepeatEnd::Until("2026-06-23".to_owned()),
        });
        let text = new_event(&series, NOW).expect("new");
        let second = instance_at(&text, utc_of("2026-06-09 00:00"), true).expect("second");
        let text = delete_occurrence(&text, &second, NOW).expect("exdate");
        let mut moved = super::draft(&text, 1, None).expect("series");
        (moved.start, moved.end) = ("2026-06-03".to_owned(), "2026-06-03".to_owned());
        let edited = edit_series(&text, &moved, NOW + 60).expect("moved");
        for expected in [
            "BYDAY=WE",
            "EXDATE;VALUE=DATE:20260610",
            "DTSTART;VALUE=DATE:20260603",
        ] {
            assert!(edited.contains(expected), "{expected} missing:\n{edited}");
        }
        let starts: Vec<i64> = occurrences(&edited)
            .iter()
            .map(|(start, _)| *start)
            .collect();
        assert_eq!(
            starts,
            [utc_of("2026-06-03 00:00"), utc_of("2026-06-17 00:00")]
        );

        // Days the user changes in the same edit are kept as given.
        let mut chosen = super::draft(&edited, 1, None).expect("series");
        (chosen.start, chosen.end) = ("2026-06-04".to_owned(), "2026-06-04".to_owned());
        if let Some(repeat) = &mut chosen.repeat {
            repeat.weekdays = vec![3, 4];
        }
        let edited = edit_series(&edited, &chosen, NOW + 120).expect("chosen");
        assert!(edited.contains("BYDAY=TH,FR"), "{edited}");
    }

    #[test]
    fn all_weekdays_follow_across_the_week_and_by_the_local_date() {
        // Monday and Wednesday 00:30 in Berlin: Sunday and Tuesday in UTC.
        let mut series = draft("2026-06-01T00:30", "2026-06-01T01:00");
        series.repeat = Some(Repeat {
            frequency: Frequency::Weekly,
            interval: 1,
            weekdays: vec![0, 2],
            end: RepeatEnd::Count(4),
        });
        let text = new_event(&series, NOW).expect("new");
        let mut moved = super::draft(&text, 1, None).expect("series");
        (moved.start, moved.end) = ("2026-05-31T00:30".to_owned(), "2026-05-31T01:00".to_owned());
        // The end changes in the same edit; the days were left as they were.
        if let Some(repeat) = &mut moved.repeat {
            repeat.end = RepeatEnd::Count(3);
        }
        let edited = edit_series(&text, &moved, NOW + 60).expect("moved");
        assert!(edited.contains("COUNT=3;BYDAY=TU,SU"), "{edited}");
        let starts: Vec<i64> = occurrences(&edited)
            .iter()
            .map(|(start, _)| *start)
            .collect();
        assert_eq!(
            starts,
            [
                utc_of("2026-05-30 22:30"),
                utc_of("2026-06-01 22:30"),
                utc_of("2026-06-06 22:30"),
            ]
        );
    }

    /// An event on Sunday 4 January 2026, 18:00 in Berlin, repeating by `rule`.
    fn sundays(rule: &str) -> String {
        new_event(&draft("2026-01-04T18:00", "2026-01-04T19:00"), NOW)
            .expect("new")
            .replace("END:VEVENT", &format!("RRULE:{rule}\r\nEND:VEVENT"))
    }

    fn starts(text: &str) -> Vec<i64> {
        occurrences(text).iter().map(|(start, _)| *start).collect()
    }

    #[test]
    fn a_new_time_keeps_the_first_day_of_the_week_of_the_rule() {
        let text = sundays("FREQ=WEEKLY;COUNT=4;INTERVAL=2;BYDAY=TU,SU;WKST=SU");
        let mut later = super::draft(&text, 1, None).expect("series");
        (later.start, later.end) = ("2026-01-04T20:00".to_owned(), "2026-01-04T21:00".to_owned());
        let edited = edit_series(&text, &later, NOW + 60).expect("edit");
        assert!(edited.contains("WKST=SU"), "{edited}");
        let two_hours_later: Vec<i64> = starts(&text).iter().map(|start| start + 7_200).collect();
        assert_eq!(starts(&edited), two_hours_later);

        // It says nothing about a rule that is no longer weekly.
        if let Some(repeat) = &mut later.repeat {
            (repeat.frequency, repeat.weekdays) = (Frequency::Daily, Vec::new());
        }
        let edited = edit_series(&text, &later, NOW + 60).expect("edit");
        assert!(!edited.contains("WKST"), "{edited}");
    }

    #[test]
    fn the_days_of_one_week_stay_together_when_a_fortnightly_series_moves() {
        let text = new_event(&draft("2026-01-05T18:00", "2026-01-05T19:00"), NOW)
            .expect("new")
            .replace(
                "END:VEVENT",
                "RRULE:FREQ=WEEKLY;COUNT=4;INTERVAL=2;BYDAY=MO,FR\r\nEND:VEVENT",
            );
        let mut moved = super::draft(&text, 1, None).expect("series");
        (moved.start, moved.end) = ("2026-01-04T18:00".to_owned(), "2026-01-04T19:00".to_owned());
        let edited = edit_series(&text, &moved, NOW + 60).expect("edit");
        let a_day_earlier: Vec<i64> = starts(&text).iter().map(|start| start - 86_400).collect();
        assert_eq!(starts(&edited), a_day_earlier, "{edited}");
    }

    #[test]
    fn a_rule_ending_before_the_last_days_occurrence_gains_none_by_an_edit() {
        // 1:00 on 7 January in Berlin: the last occurrence is on the 6th.
        let text = sundays("FREQ=DAILY;UNTIL=20260107T000000Z");
        let mut later = super::draft(&text, 1, None).expect("series");
        assert_eq!(
            later.repeat.as_ref().map(|repeat| repeat.end.clone()),
            Some(RepeatEnd::Until("2026-01-06".to_owned()))
        );
        (later.start, later.end) = ("2026-01-04T20:00".to_owned(), "2026-01-04T21:00".to_owned());
        let edited = edit_series(&text, &later, NOW + 60).expect("edit");
        assert_eq!(starts(&text).len(), 3);
        assert_eq!(starts(&edited).len(), 3, "{edited}");
    }

    #[test]
    fn an_override_for_an_answer_is_at_the_time_of_its_occurrence() {
        let text = sundays("FREQ=WEEKLY;COUNT=3");
        let second = instance_at(&text, utc_of("2026-01-11 17:00"), false).expect("second");
        let (answered, _) = with_override(&text, &second).expect("override");
        let seen = |text: &str| -> Vec<(i64, i64)> {
            read(text, window())
                .occurrences
                .iter()
                .map(|occurrence| (occurrence.start, occurrence.end))
                .collect()
        };
        assert_eq!(seen(&answered.to_string()), seen(&text));
    }

    #[test]
    fn a_rule_the_editor_cannot_show_refuses_to_move_to_another_day() {
        let text = new_event(&draft("2026-06-09T18:00", "2026-06-09T19:00"), NOW)
            .expect("new")
            .replace(
                "END:VEVENT",
                "RRULE:FREQ=MONTHLY;COUNT=3;BYDAY=2TU\r\nEND:VEVENT",
            );
        let series = super::draft(&text, 1, None).expect("series");
        assert!(series.custom_repeat && series.repeat.is_none());
        let mut later = series.clone();
        (later.start, later.end) = ("2026-06-09T19:00".to_owned(), "2026-06-09T20:00".to_owned());
        let edited = edit_series(&text, &later, NOW + 60).expect("same day");
        assert!(edited.contains("BYDAY=2TU"), "{edited}");
        let mut moved = series;
        (moved.start, moved.end) = ("2026-06-10T18:00".to_owned(), "2026-06-10T19:00".to_owned());
        assert!(edit_series(&text, &moved, NOW + 60).is_err());
    }

    #[test]
    fn an_occurrence_the_user_moved_keeps_its_time_when_the_series_moves() {
        let text = series_with_exceptions(Some(("2026-03-03T21:00", "2026-03-03T22:00")));
        let mut moved = super::draft(&text, 1, None).expect("series");
        (moved.start, moved.end) = ("2026-03-02T19:00".to_owned(), "2026-03-02T20:00".to_owned());
        let edited = edit_series(&text, &moved, NOW + 60).expect("moved");
        assert!(
            edited.contains("RECURRENCE-ID;TZID=Europe/Berlin:20260303T190000"),
            "{edited}"
        );
        let seen = occurrences(&edited);
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(seen.contains(&(
            utc_of("2026-03-03 20:00"),
            Some("Rowing (changed)".to_owned())
        )));
        assert!(
            !seen
                .iter()
                .any(|(start, _)| *start == utc_of("2026-03-03 18:00"))
        );
    }

    #[test]
    fn invalid_drafts_are_refused() {
        assert!(new_event(&draft("2026-03-02T18:00", "2026-03-02T17:00"), NOW).is_err());
        let mut nowhere = draft("2026-03-02T18:00", "2026-03-02T19:00");
        nowhere.time_zone = Some("Mars/Olympus".to_owned());
        assert!(new_event(&nowhere, NOW).is_err());
        assert!(new_event(&draft("yesterday", "today"), NOW).is_err());
    }
}
