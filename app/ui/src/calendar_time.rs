//! Placing agenda items in the viewer's days, without the browser: times are given as UTC
//! seconds plus the viewer's UTC offset (a function, as it changes with daylight saving time).
//! "Local seconds" are the viewer's wall-clock time read as if it were UTC; days count from
//! 1970-01-01 in that clock.

use crate::dates::{self, Style};
use hermod_protocol::{AgendaItem, AgendaQuery, EventTime};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use std::collections::HashMap;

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
pub(crate) fn civil(day: i64) -> Date {
    Timestamp::from_second(day * DAY).map_or_else(
        |_| Date::constant(1970, 1, 1),
        |time| time.to_zoned_datetime(TimeZone::UTC).date(),
    )
}

/// The day number of a calendar date.
pub(crate) fn day_number(date: Date) -> i64 {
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

/// Padding above and below the lines of a month cell, in pixels (the CSS `padding: 3px`).
const MONTH_CELL_PADDING: i32 = 6;
/// The gap between the lines of a month cell, in pixels (the CSS `gap: 2px`).
const MONTH_LINE_GAP: i32 = 2;

/// How many lines of `chip` pixels a month cell of `cell` pixels holds below its day number
/// of `header` pixels, at least one. Without a usable `chip` height it is `fallback`.
pub(crate) fn chip_room(cell: i32, header: i32, chip: i32, fallback: usize) -> usize {
    if chip <= 0 || cell <= 0 {
        return fallback;
    }
    let free = cell - MONTH_CELL_PADDING - header - MONTH_LINE_GAP;
    let lines = (free + MONTH_LINE_GAP) / (chip + MONTH_LINE_GAP);
    usize::try_from(lines).unwrap_or(1).max(1)
}

/// An agenda item in local seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placed {
    pub item: AgendaItem,
    pub start: i64,
    pub end: i64,
    /// What the clock shows at the end: `end`, but before `start` if the clock was put back
    /// in between.
    pub clock_end: i64,
    /// Tells apart occurrences of one event that start at the same time (0 for the first).
    pub twin: usize,
}

/// What an occurrence is recognized by when the events are loaded again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct EventKey {
    event: i64,
    start: i64,
    floating: bool,
    twin: usize,
}

impl std::fmt::Display for EventKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let clock = if self.floating { "f" } else { "z" };
        write!(f, "{}-{}{clock}-{}", self.event, self.start, self.twin)
    }
}

/// Places the items; every one gets a key of its own.
pub(crate) fn place_all(items: Vec<AgendaItem>, offset_at: impl Fn(i64) -> i32) -> Vec<Placed> {
    let mut seen: HashMap<EventKey, usize> = HashMap::new();
    items
        .into_iter()
        .map(|item| {
            let mut placed = Placed::new(item, &offset_at);
            let count = seen.entry(placed.key()).or_default();
            placed.twin = *count;
            *count += 1;
            placed
        })
        .collect()
}

impl Placed {
    pub(crate) fn new(item: AgendaItem, offset_at: impl Fn(i64) -> i32) -> Self {
        let (start, end) = local_span(item.start, item.end, item.floating, offset_at);
        Self {
            item,
            start,
            end: end.max(start),
            clock_end: end,
            twin: 0,
        }
    }

    pub(crate) fn key(&self) -> EventKey {
        EventKey {
            event: self.item.event,
            start: self.item.start,
            floating: self.item.floating,
            twin: self.twin,
        }
    }

    /// The title, or what stands for one that is missing or blank.
    pub(crate) fn title(&self) -> String {
        let title = self.item.summary.as_deref().map(str::trim);
        title
            .filter(|title| !title.is_empty())
            .unwrap_or("(no title)")
            .to_owned()
    }

    /// The local day it starts on.
    pub(crate) fn first_day(&self) -> i64 {
        self.start.div_euclid(DAY)
    }

    /// The last local day it takes place on: one ending at midnight does not touch the next.
    pub(crate) fn last_day(&self) -> i64 {
        (self.end - 1).max(self.start).div_euclid(DAY)
    }

