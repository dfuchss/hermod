//! Placing agenda items in the viewer's days, without the browser: times are given as UTC
//! seconds plus the viewer's UTC offset (a function, as it changes with daylight saving time).
//! "Local seconds" are the viewer's wall-clock time read as if it were UTC; days count from
//! 1970-01-01 in that clock.

use hermod_protocol::{AgendaItem, AgendaQuery, EventTime};
use jiff::Timestamp;
use jiff::tz::TimeZone;

pub(crate) const DAY: i64 = 86_400;

/// The wall-clock start and end of a time: floating times are already wall clock.
pub(crate) fn local_span(
    start: i64,
    end: i64,
    floating: bool,
    offset_at: impl Fn(i64) -> i32,
) -> (i64, i64) {
    if floating {
        (start, end)
    } else {
        (
            start + i64::from(offset_at(start)),
            end + i64::from(offset_at(end)),
        )
    }
}

/// The local day of a UTC instant.
pub(crate) fn local_day(utc: i64, offset_at: impl Fn(i64) -> i32) -> i64 {
    (utc + i64::from(offset_at(utc))).div_euclid(DAY)
}

/// The query for `days` local days from `first_day` on.
pub(crate) fn query_for(first_day: i64, days: i64, offset_at: impl Fn(i64) -> i32) -> AgendaQuery {
    let local_start = first_day * DAY;
    let local_end = (first_day + days) * DAY;
    // The offset at the local midnight is close enough to find the instant (it is off by the
    // change only during the night daylight saving time changes).
    AgendaQuery {
        start: local_start - i64::from(offset_at(local_start)),
        end: local_end - i64::from(offset_at(local_end)),
        local_start,
        local_end,
    }
}

/// Monday of the week of `day` (1970-01-01 was a Thursday).
pub(crate) fn week_start(day: i64) -> i64 {
    day - (day + 3).rem_euclid(7)
}

/// An agenda item in local seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placed {
    pub item: AgendaItem,
    pub start: i64,
    pub end: i64,
}

impl Placed {
    pub(crate) fn new(item: AgendaItem, offset_at: impl Fn(i64) -> i32) -> Self {
        let (start, end) = local_span(item.start, item.end, item.floating, offset_at);
        Self {
            item,
            start,
            end: end.max(start),
        }
    }

    /// Whether it takes place on the local `day` (one without duration on the day it starts).
    pub(crate) fn on(&self, day: i64) -> bool {
        let (day_start, day_end) = (day * DAY, (day + 1) * DAY);
        self.start < day_end
            && (self.end > day_start || (self.end == self.start && self.start >= day_start))
    }

    /// Minutes since the day's midnight where it starts and ends on `day` (clipped to it).
    pub(crate) fn minutes_on(&self, day: i64) -> (i64, i64) {
        let day_start = day * DAY;
        let start = (self.start - day_start).clamp(0, DAY) / 60;
        let end = (self.end - day_start).clamp(0, DAY) / 60;
        (start, end.max(start))
    }
}

/// The days in `first_day..first_day + days` that have items, each with its items by start.
/// An item spanning days is on each of them.
pub(crate) fn by_day(items: &[Placed], first_day: i64, days: i64) -> Vec<(i64, Vec<Placed>)> {
    (first_day..first_day + days)
        .filter_map(|day| {
            let on_day: Vec<Placed> = items.iter().filter(|item| item.on(day)).cloned().collect();
            (!on_day.is_empty()).then_some((day, on_day))
        })
        .collect()
}

/// Lanes for the timed items of one day, so overlapping ones sit side by side: the lane of each
/// item (in order) and the number of lanes.
pub(crate) fn lanes(spans: &[(i64, i64)]) -> (Vec<usize>, usize) {
    let mut lane_ends: Vec<i64> = Vec::new();
    let assigned = spans
        .iter()
        .map(|&(start, end)| {
            let end = end.max(start + 15);
            if let Some(lane) = lane_ends.iter().position(|&lane_end| lane_end <= start) {
                lane_ends[lane] = end;
                lane
            } else {
                lane_ends.push(end);
                lane_ends.len() - 1
            }
        })
        .collect();
    (assigned, lane_ends.len().max(1))
}

/// Local seconds formatted with a `strftime` pattern.
pub(crate) fn format_local(local: i64, pattern: &str) -> String {
    Timestamp::from_second(local).map_or_else(
        |_| String::new(),
        |time| {
            time.to_zoned_datetime(TimeZone::UTC)
                .strftime(pattern)
                .to_string()
        },
    )
}

