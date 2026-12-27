//! How the calendar's grids are filled, without the browser: the bars of events that span days,
//! what fits a row of days and what goes behind "+N more", the lanes of a day's timed events,
//! where the week opens, and the days on which the clocks change. Days, minutes and local
//! seconds are those of [`crate::calendar_time`].

use crate::calendar_time::{DAY, Placed, Slot, clusters, drawn, layout, overlaps};

/// The part of an event in one row of days (a week): one bar over all its days there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bar {
    /// The event's index in the items given.
    pub index: usize,
    /// Its line in the row, the same on all its days.
    pub lane: usize,
    /// The first day of the row it covers, and how many.
    pub column: usize,
    pub span: usize,
    /// It began before the row, or goes on after it.
    pub before: bool,
    pub after: bool,
}

impl Bar {
    fn on(self, column: usize) -> bool {
        (self.column..self.column + self.span).contains(&column)
    }
}

/// Bars for the `wanted` items in the `days` from `first` on. Each takes the first line free
/// on all its days, in the order they begin (longer ones first), whatever order they come in.
pub(crate) fn bars(
    items: &[Placed],
    first: i64,
    days: usize,
    wanted: impl Fn(&Placed) -> bool,
) -> Vec<Bar> {
    let last = first + i64::try_from(days).unwrap_or(0) - 1;
    let mut order: Vec<usize> = (0..items.len())
        .filter(|&index| {
            let item = &items[index];
            wanted(item) && item.first_day() <= last && item.last_day() >= first
        })
        .collect();
    order.sort_by_key(|&index| {
        let item = &items[index];
        (
            item.first_day(),
            std::cmp::Reverse(item.last_day()),
            !item.item.all_day,
            item.start,
        )
    });
    let mut taken: Vec<Vec<bool>> = Vec::new();
    order
        .into_iter()
        .map(|index| {
            let item = &items[index];
            let column = usize::try_from(item.first_day() - first).unwrap_or(0);
            let end = usize::try_from(item.last_day().min(last) - first).unwrap_or(0) + 1;
            let free = |line: &Vec<bool>| !line[column..end].contains(&true);
            let lane = taken.iter().position(free).unwrap_or(taken.len());
            if lane == taken.len() {
                taken.push(vec![false; days]);
            }
            taken[lane][column..end].fill(true);
            Bar {
                index,
                lane,
                column,
                span: end - column,
                before: item.first_day() < first,
                after: item.last_day() > last,
            }
        })
        .collect()
}

/// What a day of a row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct DayFit {
    /// The lines down to its lowest shown bar: its chips start below.
    pub lines: usize,
    /// How many of its chips are shown.
    pub chips: usize,
    /// How many of its events (bars and chips) are left for "+N more".
    pub hidden: usize,
}

/// Which bars of a row are shown, and what each day shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct RowFit {
    pub shown: Vec<bool>,
    pub days: Vec<DayFit>,
}

/// Fits the bars of a row and `chips` more events per day into `room` lines per day. A day
/// with more than that keeps its last line for "+N more"; a bar without its line on one of its
/// days is left out on all of them, and counts on each.
pub(crate) fn fit(bars: &[Bar], chips: &[usize], room: usize) -> RowFit {
    let room = room.max(1);
    let mut shown: Vec<bool> = bars.iter().map(|bar| bar.lane < room).collect();
    let mut crowded = vec![false; chips.len()];
    let lines = |shown: &[bool], day: usize| {
        let on_day = bars.iter().zip(shown).filter(|(bar, _)| bar.on(day));
        on_day
            .filter(|(_, shown)| **shown)
            .map(|(bar, _)| bar.lane + 1)
            .max()
            .unwrap_or(0)
    };
    let left_out = |shown: &[bool], day: usize| {
        let on_day = bars.iter().zip(shown).filter(|(bar, _)| bar.on(day));
        on_day.filter(|(_, shown)| !**shown).count()
    };
    // Leaving a bar out for one day can crowd another: until nothing changes.
    while let Some(day) = (0..chips.len()).find(|&day| {
        !crowded[day] && (left_out(&shown, day) > 0 || lines(&shown, day) + chips[day] > room)
    }) {
        crowded[day] = true;
        for (bar, shown) in bars.iter().zip(&mut shown) {
            *shown &= !(bar.on(day) && bar.lane + 1 >= room);
        }
    }
    let days = (0..chips.len())
        .map(|day| {
            let lines = lines(&shown, day);
            let free = room - usize::from(crowded[day]);
            let listed = chips[day].min(free.saturating_sub(lines));
            DayFit {
                lines,
                chips: listed,
                hidden: left_out(&shown, day) + chips[day] - listed,
            }
        })
        .collect();
    RowFit { shown, days }
}

