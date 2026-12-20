//! Date and time fields in the regional format ([`crate::dates`]). Native `<input type="date">`
//! and `<input type="time">` follow the web view's language, not the region: an English Mac set
//! to Germany got `12/20/2026` and `4:05 PM`. These are text fields that show and read the
//! regional format (`20.12.2026`, `16:05`); a date field has a month calendar to pick from.
//!
//! The values stay ISO (`2026-12-20`, `16:05`). Text that names no date or time is passed on as
//! it is, so saving says what is wrong. The arrow keys up and down move a date by a day and a
//! time to the next or previous quarter hour.

use crate::calendar_time::{self, DAY, MonthGrid};
use crate::dates::{self, DatePart, Style};
use crate::format;
use crate::icon::Icon;
use jiff::civil::{Date, Time};
use leptos::html;
use leptos::prelude::*;
use leptos::web_sys::{HtmlInputElement, KeyboardEvent};
use wasm_bindgen::JsCast;

/// `text` with Arabic-Indic and Persian digits (`٢٠`, `۲۰`) as ASCII digits.
fn ascii_digits(text: &str) -> String {
    text.chars()
        .map(|character| {
            match character {
                '\u{660}'..='\u{669}' => {
                    char::from_u32(u32::from(character) - 0x660 + u32::from('0'))
                }
                '\u{6f0}'..='\u{6f9}' => {
                    char::from_u32(u32::from(character) - 0x6f0 + u32::from('0'))
                }
                _ => None,
            }
            .unwrap_or(character)
        })
        .collect()
}

/// The numbers in `text`: its runs of ASCII digits.
fn numbers(text: &str) -> Vec<&str> {
    text.split(|character: char| !character.is_ascii_digit())
        .filter(|run| !run.is_empty())
        .collect()
}

/// The date `text` names, read in the regional `order`: `20.12.2026`, `20.12.26`, `20.12` (in
/// `year`), or ISO `2026-12-20`.
fn parse_date(text: &str, order: [DatePart; 3], year: Option<i16>) -> Option<Date> {
    let text = ascii_digits(text);
    let numbers = numbers(&text);
    let order: Vec<DatePart> = if numbers.first().is_some_and(|first| first.len() == 4) {
        vec![DatePart::Year, DatePart::Month, DatePart::Day]
    } else if numbers.len() == 2 {
        order
            .into_iter()
            .filter(|part| *part != DatePart::Year)
            .collect()
    } else {
        order.to_vec()
    };
    if numbers.len() != order.len() {
        return None;
    }
    let (mut day, mut month, mut found_year) = (None, None, year);
    for (part, number) in order.into_iter().zip(numbers) {
        match part {
            DatePart::Day => day = number.parse::<i8>().ok(),
            DatePart::Month => month = number.parse::<i8>().ok(),
            DatePart::Year => {
                // Two digits are this century's; a year half typed (`202`) is none.
                let value = number.parse::<i16>().ok()?;
                found_year = Some(match number.len() {
                    1 | 2 => 2000 + value,
                    4 => value,
                    _ => return None,
                });
            }
        }
    }
    Date::new(found_year?, month?, day?).ok()
}

/// The time `text` names: `16:05`, `16.05`, `1605`, `9`, `4:05 PM`, `4 pm`. `am` and `pm` are
/// the regional words; an `a` or a `p` counts as well.
fn parse_time(text: &str, (am, pm): (&str, &str)) -> Option<Time> {
    let text = ascii_digits(text);
    let lower = text.to_lowercase();
    let says = |word: &str| !word.is_empty() && lower.contains(&word.to_lowercase());
    let afternoon = if says(pm) {
        Some(true)
    } else if says(am) {
        Some(false)
    } else if lower.contains('p') {
        Some(true)
    } else if lower.contains('a') {
        Some(false)
    } else {
        None
    };
    let (hour, minute): (i8, i8) = match numbers(&text).as_slice() {
        [both] if both.len() > 2 => {
            let (hour, minute) = both.split_at(both.len() - 2);
            (hour.parse().ok()?, minute.parse().ok()?)
        }
        [hour] => (hour.parse().ok()?, 0),
        [hour, minute, ..] => (hour.parse().ok()?, minute.parse().ok()?),
        [] => return None,
    };
    let hour = match afternoon {
        Some(true) if (1..12).contains(&hour) => hour + 12,
        Some(false) if hour == 12 => 0,
        _ => hour,
    };
    Time::new(hour, minute, 0, 0).ok()
}

/// Minutes since midnight.
fn minutes(time: Time) -> i64 {
    i64::from(time.hour()) * 60 + i64::from(time.minute())
}

