//! The alarms (VALARM, RFC 5545, 3.6.6) of a stored event and when they come due.
//!
//! - DISPLAY alarms count, and AUDIO alarms too, shown the same way (Hermod plays no sounds of
//!   its own). EMAIL and PROCEDURE alarms are not a mail client's to run.
//! - A trigger is relative to the start of an occurrence (the default), to its end
//!   (`RELATED=END`), or an absolute UTC time. Relative to an all-day (DATE) start it counts
//!   from local midnight: such times stay wall-clock times ([`Moment::floating`]) until the
//!   scheduler places them in the local zone. An absolute alarm of a series belongs to the
//!   first occurrence that has not ended by then.
//! - REPEAT and DURATION add repetitions (at most [`MAX_REPEAT`]).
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
use calcard::icalendar::{
    ICalendar, ICalendarAction, ICalendarComponent, ICalendarParameterName,
    ICalendarParameterValue, ICalendarProperty, ICalendarRelated, ICalendarValue,
};
use hermod_protocol::Participation;
use hermod_store::Occurrence;
use std::collections::{HashMap, HashSet};

const DAY: i64 = 86_400;

/// Repetitions of one alarm shown at most (REPEAT).
const MAX_REPEAT: i64 = 12;

/// How long before its occurrence's start (or after its end) an alarm may come due and still
/// be found: occurrences this far around a window are expanded for it.
pub(crate) const MAX_LEAD: i64 = 31 * DAY;

/// A time as the store keeps it: UTC seconds, or with `floating` a wall-clock time read as if
/// UTC, which is placed in the local zone when it is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Moment {
    pub(crate) seconds: i64,
    pub(crate) floating: bool,
}

impl Moment {
    pub(crate) fn at(seconds: i64, floating: bool) -> Self {
        Self { seconds, floating }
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
    /// Seconds after the start (negative: before).
    Start(i64),
    /// Seconds after the end.
    End(i64),
    At(Moment),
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
/// floating ones within a day of it, whatever the zone), by due time. `me`: the user's
/// addresses, lowercase.
pub(crate) fn planned(text: &str, window: (i64, i64), me: &[String]) -> Vec<Planned> {
    let reach = (window.0 - MAX_LEAD, window.1 + MAX_LEAD);
    let Some((calendar, described)) = ical::described(text, reach) else {
        return Vec::new();
    };
    let mut alarms_of: HashMap<usize, Vec<Alarm>> = HashMap::new();
    let mut absolute_taken = HashSet::new();
    let mut planned = Vec::new();
    for found in &described {
        if is_cancelled(&found.occurrence) {
            continue;
        }
        let alarms = alarms_of.entry(found.component).or_insert_with(|| {
            if counts(&calendar, found.component, me) {
                alarms(&calendar, found.component)
            } else {
                Vec::new()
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
                dues(alarm, &found.occurrence)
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
    planned.sort_by_key(|planned| planned.due.seconds);
    planned
}

fn within(due: Moment, window: (i64, i64)) -> bool {
    let slack = if due.floating { DAY } else { 0 };
    due.seconds >= window.0 - slack && due.seconds < window.1 + slack
}

fn is_cancelled(occurrence: &Occurrence) -> bool {
    occurrence.status.as_deref() == Some("CANCELLED")
}

/// The due times of `alarm` for `occurrence`: the trigger and its repetitions, without those
/// acknowledged already.
fn dues(alarm: &Alarm, occurrence: &Occurrence) -> Vec<Moment> {
    let first = match alarm.trigger {
        Trigger::Start(offset) => Moment {
            seconds: occurrence.start + offset,
            floating: occurrence.floating,
        },
        Trigger::End(offset) => Moment {
            seconds: occurrence.end + offset,
            floating: occurrence.floating,
        },
        Trigger::At(at) => at,
    };
    (0..=alarm.repeat)
        .map(|repetition| Moment {
            seconds: first.seconds + repetition * alarm.interval,
            ..first
        })
        // A floating time is compared as if it were UTC: off by the zone's offset at most.
        .filter(|due| alarm.acknowledged.is_none_or(|until| due.seconds > until))
        .collect()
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
    calendar.alarms_for_id(id).filter_map(alarm).collect()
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
                    Trigger::End(duration.as_seconds())
                }
                _ => Trigger::Start(duration.as_seconds()),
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
        .filter(|seconds| *seconds > 0);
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
        .map(|moment| moment.seconds);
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
        Some(offset) => Moment {
            seconds: wall - i64::from(offset.local_minus_utc()),
            floating: false,
        },
        None => Moment {
            seconds: wall,
            floating: true,
        },
    })
}