/// The heading of a day: `Today`, `Tomorrow`, `Yesterday` or the weekday; then the date.
pub(crate) fn day_label(day: i64, today: i64) -> (String, String) {
    // Saturating: the week grid passes `i64::MIN` for no relative names at all.
    let name = match day.saturating_sub(today) {
        0 => "Today".to_owned(),
        1 => "Tomorrow".to_owned(),
        -1 => "Yesterday".to_owned(),
        _ => format_local(day * DAY, "%A"),
    };
    (name, format_local(day * DAY, "%-d %B %Y"))
}

/// The time of an item on `day`: `All day`, `09:00 – 10:00`, or for one continuing from or into
/// another day `until 10:00`, `from 22:00`, `all day` (in between).
pub(crate) fn time_label(placed: &Placed, day: i64) -> String {
    if placed.item.all_day {
        return "All day".to_owned();
    }
    let (day_start, day_end) = (day * DAY, (day + 1) * DAY);
    let starts = placed.start >= day_start;
    let ends = placed.end <= day_end;
    let start = format_local(placed.start, "%H:%M");
    let end = format_local(placed.end, "%H:%M");
    match (starts, ends) {
        (true, true) if placed.start == placed.end => start,
        (true, true) => format!("{start} – {end}"),
        (true, false) => format!("from {start}"),
        (false, true) => format!("until {end}"),
        (false, false) => "All day".to_owned(),
    }
}

/// The title of a range of days, e.g. `9 – 15 March 2027` or `30 March – 5 April 2027`.
pub(crate) fn range_label(first_day: i64, days: i64) -> String {
    let last = (first_day + days - 1) * DAY;
    let first = first_day * DAY;
    let same_month = format_local(first, "%Y-%m") == format_local(last, "%Y-%m");
    let same_year = format_local(first, "%Y") == format_local(last, "%Y");
    let start = match (same_month, same_year) {
        (true, _) => format_local(first, "%-d"),
        (false, true) => format_local(first, "%-d %B"),
        (false, false) => format_local(first, "%-d %B %Y"),
    };
    format!("{start} – {}", format_local(last, "%-d %B %Y"))
}

/// When an invitation's event takes place, in the viewer's time: `Wed, 10 March 2027, 10:00 –
/// 11:00`, or for all-day events the dates.
pub(crate) fn event_time_label(time: EventTime, offset_at: impl Fn(i64) -> i32) -> String {
    let (start, end) = local_span(time.start, time.end, time.floating, offset_at);
    if time.all_day {
        let last = (end - DAY).max(start);
        if last.div_euclid(DAY) == start.div_euclid(DAY) {
            return format!("{}, all day", format_local(start, "%a, %-d %B %Y"));
        }
        return format!(
            "{} – {}, all day",
            format_local(start, "%a, %-d %B"),
            format_local(last, "%a, %-d %B %Y")
        );
    }
    if start.div_euclid(DAY) == end.div_euclid(DAY) || end == start {
        return format!(
            "{}, {} – {}",
            format_local(start, "%a, %-d %B %Y"),
            format_local(start, "%H:%M"),
            format_local(end, "%H:%M")
        );
    }
    format!(
        "{} – {}",
        format_local(start, "%a, %-d %B %Y %H:%M"),
        format_local(end, "%a, %-d %B %Y %H:%M")
    )
}