/// The ISO time (`16:05`) of `minutes` since midnight, around the clock.
fn time_value(minutes: i64) -> String {
    let minutes = minutes.rem_euclid(24 * 60);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// What a field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Date,
    Time,
}

impl Kind {
    /// The text of the ISO value `iso`, or `iso` itself if it is none (text that did not parse).
    fn text(self, iso: &str) -> String {
        match self {
            Self::Date => iso.parse::<Date>().map_or_else(
                |_| iso.to_owned(),
                |date| dates::format(Style::FIELD_DATE, calendar_time::day_number(date) * DAY),
            ),
            Self::Time => iso.parse::<Time>().map_or_else(
                |_| iso.to_owned(),
                |time| dates::format(Style::FIELD_TIME, minutes(time) * 60),
            ),
        }
    }

    /// The ISO value `text` names; a date without a year takes the year of `current`.
    fn read(self, text: &str, current: &str) -> Option<String> {
        match self {
            Self::Date => {
                let year = current.parse::<Date>().ok().map(Date::year);
                parse_date(text, dates::date_order(), year).map(|date| date.to_string())
            }
            Self::Time => {
                let (am, pm) = dates::day_periods();
                parse_time(text, (&am, &pm)).map(|time| time_value(minutes(time)))
            }
        }
    }

    /// `iso` a day later or earlier, or at the next or previous quarter hour.
    fn step(self, iso: &str, later: bool) -> Option<String> {
        match self {
            Self::Date => {
                let day = calendar_time::day_number(iso.parse().ok()?);
                Some(calendar_time::civil(if later { day + 1 } else { day - 1 }).to_string())
            }
            Self::Time => {
                let now = minutes(iso.parse().ok()?);
                Some(time_value(if later {
                    (now.div_euclid(15) + 1) * 15
                } else {
                    ((now + 14).div_euclid(15) - 1) * 15
                }))
            }
        }
    }

    /// An example of the format, for an empty field.
    fn placeholder(self) -> String {
        match self {
            Self::Date => self.text("2026-12-31"),
            Self::Time => self.text("16:30"),
        }
    }

    fn class(self) -> &'static str {
        match self {
            Self::Date => "date-input",
            Self::Time => "time-input",
        }
    }
}

/// Takes what `input` holds: a value it names is written back in the regional format; text
/// that names none is passed on as it is.
fn commit(
    kind: Kind,
    input: &HtmlInputElement,
    value: Signal<String>,
    on_change: Callback<String>,
) {
    let text = input.value();
    let current = value.get_untracked();
    let new = kind.read(&text, &current).unwrap_or(text);
    input.set_value(&kind.text(&new));
    if new != current {
        on_change.run(new);
    }
}

/// The text field of a date or a time. A value it names is written back in the regional format
/// when the field is left or Enter is pressed (before the form is submitted).
#[component]
fn TextField(
    kind: Kind,
    label: &'static str,
    value: Signal<String>,
    on_change: Callback<String>,
    input_ref: NodeRef<html::Input>,
) -> impl IntoView {
    let take = move |input: &HtmlInputElement| commit(kind, input, value, on_change);
    let step = move |input: &HtmlInputElement, later: bool| {
        let current = value.get_untracked();
        let shown = kind.read(&input.value(), &current).unwrap_or(current);
        if let Some(new) = kind.step(&shown, later) {
            input.set_value(&kind.text(&new));
            on_change.run(new);
        }
    };
    let invalid = move || value.with(|iso| !iso.is_empty() && kind.read(iso, "").is_none());
    view! {
        <input type="text" class=kind.class() aria-label=label node_ref=input_ref
            autocomplete="off" spellcheck="false" placeholder=kind.placeholder()
            aria-invalid=move || invalid().to_string()
            prop:value=move || kind.text(&value.get())
            on:change=move |event| take(&event_target::<HtmlInputElement>(&event))
            on:keydown=move |event: KeyboardEvent| {
                let input = event_target::<HtmlInputElement>(&event);
                match event.key().as_str() {
                    "Enter" => take(&input),
                    "ArrowUp" | "ArrowDown" => {
                        event.prevent_default();
                        step(&input, event.key() == "ArrowUp");
                    }
                    _ => {}
                }
            } />
    }
}

/// A time field (ISO value `16:05`) in the regional format.
#[component]
pub(crate) fn TimeField(
    label: &'static str,
    #[prop(into)] value: Signal<String>,
    #[prop(into)] on_change: Callback<String>,
) -> impl IntoView {
    view! { <TextField kind=Kind::Time label value on_change input_ref=NodeRef::new() /> }
}