/// Overlapping timed events of a day without a lane of their own: one "+N" block for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct More {
    /// The minutes the events span together.
    pub start: i64,
    pub end: i64,
    pub count: usize,
    pub slot: Slot,
}

/// Lanes for a day's timed events (as [`layout`]), at most `max` (at least two) side by side:
/// where more overlap, the last lane holds a "+N" block for the rest, whose slots are `None`.
pub(crate) fn layout_within(spans: &[(i64, i64)], max: usize) -> (Vec<Option<Slot>>, Vec<More>) {
    let max = max.max(2);
    let slots = layout(spans);
    let spans: Vec<(i64, i64)> = spans.iter().map(|&span| drawn(span)).collect();
    let mut placed: Vec<Option<Slot>> = slots.iter().copied().map(Some).collect();
    let mut blocks = Vec::new();
    let last = Slot {
        lane: max - 1,
        lanes: max,
        span: 1,
    };
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by_key(|&index| (spans[index].0, std::cmp::Reverse(spans[index].1)));
    for group in clusters(&spans, &order) {
        if slots[group[0]].lanes <= max {
            continue;
        }
        let (rest, kept): (Vec<usize>, Vec<usize>) = group
            .iter()
            .partition(|&&index| slots[index].lane >= last.lane);
        for part in clusters(&spans, &rest) {
            if let [only] = part[..] {
                placed[only] = Some(last);
                continue;
            }
            blocks.push(More {
                start: part.iter().map(|&index| spans[index].0).min().unwrap_or(0),
                end: part.iter().map(|&index| spans[index].1).max().unwrap_or(0),
                count: part.len(),
                slot: last,
            });
            for index in part {
                placed[index] = None;
            }
        }
        for &index in &kept {
            // It grows to the right up to the first lane used beside it.
            let next = group
                .iter()
                .filter(|&&other| other != index && overlaps(spans[index], spans[other]))
                .map(|&other| slots[other].lane.min(last.lane))
                .filter(|&lane| lane > slots[index].lane)
                .min()
                .unwrap_or(max);
            placed[index] = Some(Slot {
                lane: slots[index].lane,
                lanes: max,
                span: next - slots[index].lane,
            });
        }
    }
    (placed, blocks)
}

/// A day on which the clocks change: the minutes that are skipped, or that happen twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClockChange {
    pub start: i64,
    pub end: i64,
    pub twice: bool,
}

impl Bar {
    /// Whether it lies over the row's column `index`.
    pub(crate) fn covers(self, index: usize) -> bool {
        (self.column..self.column + self.span).contains(&index)
    }
}

/// The change of the UTC offset within a local day, if there is one.
pub(crate) fn clock_change(day: i64, offset_at: impl Fn(i64) -> i32) -> Option<ClockChange> {
    let offset = |utc: i64| i64::from(offset_at(utc));
    // Twelve hours around noon at the least, whatever the zone: the offsets are read from
    // UTC instants a day apart, then the change is found between them.
    let instant = |local: i64| local - offset(local - offset(local));
    // A second earlier at the start: where midnight itself is skipped, its instant is the change.
    let (mut before, mut after) = (instant(day * DAY) - 1, instant((day + 1) * DAY));
    let (old, new) = (offset(before), offset(after));
    if old == new {
        return None;
    }
    while after - before > 1 {
        let middle = before + (after - before) / 2;
        if offset(middle) == old {
            before = middle;
        } else {
            after = middle;
        }
    }
    let minute = |offset: i64| ((after + offset - day * DAY) / 60).clamp(0, DAY / 60);
    let (start, end) = (minute(old.min(new)), minute(old.max(new)));
    (start < end).then_some(ClockChange {
        start,
        end,
        twice: new < old,
    })
}