    pub(crate) fn spans_days(&self) -> bool {
        self.last_day() > self.first_day()
    }

    /// Whether it is written without times: all day, or from midnight to midnight.
    pub(crate) fn whole_days(&self) -> bool {
        self.item.all_day || (self.covers(self.first_day()) && self.covers(self.last_day()))
    }

    /// Whether it goes above the week grid rather than into it: all day, or 24 hours and more.
    pub(crate) fn above_grid(&self) -> bool {
        self.item.all_day || self.end - self.start >= DAY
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

/// The shortest span (in minutes) a timed item takes up in the week grid; shorter items are
/// drawn (and laid out) as if they lasted this long, so they stay readable and clickable.
pub(crate) const MIN_RENDERED_MINUTES: i64 = 28;

/// Items shorter than this (in minutes) get the compact one-line layout.
pub(crate) const COMPACT_MINUTES: i64 = 45;

/// Where a timed item sits among the items it overlaps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot {
    /// The first lane the item occupies.
    pub(crate) lane: usize,
    /// The lanes of the item's overlap cluster (the width of a lane is one over this).
    pub(crate) lanes: usize,
    /// How many lanes the item spans: it grows to the right over lanes nobody uses beside it.
    pub(crate) span: usize,
}

/// The span an item is drawn with: at least [`MIN_RENDERED_MINUTES`] long, and within the day
/// (a short one just before midnight starts a little early).
pub(crate) fn drawn((start, end): (i64, i64)) -> (i64, i64) {
    let start = start.min(DAY / 60 - MIN_RENDERED_MINUTES);
    (start, end.max(start + MIN_RENDERED_MINUTES))
}

/// Whether two rendered spans share some time.
pub(crate) fn overlaps(a: (i64, i64), b: (i64, i64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// Groups of items that overlap, directly or through others (indexes into `spans`, which must
/// be ordered by start).
pub(crate) fn clusters(spans: &[(i64, i64)], order: &[usize]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut group_end = i64::MIN;
    for &index in order {
        let (start, end) = spans[index];
        match groups.last_mut() {
            Some(group) if start < group_end => {
                group.push(index);
                group_end = group_end.max(end);
            }
            _ => {
                groups.push(vec![index]);
                group_end = end;
            }
        }
    }
    groups
}

/// Lanes within one cluster: the first free lane for each item, then growth to the right.
fn place_cluster(group: &[usize], spans: &[(i64, i64)], slots: &mut [Slot]) {
    let mut lane_ends: Vec<i64> = Vec::new();
    for &index in group {
        let (start, end) = spans[index];
        let lane = lane_ends.iter().position(|&lane_end| lane_end <= start);
        slots[index].lane = lane.unwrap_or(lane_ends.len());
        match lane {
            Some(lane) => lane_ends[lane] = end,
            None => lane_ends.push(end),
        }
    }
    for &index in group {
        let first = slots[index].lane;
        let mut span = 1;
        while first + span < lane_ends.len()
            && !group.iter().any(|&other| {
                slots[other].lane == first + span && overlaps(spans[index], spans[other])
            })
        {
            span += 1;
        }
        slots[index].lanes = lane_ends.len();
        slots[index].span = span;
    }
}

/// Slots for the timed items of one day (given as start and end minutes), so overlapping ones
/// sit side by side: an item is only as narrow as its own overlap cluster needs, and grows
/// over free lanes to its right. Short items count with their drawn length.
pub(crate) fn layout(spans: &[(i64, i64)]) -> Vec<Slot> {
    let drawn: Vec<(i64, i64)> = spans.iter().map(|&span| drawn(span)).collect();
    let mut order: Vec<usize> = (0..drawn.len()).collect();
    order.sort_by_key(|&index| (drawn[index].0, std::cmp::Reverse(drawn[index].1)));
    let mut slots = vec![
        Slot {
            lane: 0,
            lanes: 1,
            span: 1
        };
        drawn.len()
    ];
    for group in clusters(&drawn, &order) {
        place_cluster(&group, &drawn, &mut slots);
    }
    slots
}

/// Local seconds formatted with a `strftime` pattern, for values of form fields (shown dates
/// go through [`dates`]).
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
    let name = match day.saturating_sub(today) {
        0 => "Today".to_owned(),
        1 => "Tomorrow".to_owned(),
        -1 => "Yesterday".to_owned(),
        _ => dates::format(Style::WEEKDAY, day * DAY),
    };
    (name, dates::format(Style::LONG_DATE, day * DAY))
}

/// The time of an item on `day`: `All day`, `09:00 – 10:00`, or for one continuing from or into
/// another day `until 10:00`, `from 22:00`; `All day` too for one covering the whole day.
pub(crate) fn time_label(placed: &Placed, day: i64) -> String {
    let (start, end) = time_parts(placed, day);
    end.map_or(start.clone(), |end| format!("{start} {end}"))
}

/// [`time_label`] in two parts, the second one (`– 10:00`) to leave out where space is short.
pub(crate) fn time_parts(placed: &Placed, day: i64) -> (String, Option<String>) {
    if placed.item.all_day || placed.covers(day) {
        return ("All day".to_owned(), None);
    }
    let (day_start, day_end) = (day * DAY, (day + 1) * DAY);
    let starts = placed.start >= day_start;
    let ends = placed.end <= day_end;
    let start = dates::format(Style::TIME, placed.start);
    let end = dates::format(Style::TIME, placed.clock_end);
    match (starts, ends) {
        (true, true) if placed.item.start == placed.item.end => (start, None),
        (true, true) => (start, Some(format!("– {end}"))),
        (true, false) => (format!("from {start}"), None),
        // Not starting on the day yet ending after it is `covers`, returned above.
        (false, _) => (format!("until {end}"), None),
    }
}

/// `Day 2 of 3` for an item over several days.
pub(crate) fn day_count(placed: &Placed, day: i64) -> Option<String> {
    let (first, last) = (placed.first_day(), placed.last_day());
    (last > first).then(|| format!("Day {} of {}", day - first + 1, last - first + 1))
}

/// When an item takes place, with its dates: `Mon 8 March 2027, 09:00 – Wed 10 March 2027,
/// 17:00`, `Wed 10 March 2027, 09:00 – 10:00`, or `Mon 8 March – Wed 10 March 2027, all day`.
pub(crate) fn whole_range(placed: &Placed) -> String {
    let (first, last) = (placed.first_day(), placed.last_day());
    let date = |day: i64| dates::format(Style::WEEKDAY_DATE, day * DAY);
    if placed.whole_days() {
        return if first == last {
            format!("{}, all day", date(first))
        } else {
            format!("{} – {}, all day", date(first), date(last))
        };
    }
    if first == last {
        return format!("{}, {}", date(first), time_label(placed, first));
    }
    format!(
        "{} – {}",
        dates::format(Style::WEEKDAY_DATE_TIME, placed.start),
        dates::format(Style::WEEKDAY_DATE_TIME, placed.clock_end)
    )
}

/// How long an item really lasts, if the clocks change meanwhile and its times say otherwise.
pub(crate) fn changed_length(placed: &Placed) -> Option<String> {
    let real = placed.item.end - placed.item.start;
    if placed.item.floating || real == placed.clock_end - placed.start {
        return None;
    }
    let length = match (real / 3_600, real % 3_600 / 60) {
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    };
    Some(format!("Lasts {length} (the clocks change)"))
}

/// The title of a range of days, e.g. `9–15 March 2027` or `30 March – 5 April 2027`.
pub(crate) fn range_label(first_day: i64, days: i64) -> String {
    dates::range(
        Style::LONG_DATE,
        first_day * DAY,
        (first_day + days - 1) * DAY,
    )
}

/// [`range_label`] with short months, for narrow windows: `9–15 Mar 2027`.
pub(crate) fn short_range_label(first_day: i64, days: i64) -> String {
    let last = first_day + days - 1;
    dates::range(Style::MEDIUM_DATE, first_day * DAY, last * DAY)
}

/// The title of a month grid, e.g. `March 2027`.
pub(crate) fn month_label(anchor: i64) -> String {
    dates::format(Style::MONTH_YEAR, month_start(anchor, 0) * DAY)
}

/// When an invitation's event takes place, in the viewer's time: `Wed 10 March 2027, 10:00 –
/// 11:00`, or for all-day events the dates.
pub(crate) fn event_time_label(time: EventTime, offset_at: impl Fn(i64) -> i32) -> String {
    let (start, end) = local_span(time.start, time.end, time.floating, offset_at);
    if time.all_day {
        let last = (end - DAY).max(start);
        if last.div_euclid(DAY) == start.div_euclid(DAY) {
            return format!("{}, all day", dates::format(Style::WEEKDAY_DATE, start));
        }
        return format!(
            "{} – {}, all day",
            dates::format(Style::WEEKDAY_DAY_MONTH, start),
            dates::format(Style::WEEKDAY_DATE, last)
        );
    }
    if start.div_euclid(DAY) == end.div_euclid(DAY) || end == start {
        return format!(
            "{}, {} – {}",
            dates::format(Style::WEEKDAY_DATE, start),
            dates::format(Style::TIME, start),
            dates::format(Style::TIME, end)
        );
    }
    format!(
        "{} – {}",
        dates::format(Style::WEEKDAY_DATE_TIME, start),
        dates::format(Style::WEEKDAY_DATE_TIME, end)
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
        assert_eq!(range_label(WEDNESDAY - 2, 7), "8–14 March 2027");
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
        assert_eq!(
            (trip.first_day(), trip.last_day()),
            (WEDNESDAY, WEDNESDAY + 1)
        );
        assert_eq!(time_label(&trip, WEDNESDAY + 1), "All day");
        assert_eq!(time_label(&trip, WEDNESDAY), "from 20:00");
        assert!(!trip.on(WEDNESDAY + 2));
    }

    /// An item between hours counted from Wednesday's midnight, at the wall clock.
    fn hours(start: i64, end: i64) -> Placed {
        let at = |hour: i64| WEDNESDAY * DAY + hour * 3_600;
        Placed::new(item(at(start), at(end), true, false), east)
    }

    #[test]
    fn a_missing_or_blank_title_is_said() {
        for summary in [None, Some(""), Some("  \t ")] {
            let mut placed = hours(9, 10);
            placed.item.summary = summary.map(str::to_owned);
            assert_eq!(placed.title(), "(no title)");
        }
        assert_eq!(hours(9, 10).title(), "Event");
    }

    #[test]
    fn from_24_hours_on_an_event_goes_above_the_grid() {
        assert!(!hours(9, 32).above_grid());
        assert!(hours(9, 33).above_grid() && hours(9, 34).above_grid());
        // Midnight to midnight is written like an all-day event, 09:00 to 09:00 is not.
        assert!(hours(0, 24).whole_days() && hours(0, 48).whole_days());
        assert!(!hours(9, 33).whole_days() && !hours(0, 47).whole_days());
    }

    #[test]
    fn ranges_name_their_dates() {
        assert_eq!(
            whole_range(&hours(9, 57)),
            "Wed 10 March 2027, 09:00 – Fri 12 March 2027, 09:00"
        );
        assert_eq!(
            whole_range(&hours(9, 10)),
            "Wed 10 March 2027, 09:00 – 10:00"
        );
        assert_eq!(
            whole_range(&hours(22, 24)),
            "Wed 10 March 2027, 22:00 – 00:00"
        );
        assert_eq!(whole_range(&hours(9, 9)), "Wed 10 March 2027, 09:00");
        assert_eq!(
            whole_range(&hours(0, 48)),
            "Wed 10 March 2027 – Thu 11 March 2027, all day"
        );
    }

    #[test]
    fn days_of_an_event_are_counted() {
        let trip = hours(9, 57);
        assert_eq!(
            day_count(&trip, WEDNESDAY + 1).as_deref(),
            Some("Day 2 of 3")
        );
        assert_eq!(
            day_count(&hours(9, 48), WEDNESDAY).as_deref(),
            Some("Day 1 of 2")
        );
        assert_eq!(day_count(&hours(9, 24), WEDNESDAY), None);
    }

    #[test]
    fn occurrences_at_the_same_time_keep_separate_keys() {
        let twice = vec![item(0, 60, false, false), item(0, 60, false, false)];
        let placed = place_all(twice, east);
        assert_ne!(placed[0].key(), placed[1].key());
        assert_eq!(placed[0].key().to_string(), "1-0z-0");
    }

    #[test]
    fn a_short_event_before_midnight_stays_within_the_day() {
        assert_eq!(drawn((1_425, 1_440)), (1_412, 1_440));
        assert_eq!(drawn((600, 610)), (600, 628));
        assert_eq!(drawn((600, 700)), (600, 700));
    }

    #[test]
    fn a_cell_holds_as_many_lines_as_fit_below_its_number() {
        // 100 - 6 padding - 20 number - 2 gap = 72 free; lines of 18 + 2 gap: 3 fit.
        assert_eq!(chip_room(100, 20, 18, 3), 3);
        assert_eq!(chip_room(140, 20, 18, 3), 5);
        assert_eq!(chip_room(10, 20, 18, 3), 1);
        assert_eq!(chip_room(0, 0, 18, 3), 3);
        assert_eq!(chip_room(100, 20, 0, 3), 3);
    }

    #[test]
    fn overlapping_events_get_lanes() {
        let slots = layout(&[(540, 600), (570, 630), (600, 660)]);
        let lanes: Vec<usize> = slots.iter().map(|slot| slot.lane).collect();
        assert_eq!(lanes, vec![0, 1, 0]);
        assert!(slots.iter().all(|slot| slot.lanes == 2));
        assert_eq!(layout(&[]), vec![]);
    }

    #[test]
    fn a_lone_event_keeps_the_full_width() {
        let slots = layout(&[(540, 600), (550, 610), (900, 960)]);
        assert_eq!(slots[0].lanes, 2);
        assert_eq!(slots[1].lanes, 2);
        assert_eq!((slots[2].lane, slots[2].lanes, slots[2].span), (0, 1, 1));
    }

    #[test]
    fn clusters_join_through_chains_but_not_across_gaps() {
        let spans = [(0, 60), (50, 120), (110, 200), (300, 360)];
        let order: Vec<usize> = (0..spans.len()).collect();
        assert_eq!(clusters(&spans, &order), vec![vec![0, 1, 2], vec![3]]);
    }

    #[test]
    fn an_event_grows_over_free_lanes_to_its_right() {
        // A long one beside a short one and, after it, free space in the second lane.
        let slots = layout(&[(0, 180), (0, 60), (0, 60), (120, 180)]);
        assert_eq!(slots[0].lanes, 3);
        assert_eq!(slots[1].span, 1);
        // The last event starts after the others end, so it takes the two lanes to its right.
        assert_eq!((slots[3].lane, slots[3].span), (1, 2));
    }

    #[test]
    fn short_events_take_their_drawn_length_into_account() {
        // Two 10-minute events 15 minutes apart overlap once drawn 28 minutes tall.
        let slots = layout(&[(600, 610), (615, 625)]);
        assert_eq!((slots[0].lane, slots[1].lane), (0, 1));
        // A zero-length event is drawn too, and a later one clear of it is not beside it.
        let slots = layout(&[(600, 600), (630, 630)]);
        assert_eq!((slots[0].lanes, slots[1].lanes), (1, 1));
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
            "Wed 10 March 2027, 11:00 – 12:00"
        );
        let holiday = EventTime {
            start: WEDNESDAY * DAY,
            end: (WEDNESDAY + 1) * DAY,
            floating: true,
            all_day: true,
        };
        assert_eq!(
            event_time_label(holiday, east),
            "Wed 10 March 2027, all day"
        );
    }
}