/// A date field (ISO value `2026-12-20`) in the regional format, with a calendar to pick from.
#[component]
pub(crate) fn DateField(
    label: &'static str,
    #[prop(into)] value: Signal<String>,
    #[prop(into)] on_change: Callback<String>,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let input = NodeRef::<html::Input>::new();
    let pick = Callback::new(move |day: Option<i64>| {
        open.set(false);
        if let Some(day) = day {
            let iso = calendar_time::civil(day).to_string();
            if iso != value.get_untracked() {
                on_change.run(iso);
            }
        }
        if let Some(input) = input.get_untracked() {
            let _ = input.focus();
        }
    });
    view! {
        // Escape while the calendar is open closes only the calendar, also before it has taken
        // the focus from the field.
        <div class="date-field" on:keydown=move |event: KeyboardEvent| {
            if event.key() == "Escape" && open.get_untracked() {
                event.prevent_default();
                event.stop_propagation();
                open.set(false);
            }
        }>
            <TextField kind=Kind::Date label value on_change input_ref=input />
            <button type="button" class="icon-button date-field-button"
                aria-label=format!("Choose {}", label.to_lowercase())
                aria-haspopup="dialog" aria-expanded=move || open.get().to_string()
                // The calendar keeps the focus, so a click here closes it rather than reopening it.
                on:mousedown=|event| event.prevent_default()
                on:click=move |_| {
                    // The field kept the focus, so what was typed is not taken yet: the calendar
                    // opens on it.
                    if !open.get_untracked()
                        && let Some(input) = input.get_untracked()
                    {
                        commit(Kind::Date, &input, value, on_change);
                    }
                    open.update(|open| *open = !*open);
                }>
                <Icon icon=icondata::LuCalendar />
            </button>
            <Show when=move || open.get()>
                <DatePicker label open on_pick=pick
                    selected={value.get_untracked().parse::<Date>().ok().map(calendar_time::day_number)} />
            </Show>
        </div>
    }
}

/// The day a key moves the calendar's focus to from `day`: arrows by a day or a week, Page Up
/// and Page Down by a month, Home and End to the start and end of the week.
fn moved(key: &str, day: i64) -> Option<i64> {
    Some(match key {
        "ArrowLeft" => day - 1,
        "ArrowRight" => day + 1,
        "ArrowUp" => day - 7,
        "ArrowDown" => day + 7,
        "PageUp" => month_away(day, -1),
        "PageDown" => month_away(day, 1),
        "Home" => calendar_time::week_start(day),
        "End" => calendar_time::week_start(day) + 6,
        _ => return None,
    })
}

/// The same day `months` months away (the month's last day if it is shorter).
fn month_away(day: i64, months: i32) -> i64 {
    calendar_time::civil(day)
        .checked_add(jiff::Span::new().months(months))
        .map_or(day, calendar_time::day_number)
}

/// Focuses the day of `grid` that takes the focus, once it is drawn.
fn focus_day(grid: NodeRef<html::Div>) {
    request_animation_frame(move || {
        if let Some(day) = grid
            .try_get_untracked()
            .flatten()
            .and_then(|grid| grid.query_selector("[tabindex=\"0\"]").ok().flatten())
            .and_then(|day| day.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = day.focus();
        }
    });
}

/// Whether `event` happened on a day of the calendar (not on its month buttons).
fn on_day(event: &KeyboardEvent) -> bool {
    event
        .target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        .is_some_and(|target| target.class_list().contains("date-picker-day"))
}

/// What marks a day of the calendar, and what a click on it does.
#[derive(Clone, Copy)]
struct Marks {
    selected: Option<i64>,
    today: i64,
    on_pick: Callback<Option<i64>>,
}

/// A day of the calendar for the month of `focused`; only the focused day is a tab stop.
fn day_button(day: i64, focused: i64, month: MonthGrid, marks: Marks) -> impl IntoView {
    view! {
        <button type="button" role="gridcell" class="date-picker-day"
            class:outside=!month.in_month(day) class:today=day == marks.today
            aria-selected=(marks.selected == Some(day)).to_string()
            aria-current=(day == marks.today).then_some("date")
            aria-label=dates::format(Style::WEEKDAY_DATE, day * DAY)
            tabindex=if day == focused { "0" } else { "-1" }
            on:click=move |_| marks.on_pick.run(Some(day))>
            {calendar_time::civil(day).day().to_string()}
        </button>
    }
}

