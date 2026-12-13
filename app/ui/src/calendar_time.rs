//! Placing agenda items in the viewer's days, without the browser: times are given as UTC
//! seconds plus the viewer's UTC offset (a function, as it changes with daylight saving time).
//! "Local seconds" are the viewer's wall-clock time read as if it were UTC; days count from
//! 1970-01-01 in that clock.

use hermod_protocol::{AgendaItem, AgendaQuery, EventTime};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};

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

/// The calendar date of a day number.
fn civil(day: i64) -> Date {
    Timestamp::from_second(day * DAY).map_or_else(
        |_| Date::constant(1970, 1, 1),
        |time| time.to_zoned_datetime(TimeZone::UTC).date(),
    )
}

/// The day number of a calendar date.
fn day_number(date: Date) -> i64 {
    date.to_zoned_datetime(TimeZone::UTC)
        .map_or(0, |zoned| zoned.timestamp().as_second().div_euclid(DAY))
}

/// The first day of the month `months` away from the month of `day` (negative: earlier).
pub(crate) fn month_start(day: i64, months: i32) -> i64 {
    let first = civil(day).first_of_month();
    day_number(
        first
            .checked_add(Span::new().months(months))
            .unwrap_or(first),
    )
}

/// What a month grid shows: whole weeks from `first` on, covering every day of the month of
/// the anchor day, and the month's own days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MonthGrid {
    /// The first day shown: the week start on or before the month's first day.
    pub first: i64,
    /// 4 to 6 (a February starting on the week's first day has 4).
    pub weeks: i64,
    /// The month's first day and the day after its last.
    pub month: (i64, i64),
}

impl MonthGrid {
    pub(crate) fn new(anchor: i64) -> Self {
        let start = month_start(anchor, 0);
        let end = month_start(anchor, 1);
        let first = week_start(start);
        let last = week_start(end - 1) + 7;
        Self {
            first,
            weeks: (last - first) / 7,
            month: (start, end),
        }
    }

    /// The number of days shown.
    pub(crate) fn days(self) -> i64 {
        self.weeks * 7
    }

    /// Whether `day` is one of the month's own (not a neighbouring month's).
    pub(crate) fn in_month(self, day: i64) -> bool {
        (self.month.0..self.month.1).contains(&day)
    }
}