/// A calendar colour for the styles: only `#rrggbb` passes (the backend checks too).
pub(crate) fn safe_color(color: Option<&str>) -> Option<String> {
    let hex = color?.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| format!("#{hex}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_protocol::EventStatus;

    /// Two hours east of UTC.
    fn east(_utc: i64) -> i32 {
        7_200
    }

    fn item(start: i64, end: i64, floating: bool, all_day: bool) -> AgendaItem {
        AgendaItem {
            event: 1,
            calendar: 1,
            calendar_name: "Personal".to_owned(),
            color: None,
            start,
            end,
            floating,
            all_day,
            summary: Some("Event".to_owned()),
            location: None,
            status: EventStatus::Confirmed,
        }
    }

    /// 2027-03-10, a Wednesday.
    const WEDNESDAY: i64 = 20_887;

    #[test]
    fn zoned_times_move_to_the_viewer_and_floating_ones_stay() {
        let zoned = Placed::new(
            item(
                WEDNESDAY * DAY + 23 * 3_600,
                WEDNESDAY * DAY + 24 * 3_600,
                false,
                false,
            ),
            east,
        );
        // 23:00 UTC is 01:00 the next day two hours east.
        assert!(!zoned.on(WEDNESDAY));
        assert!(zoned.on(WEDNESDAY + 1));
        assert_eq!(time_label(&zoned, WEDNESDAY + 1), "01:00 – 02:00");
        let floating = Placed::new(
            item(
                WEDNESDAY * DAY + 23 * 3_600,
                WEDNESDAY * DAY + 24 * 3_600,
                true,
                false,
            ),
            east,
        );
        assert!(floating.on(WEDNESDAY));
        assert_eq!(time_label(&floating, WEDNESDAY), "23:00 – 00:00");
    }

    #[test]
    fn a_multi_day_event_is_on_each_of_its_days() {
        let trip = Placed::new(
            item(
                WEDNESDAY * DAY + 20 * 3_600,
                (WEDNESDAY + 2) * DAY + 9 * 3_600,
                true,
                false,
            ),
            east,
        );
        let days: Vec<i64> = by_day(std::slice::from_ref(&trip), WEDNESDAY - 1, 5)
            .into_iter()
            .map(|(day, _)| day)
            .collect();
        assert_eq!(days, vec![WEDNESDAY, WEDNESDAY + 1, WEDNESDAY + 2]);
        assert_eq!(time_label(&trip, WEDNESDAY), "from 20:00");
        assert_eq!(time_label(&trip, WEDNESDAY + 1), "All day");
        assert_eq!(time_label(&trip, WEDNESDAY + 2), "until 09:00");
        let holiday = Placed::new(
            item(WEDNESDAY * DAY, (WEDNESDAY + 1) * DAY, true, true),
            east,
        );
        assert!(holiday.on(WEDNESDAY) && !holiday.on(WEDNESDAY + 1));
    }

    #[test]
    fn days_weeks_and_queries() {
        assert_eq!(week_start(WEDNESDAY), WEDNESDAY - 2);
        assert_eq!(week_start(WEDNESDAY - 2), WEDNESDAY - 2);
        assert_eq!(local_day(WEDNESDAY * DAY - 3_600, east), WEDNESDAY);
        let query = query_for(WEDNESDAY, 7, east);
        assert_eq!(query.local_start, WEDNESDAY * DAY);
        assert_eq!(query.start, WEDNESDAY * DAY - 7_200);
        assert_eq!(query.local_end - query.local_start, 7 * DAY);
        assert_eq!(day_label(WEDNESDAY, WEDNESDAY).0, "Today");
        assert_eq!(day_label(WEDNESDAY + 2, WEDNESDAY).0, "Friday");
        assert_eq!(day_label(WEDNESDAY, 0).1, "10 March 2027");
        assert_eq!(
            day_label(WEDNESDAY, i64::MIN).0,
            "Wednesday",
            "the week grid asks for the plain weekday"
        );
        assert_eq!(range_label(WEDNESDAY - 2, 7), "8 – 14 March 2027");
        assert_eq!(range_label(WEDNESDAY + 19, 7), "29 March – 4 April 2027");
    }

    #[test]
    fn overlapping_events_get_lanes() {
        assert_eq!(
            lanes(&[(540, 600), (570, 630), (600, 660)]),
            (vec![0, 1, 0], 2)
        );
        assert_eq!(lanes(&[]), (vec![], 1));
    }

    #[test]
    fn only_plain_colors_reach_the_styles() {
        assert_eq!(safe_color(Some("#0082c9")).as_deref(), Some("#0082c9"));
        assert_eq!(safe_color(Some("red;background:url(x)")), None);
        assert_eq!(safe_color(Some("#0082c9ff")), None);
    }

    #[test]
    fn invitation_times_read_well() {
        let time = EventTime {
            start: WEDNESDAY * DAY + 9 * 3_600,
            end: WEDNESDAY * DAY + 10 * 3_600,
            floating: false,
            all_day: false,
        };
        assert_eq!(
            event_time_label(time, east),
            "Wed, 10 March 2027, 11:00 – 12:00"
        );
        let holiday = EventTime {
            start: WEDNESDAY * DAY,
            end: (WEDNESDAY + 1) * DAY,
            floating: true,
            all_day: true,
        };
        assert_eq!(
            event_time_label(holiday, east),
            "Wed, 10 March 2027, all day"
        );
    }
}