/// The minutes of `day` an event takes in the week grid. The grid follows the wall clock, so
/// that every event starts and ends beside its times; only one that ends in an hour that
/// happens twice would look too short (or have no length) there and gets its real length.
pub(crate) fn grid_minutes(placed: &Placed, day: i64, change: Option<ClockChange>) -> (i64, i64) {
    let (start, end) = placed.minutes_on(day);
    let real = (placed.item.end - placed.item.start) / 60;
    let ends_twice = change
        .filter(|change| change.twice && !placed.item.floating && placed.first_day() == day)
        .is_some_and(|change| (change.start..change.end).contains(&end));
    if ends_twice && real > end - start {
        (start, (start + real).min(DAY / 60))
    } else {
        (start, end)
    }
}

/// The heights the week's scrolling works with, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Viewport {
    /// The grid's visible height.
    pub height: i64,
    /// The height of an hour.
    pub hour: i64,
}

impl Viewport {
    /// Free space above what is scrolled to, which keeps its hour label whole.
    const MARGIN: i64 = 10;

    fn pixels(self, minute: i64) -> i64 {
        minute * self.hour / 60
    }

    fn clamp(self, top: i64) -> i64 {
        top.min(24 * self.hour - self.height).max(0)
    }

    /// Where the week opens: at 07:00, or at the first event if that is earlier, but always
    /// with the minute it is `now` (in the week shown) in view.
    pub(crate) fn opening(self, first_event: Option<i64>, now: Option<i64>) -> i64 {
        let first = first_event.map_or(7 * 60, |minute| minute.min(7 * 60));
        let top = self.pixels(first) - Self::MARGIN;
        let top = match now.map(|minute| self.pixels(minute)) {
            Some(now) if now < top + Self::MARGIN => now - self.hour / 2,
            Some(now) if now > top + self.height - self.hour / 2 => now - self.height / 2,
            _ => top,
        };
        self.clamp(top)
    }

    /// The scroll position that brings an event into view from below or above.
    pub(crate) fn reveal(self, (start, end): (i64, i64), from_below: bool) -> i64 {
        let top = self.pixels(start) - Self::MARGIN;
        let bottom = self.pixels(end) + Self::MARGIN - self.height;
        self.clamp(if from_below { bottom.min(top) } else { top })
    }

    /// The events (by index) entirely above and entirely below what is visible at `top`; each
    /// list has the one nearest to the edge first.
    pub(crate) fn outside(self, spans: &[(i64, i64)], top: i64) -> (Vec<usize>, Vec<usize>) {
        // A few pixels of an event's edge do not make it visible.
        let slack = 6;
        let side = |wanted: &dyn Fn((i64, i64)) -> bool| -> Vec<usize> {
            (0..spans.len())
                .filter(|&index| wanted(drawn(spans[index])))
                .collect()
        };
        let mut above = side(&|(_, end)| self.pixels(end) <= top + slack);
        let mut below = side(&|(start, _)| self.pixels(start) >= top + self.height - slack);
        above.sort_by_key(|&index| std::cmp::Reverse(spans[index].1));
        below.sort_by_key(|&index| spans[index].0);
        (above, below)
    }
}