/// How many of `count` events a month cell lists when it has room for `room`, and how many
/// it leaves for "+N more": with more than fit, the last place says how many are left.
pub(crate) fn chips_shown(count: usize, room: usize) -> (usize, usize) {
    if count <= room {
        (count, 0)
    } else {
        let shown = room.saturating_sub(1);
        (shown, count - shown)
    }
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

    /// Whether it covers the whole local `day`: it starts at or before the day's midnight and
    /// ends at or after the next one.
    pub(crate) fn covers(&self, day: i64) -> bool {
        self.start <= day * DAY && self.end >= (day + 1) * DAY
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

/// The items on `day` in the order a month cell lists them: all-day ones first, then by start.
pub(crate) fn day_items(items: &[Placed], day: i64) -> Vec<Placed> {
    let mut on_day: Vec<Placed> = items.iter().filter(|item| item.on(day)).cloned().collect();
    on_day.sort_by_key(|item| (chip_time(item, day).is_some(), item.start));
    on_day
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
/// another day `until 10:00`, `from 22:00`; `All day` too for one covering the whole day.
pub(crate) fn time_label(placed: &Placed, day: i64) -> String {
    if placed.item.all_day || placed.covers(day) {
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
        // Not starting on the day yet ending after it is `covers`, returned above.
        (false, _) => format!("until {end}"),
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

/// The title of a month grid, e.g. `March 2027`.
pub(crate) fn month_label(anchor: i64) -> String {
    format_local(month_start(anchor, 0) * DAY, "%B %Y")
}

/// The time of an item as a month chip shows it: nothing for all-day events, else the start.
pub(crate) fn chip_time(placed: &Placed, day: i64) -> Option<String> {
    let all_day = placed.item.all_day || placed.covers(day);
    (!all_day).then(|| format_local(placed.start.max(day * DAY), "%H:%M"))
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

    /// Days since 1970-01-01 of a date.
    fn day(year: i16, month: i8, date: i8) -> i64 {
        day_number(Date::constant(year, month, date))
    }

    #[test]
    fn a_month_grid_has_whole_weeks_from_monday() {
        // March 2027 starts on a Monday and ends on a Wednesday: five weeks.
        let march = MonthGrid::new(day(2027, 3, 17));
        assert_eq!(march.first, day(2027, 3, 1));
        assert_eq!(march.weeks, 5);
        assert_eq!(march.month, (day(2027, 3, 1), day(2027, 4, 1)));
        assert!(march.in_month(day(2027, 3, 31)) && !march.in_month(day(2027, 4, 1)));
        // May 2027 starts on a Saturday and ends on a Monday: six weeks, from 26 April.
        let may = MonthGrid::new(day(2027, 5, 31));
        assert_eq!((may.first, may.weeks), (day(2027, 4, 26), 6));
        assert_eq!(may.days(), 42);
        // February 2027 starts on a Monday and has 28 days: four weeks.
        let february = MonthGrid::new(day(2027, 2, 1));
        assert_eq!((february.first, february.weeks), (day(2027, 2, 1), 4));
        // Every grid starts on a Monday and holds the whole month.
        for month in 1..=12 {
            let grid = MonthGrid::new(day(2028, month, 15));
            assert_eq!(grid.first, week_start(grid.first));
            assert!((4..=6).contains(&grid.weeks), "{month}");
            assert!(grid.first <= grid.month.0 && grid.month.1 <= grid.first + grid.days());
        }
    }

    #[test]
    fn months_step_over_the_year_and_over_short_months() {
        assert_eq!(month_start(day(2027, 12, 31), 1), day(2028, 1, 1));
        assert_eq!(month_start(day(2027, 1, 31), -1), day(2026, 12, 1));
        assert_eq!(month_start(day(2027, 1, 31), 1), day(2027, 2, 1));
        assert_eq!(month_start(day(2027, 3, 1), -12), day(2026, 3, 1));
        // A grid across the year: January 2027 starts on a Friday, in the week of 28 December.
        let january = MonthGrid::new(day(2027, 1, 20));
        assert_eq!(january.first, day(2026, 12, 28));
        assert_eq!(month_label(day(2027, 1, 20)), "January 2027");
        assert_eq!(month_label(january.first), "December 2026");
    }

    #[test]
    fn a_month_query_covers_the_grid_across_a_daylight_saving_change() {
        // Berlin: UTC+1 until 2027-03-28 01:00 UTC, then UTC+2.
        let change = day(2027, 3, 28) * DAY + 3_600;
        let berlin = |utc: i64| if utc < change { 3_600 } else { 7_200 };
        let grid = MonthGrid::new(day(2027, 3, 10));
        let query = query_for(grid.first, grid.days(), berlin);
        assert_eq!(query.local_end - query.local_start, 35 * DAY);
        assert_eq!(query.local_start, day(2027, 3, 1) * DAY);
        assert_eq!(query.start, query.local_start - 3_600);
        assert_eq!(query.end, query.local_end - 7_200);
        // The week of the change still has seven days; an event on the changing day is on it
        // once.
        let late = Placed::new(
            item(change + 3_600 * 12, change + 3_600 * 13, false, false),
            berlin,
        );
        let days: Vec<i64> = by_day(&[late], grid.first, grid.days())
            .into_iter()
            .map(|(day, _)| day)
            .collect();
        assert_eq!(days, vec![day(2027, 3, 28)]);
    }

    #[test]
    fn an_event_ending_at_midnight_covers_the_days_in_between() {
        // Wednesday 20:00 to Friday 00:00: Thursday is all of it, Friday none.
        let trip = Placed::new(
            item(
                WEDNESDAY * DAY + 20 * 3_600,
                (WEDNESDAY + 2) * DAY,
                true,
                false,
            ),
            east,
        );
        assert!(trip.covers(WEDNESDAY + 1) && !trip.covers(WEDNESDAY));
        assert_eq!(chip_time(&trip, WEDNESDAY + 1), None);
        assert_eq!(time_label(&trip, WEDNESDAY + 1), "All day");
        assert_eq!(time_label(&trip, WEDNESDAY), "from 20:00");
        assert!(!trip.on(WEDNESDAY + 2));
    }

    #[test]
    fn a_day_lists_all_day_events_first() {
        let timed = Placed::new(
            item(
                WEDNESDAY * DAY + 9 * 3_600,
                WEDNESDAY * DAY + 10 * 3_600,
                true,
                false,
            ),
            east,
        );
        let holiday = Placed::new(
            item(WEDNESDAY * DAY, (WEDNESDAY + 1) * DAY, true, true),
            east,
        );
        let other_day = Placed::new(
            item(
                (WEDNESDAY + 1) * DAY,
                (WEDNESDAY + 1) * DAY + 3_600,
                true,
                false,
            ),
            east,
        );
        let listed = day_items(&[timed.clone(), other_day, holiday.clone()], WEDNESDAY);
        assert_eq!(listed, vec![holiday, timed]);
    }

    #[test]
    fn a_crowded_day_leaves_a_place_for_the_rest() {
        assert_eq!(chips_shown(0, 3), (0, 0));
        assert_eq!(chips_shown(3, 3), (3, 0));
        assert_eq!(chips_shown(4, 3), (2, 2));
        assert_eq!(chips_shown(9, 3), (2, 7));
    }

    #[test]
    fn chips_show_the_start_but_not_for_all_day_events() {
        let timed = Placed::new(
            item(
                WEDNESDAY * DAY + 9 * 3_600,
                WEDNESDAY * DAY + 10 * 3_600,
                true,
                false,
            ),
            east,
        );
        assert_eq!(chip_time(&timed, WEDNESDAY).as_deref(), Some("09:00"));
        let holiday = Placed::new(
            item(WEDNESDAY * DAY, (WEDNESDAY + 1) * DAY, true, true),
            east,
        );
        assert_eq!(chip_time(&holiday, WEDNESDAY), None);
        let trip = Placed::new(
            item(
                WEDNESDAY * DAY + 20 * 3_600,
                (WEDNESDAY + 2) * DAY + 9 * 3_600,
                true,
                false,
            ),
            east,
        );
        assert_eq!(chip_time(&trip, WEDNESDAY).as_deref(), Some("20:00"));
        assert_eq!(chip_time(&trip, WEDNESDAY + 1), None, "all day in between");
        assert_eq!(chip_time(&trip, WEDNESDAY + 2).as_deref(), Some("00:00"));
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