/// The weekday names over the calendar, regional and from the week start the month view uses.
fn weekday_heads(today: i64) -> impl IntoView {
    let first = calendar_time::week_start(today);
    let heads = (first..first + 7)
        .map(|day| {
            view! {
                <span class="date-picker-weekday" role="columnheader"
                    aria-label=dates::format(Style::WEEKDAY, day * DAY)>
                    {dates::format(Style::WEEKDAY_SHORT, day * DAY)}
                </span>
            }
        })
        .collect_view();
    view! { <div class="date-picker-week" role="row">{heads}</div> }
}

/// The month calendar of a date field. `on_pick` gets the day picked, or None for Escape; it
/// closes the calendar and gives the field the focus back. Focus leaving it closes it as well.
#[component]
fn DatePicker(
    label: &'static str,
    selected: Option<i64>,
    open: RwSignal<bool>,
    on_pick: Callback<Option<i64>>,
) -> impl IntoView {
    let today = calendar_time::local_day(format::now_seconds(), format::local_offset_seconds);
    let marks = Marks {
        selected,
        today,
        on_pick,
    };
    let focused = RwSignal::new(selected.unwrap_or(today));
    let (picker, grid) = (NodeRef::<html::Div>::new(), NodeRef::<html::Div>::new());
    focus_day(grid);
    let go = move |day: i64| {
        focused.set(day);
        focus_day(grid);
    };
    let key = move |event: KeyboardEvent| {
        if event.key() == "Escape" {
            // Closes the calendar, not the dialog.
            event.prevent_default();
            event.stop_propagation();
            on_pick.run(None);
        } else if matches!(event.key().as_str(), "Enter" | " ") && on_day(&event) {
            // The marked day, not the button under the focus: after a month change the focus
            // reaches the new day only a frame later.
            event.prevent_default();
            on_pick.run(Some(focused.get_untracked()));
        } else if let Some(day) = moved(&event.key(), focused.get_untracked()) {
            event.prevent_default();
            go(day);
        }
    };
    // Checked a frame later: a day redrawn under the focus may lose it for a moment.
    let leave = move |_| {
        request_animation_frame(move || {
            let active = document().active_element();
            let inside = picker.try_get_untracked().flatten().is_some_and(|picker| {
                picker.contains(
                    active
                        .as_ref()
                        .map(wasm_bindgen::JsCast::unchecked_ref::<web_sys::Node>),
                )
            });
            if !inside {
                let _ = open.try_set(false);
            }
        });
    };
    let weeks = move || {
        let current = focused.get();
        let month = MonthGrid::new(current);
        (0..month.weeks)
            .map(|week| {
                let days = (0..7)
                    .map(|weekday| {
                        day_button(month.first + week * 7 + weekday, current, month, marks)
                    })
                    .collect_view();
                view! { <div class="date-picker-week" role="row">{days}</div> }
            })
            .collect_view()
    };
    view! {
        <div class="date-picker" role="dialog" aria-label=label node_ref=picker
            on:mousedown=|event| event.prevent_default() on:keydown=key on:focusout=leave>
            <div class="date-picker-header">
                <button type="button" class="icon-button" aria-label="Previous month"
                    on:click=move |_| go(month_away(focused.get_untracked(), -1))>
                    <Icon icon=icondata::LuChevronLeft />
                </button>
                <span class="date-picker-title" aria-live="polite">
                    {move || calendar_time::month_label(focused.get())}
                </span>
                <button type="button" class="icon-button" aria-label="Next month"
                    on:click=move |_| go(month_away(focused.get_untracked(), 1))>
                    <Icon icon=icondata::LuChevronRight />
                </button>
            </div>
            <div class="date-picker-grid" role="grid" node_ref=grid>
                {weekday_heads(today)}
                {weeks}
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DMY: [DatePart; 3] = [DatePart::Day, DatePart::Month, DatePart::Year];
    const MDY: [DatePart; 3] = [DatePart::Month, DatePart::Day, DatePart::Year];

    #[test]
    fn dates_are_read_in_the_regional_order() {
        let december_20 = Some(Date::constant(2026, 12, 20));
        for text in [
            "20.12.2026",
            "20/12/2026",
            "20.12.26",
            "2026-12-20",
            " 20 . 12 . 2026 ",
        ] {
            assert_eq!(parse_date(text, DMY, None), december_20, "{text}");
        }
        assert_eq!(parse_date("12/20/2026", MDY, None), december_20);
        // Without a year: the year of the value before.
        assert_eq!(parse_date("20.12.", DMY, Some(2026)), december_20);
        assert_eq!(parse_date("20.12.", DMY, None), None);
        for text in ["", "31.02.2026", "20.13.2026", "tomorrow", "1.2.3.4"] {
            assert_eq!(parse_date(text, DMY, Some(2026)), None, "{text}");
        }
    }

    #[test]
    fn arabic_and_persian_digits_are_read() {
        let december_20 = Some(Date::constant(2026, 12, 20));
        assert_eq!(parse_date("٢٠/١٢/٢٠٢٦", DMY, None), december_20);
        assert_eq!(parse_date("۲۰/۱۲/۲۰۲۶", DMY, None), december_20);
        let five_past_four = Some(Time::constant(16, 5, 0, 0));
        assert_eq!(parse_time("١٦:٠٥", ("AM", "PM")), five_past_four);
        assert_eq!(parse_time("۱۶:۰۵", ("AM", "PM")), five_past_four);
    }

    #[test]
    fn a_year_takes_two_or_four_digits() {
        assert_eq!(
            parse_date("20.12.6", DMY, None),
            Some(Date::constant(2006, 12, 20))
        );
        assert_eq!(parse_date("20.12.202", DMY, None), None);
        assert_eq!(parse_date("20.12.20260", DMY, None), None);
    }

    #[test]
    fn times_are_read_with_either_clock() {
        let periods = ("AM", "PM");
        let at = |hour, minute| Some(Time::constant(hour, minute, 0, 0));
        for (text, time) in [
            ("16:05", at(16, 5)),
            ("16.05", at(16, 5)),
            ("1605", at(16, 5)),
            ("905", at(9, 5)),
            ("9", at(9, 0)),
            ("4:05 PM", at(16, 5)),
            ("4 pm", at(16, 0)),
            ("12:30 AM", at(0, 30)),
            ("12:30 PM", at(12, 30)),
            ("9:15 a.m.", at(9, 15)),
            ("16:05:30", at(16, 5)),
            ("", None),
            ("25:00", None),
            ("9:75", None),
            ("noon", None),
        ] {
            assert_eq!(parse_time(text, periods), time, "{text}");
        }
        // The regional words for AM and PM count too.
        assert_eq!(parse_time("4:05 nachm.", ("vorm.", "nachm.")), at(16, 5));
        assert_eq!(parse_time("9:05 vorm.", ("vorm.", "nachm.")), at(9, 5));
    }

    #[test]
    fn fields_write_back_what_they_read() {
        assert_eq!(Kind::Date.text("2026-12-20"), "20/12/2026");
        assert_eq!(Kind::Time.text("09:05"), "09:05");
        assert_eq!(Kind::Date.text("next week"), "next week");
        assert_eq!(
            Kind::Date.read("20/12", "2026-01-01").as_deref(),
            Some("2026-12-20")
        );
        assert_eq!(Kind::Time.read("905", "").as_deref(), Some("09:05"));
    }

    #[test]
    fn arrows_step_by_a_day_or_a_quarter_hour() {
        assert_eq!(
            Kind::Date.step("2026-12-31", true).as_deref(),
            Some("2027-01-01")
        );
        assert_eq!(
            Kind::Date.step("2026-03-01", false).as_deref(),
            Some("2026-02-28")
        );
        assert_eq!(Kind::Time.step("10:07", true).as_deref(), Some("10:15"));
        assert_eq!(Kind::Time.step("10:07", false).as_deref(), Some("10:00"));
        assert_eq!(Kind::Time.step("10:00", false).as_deref(), Some("09:45"));
        assert_eq!(Kind::Time.step("23:50", true).as_deref(), Some("00:00"));
        assert_eq!(Kind::Time.step("00:00", false).as_deref(), Some("23:45"));
        assert_eq!(Kind::Time.step("soon", true), None);
    }

    #[test]
    fn calendar_keys_move_by_day_week_and_month() {
        let day = |year, month, day| calendar_time::day_number(Date::constant(year, month, day));
        let wednesday = day(2027, 3, 10);
        assert_eq!(moved("ArrowRight", wednesday), Some(wednesday + 1));
        assert_eq!(moved("ArrowUp", wednesday), Some(wednesday - 7));
        assert_eq!(moved("Home", wednesday), Some(day(2027, 3, 8)));
        assert_eq!(moved("End", wednesday), Some(day(2027, 3, 14)));
        assert_eq!(moved("PageDown", wednesday), Some(day(2027, 4, 10)));
        // A shorter month: its last day.
        assert_eq!(moved("PageDown", day(2027, 1, 31)), Some(day(2027, 2, 28)));
        assert_eq!(moved("Tab", wednesday), None);
    }
}