/// How many of the calendars, `widths` pixels wide each with `gap` between them, are shown in
/// `lines` lines of `line` pixels: all of them, or as many as leave room for a "+N" of `more`
/// pixels.
pub(crate) fn strip_fit(widths: &[i32], line: i32, gap: i32, more: i32, lines: usize) -> usize {
    let fits = |widths: &mut dyn Iterator<Item = i32>| {
        let (mut used, mut row) = (0, 1);
        for width in widths {
            if used > 0 && used + gap + width > line {
                row += 1;
                used = 0;
            }
            used += width + if used > 0 { gap } else { 0 };
        }
        row <= lines
    };
    if fits(&mut widths.iter().copied()) {
        return widths.len();
    }
    (1..widths.len())
        .rev()
        .find(|&count| fits(&mut widths[..count].iter().copied().chain([more])))
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar_time::{day_number, time_label, whole_range};
    use hermod_protocol::{AgendaItem, EventStatus};
    use jiff::civil::Date;

    fn day(year: i16, month: i8, date: i8) -> i64 {
        day_number(Date::constant(year, month, date))
    }

    /// Monday 2027-03-08.
    fn monday() -> i64 {
        day(2027, 3, 8)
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

    /// A timed event between days (from Monday) and hours of the wall clock.
    fn timed(start: (i64, i64), end: (i64, i64)) -> Placed {
        let at = |(day, hour): (i64, i64)| (monday() + day) * DAY + hour * 3_600;
        Placed::new(item(at(start), at(end), true, false), |_| 0)
    }

    /// An all-day event from day `first` to `last` (from Monday).
    fn whole(first: i64, last: i64) -> Placed {
        let (start, end) = ((monday() + first) * DAY, (monday() + last + 1) * DAY);
        Placed::new(item(start, end, true, true), |_| 0)
    }

    fn week(items: &[Placed]) -> Vec<Bar> {
        bars(items, monday(), 7, |_| true)
    }

    fn shape(bar: Bar) -> (usize, usize, usize, bool, bool) {
        (bar.lane, bar.column, bar.span, bar.before, bar.after)
    }

    /// Berlin's offset in 2027.
    fn berlin(utc: i64) -> i32 {
        let summer = day(2027, 3, 28) * DAY + 3_600..day(2027, 10, 31) * DAY + 3_600;
        if summer.contains(&utc) { 7_200 } else { 3_600 }
    }

    #[test]
    fn an_event_over_days_is_one_bar() {
        let bars = week(&[timed((0, 9), (2, 17))]);
        assert_eq!(bars.len(), 1);
        assert_eq!(shape(bars[0]), (0, 0, 3, false, false));
    }

    #[test]
    fn a_bar_ending_at_midnight_leaves_the_next_day_free() {
        assert_eq!(week(&[timed((0, 9), (2, 0))])[0].span, 2);
        assert_eq!(week(&[whole(1, 1)])[0].span, 1);
        // An event without duration is on its day.
        assert_eq!(shape(week(&[timed((3, 0), (3, 0))])[0]).1, 3);
    }

    #[test]
    fn bars_are_cut_at_the_edges_of_the_row() {
        let bars = week(&[whole(-3, 1), whole(5, 9), whole(-9, 30), whole(7, 8)]);
        let shapes: Vec<_> = bars
            .into_iter()
            .map(|bar| (bar.index, shape(bar)))
            .collect();
        assert_eq!(
            shapes,
            vec![
                (2, (0, 0, 7, true, true)),
                (0, (1, 0, 2, true, false)),
                (1, (1, 5, 2, false, true)),
            ]
        );
    }

    #[test]
    fn lanes_do_not_depend_on_the_order_of_the_items() {
        let (a, b, c) = (whole(0, 2), timed((1, 9), (4, 9)), whole(3, 3));
        let lanes = |items: &[Placed]| {
            let mut lanes: Vec<_> = week(items)
                .into_iter()
                .map(|bar| (items[bar.index].start, bar.lane))
                .collect();
            lanes.sort_unstable();
            lanes
        };
        let expected = lanes(&[a.clone(), b.clone(), c.clone()]);
        assert_eq!(
            expected.iter().map(|lane| lane.1).collect::<Vec<_>>(),
            [0, 1, 0]
        );
        assert_eq!(lanes(&[c, b, a]), expected);
    }

    #[test]
    fn a_row_with_room_shows_everything() {
        let bars = week(&[whole(0, 2), whole(1, 3)]);
        let fit = fit(&bars, &[1, 1, 0, 2, 0, 0, 0], 3);
        assert_eq!(fit.shown, vec![true, true]);
        let lines: Vec<_> = fit.days.iter().map(|day| (day.lines, day.chips)).collect();
        // Thursday has a bar in the second line and two chips: one line too many.
        assert_eq!(lines[..5], [(1, 1), (2, 1), (2, 0), (2, 0), (0, 0)]);
        assert_eq!((fit.days[1].hidden, fit.days[3].hidden), (0, 2));
    }

    #[test]
    fn a_bar_left_out_on_one_day_is_left_out_and_counted_on_all_its_days() {
        // Three bars over Monday to Wednesday, two chips on Tuesday, three lines.
        let bars = week(&[whole(0, 2), whole(0, 2), whole(0, 2)]);
        let fit = fit(&bars, &[0, 2, 0, 0, 0, 0, 0], 3);
        assert_eq!(fit.shown, vec![true, true, false]);
        let hidden: Vec<usize> = fit.days.iter().map(|day| day.hidden).collect();
        assert_eq!(hidden, vec![1, 3, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn every_event_of_a_day_is_shown_or_counted() {
        let items: Vec<Placed> = (0..6)
            .map(|index| whole(index % 3, 2 + index))
            .chain([whole(4, 4), timed((2, 22), (3, 3))])
            .collect();
        let bars = week(&items);
        let chips = [0, 4, 1, 0, 2, 9, 0];
        for room in 0..9 {
            let fit = fit(&bars, &chips, room);
            for (day, shown) in fit.days.iter().enumerate() {
                let on_day = bars.iter().zip(&fit.shown).filter(|(bar, _)| bar.on(day));
                let bars_shown = on_day.clone().filter(|(_, shown)| **shown).count();
                assert_eq!(
                    bars_shown + shown.chips + shown.hidden,
                    on_day.count() + chips[day],
                    "room {room}, day {day}"
                );
                let more = usize::from(shown.hidden > 0);
                assert!(
                    shown.lines + shown.chips + more <= room.max(1),
                    "room {room}"
                );
            }
        }
    }

    #[test]
    fn a_crowded_day_without_bars_leaves_a_line_for_the_rest() {
        let chips = |count, room| {
            let day = fit(&[], &[count], room).days[0];
            (day.chips, day.hidden)
        };
        assert_eq!(chips(0, 3), (0, 0));
        assert_eq!(chips(3, 3), (3, 0));
        assert_eq!(chips(4, 3), (2, 2));
        assert_eq!(chips(9, 3), (2, 7));
        assert_eq!(chips(1, 1), (1, 0));
        assert_eq!(chips(2, 1), (0, 2));
    }

    #[test]
    fn few_parallel_events_keep_their_lanes() {
        let spans = [(540, 600), (540, 600), (570, 700)];
        let (slots, more) = layout_within(&spans, 3);
        assert_eq!(more, [] as [More; 0]);
        let plain: Vec<Option<Slot>> = layout(&spans).into_iter().map(Some).collect();
        assert_eq!(slots, plain);
    }

    #[test]
    fn many_parallel_events_share_a_block() {
        let (slots, more) = layout_within(&[(540, 630); 10], 4);
        assert_eq!(slots.iter().flatten().count(), 3);
        assert_eq!(more.len(), 1);
        assert_eq!((more[0].start, more[0].end, more[0].count), (540, 630, 7));
        assert_eq!((more[0].slot.lane, more[0].slot.lanes), (3, 4));
        assert!(
            slots
                .iter()
                .flatten()
                .all(|slot| slot.lanes == 4 && slot.span == 1)
        );
    }

    #[test]
    fn a_single_event_beyond_the_lanes_is_shown_instead_of_a_block() {
        // Three at nine; at eleven only one is left beside the long one.
        let spans = [(540, 800), (540, 600), (540, 600), (550, 590), (660, 700)];
        let (slots, more) = layout_within(&spans, 3);
        assert_eq!(more.len(), 1);
        assert_eq!(more[0].count, 2);
        // The late one takes the lanes beside the long one.
        assert_eq!(slots[4].map(|slot| (slot.lane, slot.span)), Some((1, 2)));
        let (slots, more) = layout_within(&[(0, 60), (0, 60), (0, 60)], 2);
        assert_eq!((slots.iter().flatten().count(), more[0].count), (1, 2));
    }

    #[test]
    fn events_of_a_capped_day_never_overlap() {
        let spans: Vec<(i64, i64)> = (0..40)
            .map(|index| (index * 37 % 900, index * 37 % 900 + 20 + index * 13 % 200))
            .collect();
        for max in 2..6 {
            let (slots, more) = layout_within(&spans, max);
            let mut boxes: Vec<((i64, i64), Slot)> = slots
                .iter()
                .zip(&spans)
                .filter_map(|(slot, &span)| slot.map(|slot| (drawn(span), slot)))
                .collect();
            boxes.extend(more.iter().map(|more| ((more.start, more.end), more.slot)));
            let hidden: usize = more.iter().map(|more| more.count).sum();
            assert_eq!(slots.iter().flatten().count() + hidden, spans.len());
            for (index, (span, slot)) in boxes.iter().enumerate() {
                for (other_span, other) in &boxes[index + 1..] {
                    let beside =
                        slot.lane + slot.span <= other.lane || other.lane + other.span <= slot.lane;
                    assert!(beside || !overlaps(*span, *other_span), "{max}");
                }
            }
        }
    }

    #[test]
    fn the_week_opens_at_seven_earlier_events_or_now() {
        let view = Viewport {
            height: 600,
            hour: 44,
        };
        let seven = 7 * 44 - 10;
        assert_eq!(view.opening(None, None), seven);
        assert_eq!(view.opening(Some(9 * 60), Some(10 * 60)), seven);
        assert_eq!(view.opening(Some(5 * 60), Some(10 * 60)), 5 * 44 - 10);
        assert_eq!(view.opening(Some(0), None), 0);
        // Late now wins over an early event; so does an early now over the default.
        for now in [0, 3 * 60, 12 * 60, 21 * 60, 23 * 60 + 50] {
            for first in [None, Some(5 * 60)] {
                let top = view.opening(first, Some(now));
                let line = now * 44 / 60;
                assert!(top <= line && line < top + 600, "{now}");
            }
        }
        assert_eq!(view.opening(None, Some(23 * 60 + 50)), 24 * 44 - 600);
    }

    #[test]
    fn events_outside_the_visible_part_are_found_and_revealed() {
        let view = Viewport {
            height: 440,
            hour: 44,
        };
        let spans = [
            (60, 120),
            (300, 360),
            (480, 540),
            (1_200, 1_260),
            (1_380, 1_440),
        ];
        let top = 7 * 44;
        assert_eq!(view.outside(&spans, top), (vec![1, 0], vec![3, 4]));
        assert_eq!(view.reveal(spans[1], false), 5 * 44 - 10);
        let below = view.reveal(spans[3], true);
        assert_eq!(view.outside(&spans[3..4], below).1, [] as [usize; 0]);
        assert_eq!(view.reveal(spans[4], true), 24 * 44 - 440);
    }

    #[test]
    fn the_days_of_a_clock_change_are_found() {
        assert_eq!(clock_change(day(2027, 3, 27), berlin), None);
        let spring = clock_change(day(2027, 3, 28), berlin);
        let skipped = ClockChange {
            start: 120,
            end: 180,
            twice: false,
        };
        assert_eq!(spring, Some(skipped));
        let autumn = clock_change(day(2027, 10, 31), berlin);
        let twice = ClockChange {
            twice: true,
            ..skipped
        };
        assert_eq!(autumn, Some(twice));
        assert_eq!(clock_change(day(2027, 11, 1), berlin), None);
    }

    #[test]
    fn clock_changes_at_midnight_are_found_on_their_day() {
        // Offsets in hours that change at `hour` UTC of `utc_day`.
        let zone = |utc_day: i64, hour: i64, old: i32, new: i32| {
            move |utc: i64| {
                let changed = utc >= utc_day * DAY + hour * 3_600;
                (if changed { new } else { old }) * 3_600
            }
        };
        let skipped = ClockChange {
            start: 0,
            end: 60,
            twice: false,
        };
        let (cairo, beirut) = (day(2027, 4, 30), day(2027, 3, 28));
        let santiago = day(2027, 9, 5);
        for (day, offsets) in [
            (cairo, zone(cairo - 1, 22, 2, 3)),
            (beirut, zone(beirut - 1, 22, 2, 3)),
            (santiago, zone(santiago, 4, -4, -3)),
        ] {
            assert_eq!(clock_change(day - 1, offsets), None);
            assert_eq!(clock_change(day, offsets), Some(skipped));
            assert_eq!(clock_change(day + 1, offsets), None);
        }
        // Back at midnight: the last hour of the day before happens twice.
        let last_hour = ClockChange {
            start: 23 * 60,
            end: 24 * 60,
            twice: true,
        };
        let (cairo, santiago) = (day(2027, 10, 28), day(2027, 4, 3));
        for (day, offsets) in [
            (cairo, zone(cairo, 21, 3, 2)),
            (santiago, zone(santiago + 1, 3, -3, -4)),
        ] {
            assert_eq!(clock_change(day - 1, offsets), None);
            assert_eq!(clock_change(day, offsets), Some(last_hour));
            assert_eq!(clock_change(day + 1, offsets), None);
        }
    }

    #[test]
    fn events_on_a_clock_change_follow_the_hours_of_the_grid() {
        let autumn = day(2027, 10, 31);
        let change = clock_change(autumn, berlin);
        let at = |start: i64, end: i64| {
            let utc = autumn * DAY;
            Placed::new(item(utc + start * 60, utc + end * 60, false, false), berlin)
        };
        // 02:30 summer time to 02:30 winter time is an hour long.
        let repeated = at(30, 90);
        assert_eq!(repeated.minutes_on(autumn), (150, 150));
        assert_eq!(grid_minutes(&repeated, autumn, change), (150, 210));
        assert_eq!(time_label(&repeated, autumn), "02:30 – 02:30");
        // 02:45 to 02:15: half an hour.
        assert_eq!(time_label(&at(45, 75), autumn), "02:45 – 02:15");
        // One that ends after the hour is over ends beside its time.
        assert_eq!(grid_minutes(&at(-60, 180), autumn, change), (60, 240));
        let spring = day(2027, 3, 28);
        let utc = spring * DAY;
        let short = Placed::new(item(utc + 1_800, utc + 5_400, false, false), berlin);
        let change = clock_change(spring, berlin);
        assert_eq!(grid_minutes(&short, spring, change), (90, 210));
        assert_eq!(time_label(&short, spring), "01:30 – 03:30");
    }

    #[test]
    fn bars_over_a_clock_change_keep_their_days() {
        for (first, last) in [
            ((2027, 3, 27), (2027, 3, 29)),
            ((2027, 10, 30), (2027, 11, 1)),
        ] {
            let (first, last) = (day(first.0, first.1, first.2), day(last.0, last.1, last.2));
            let utc = |local: i64| local - i64::from(berlin(local - 7_200));
            let trip = Placed::new(
                item(
                    utc(first * DAY + 9 * 3_600),
                    utc(last * DAY + 17 * 3_600),
                    false,
                    false,
                ),
                berlin,
            );
            assert_eq!((trip.first_day(), trip.last_day()), (first, last));
            assert!(whole_range(&trip).contains("09:00") && whole_range(&trip).ends_with("17:00"));
        }
    }

    #[test]
    fn the_strip_shows_what_fits_its_lines() {
        assert_eq!(strip_fit(&[60, 60, 60], 200, 8, 30, 1), 3);
        assert_eq!(strip_fit(&[60, 60, 60], 190, 8, 30, 1), 2);
        assert_eq!(strip_fit(&[60; 10], 200, 8, 30, 2), 5);
        assert_eq!(strip_fit(&[60; 10], 50, 8, 30, 1), 1);
        assert_eq!(strip_fit(&[], 50, 8, 30, 1), 0);
    }
}
