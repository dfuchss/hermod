//! Dates and times in the system's regional format ([`RegionalFormat`], from the backend at
//! start), through `Intl.DateTimeFormat`. Every function here takes *local seconds*: the
//! viewer's wall-clock time read as if it were UTC (see [`crate::calendar_time`]), so which day
//! or time to show is decided by pure code and the formatter only spells it out (in UTC).
//!
//! The formatters are made once per [`Style`] and kept. Native builds (the unit tests) have no
//! `Intl`: there a stand-in spells every style close to `en-GB` (not exactly: `Intl`'s own
//! output varies with the ICU version), enough to test which parts are shown.

use hermod_protocol::RegionalFormat;

/// How wide a weekday or month name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Width {
    /// `Tue`, `Dec`
    Short,
    /// `Tuesday`, `December`
    Long,
    /// The month as a number, `12`.
    Numeric,
}

/// The calendar a date is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Calendar {
    /// The locale's own, e.g. the Persian calendar in `fa-IR`.
    Locale,
    /// Gregorian whatever the locale: for a day and month without a year, which another
    /// calendar could only convert by inventing one.
    Gregorian,
}

/// The parts of a date or time to show; the locale decides their order and punctuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Style {
    weekday: Option<Width>,
    day: bool,
    month: Option<Width>,
    year: bool,
    time: Option<Clock>,
    calendar: Calendar,
    digits: Digits,
}

/// How exact a time is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Clock {
    /// `14`, or `2 PM`.
    Hour,
    /// `14:05`, or `2:05 PM`.
    Minute,
}

/// The digits a date is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Digits {
    /// The locale's own, e.g. Arabic-Indic digits in `ar-EG`.
    Locale,
    /// Latin whatever the locale: text a form field reads back.
    Latin,
}

/// A part of a numeric date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatePart {
    Day,
    Month,
    Year,
}

impl Style {
    const NONE: Self = Self {
        weekday: None,
        day: false,
        month: None,
        year: false,
        time: None,
        calendar: Calendar::Locale,
        digits: Digits::Locale,
    };
    /// `14:05`, or `2:05 PM`.
    pub(crate) const TIME: Self = Self {
        time: Some(Clock::Minute),
        ..Self::NONE
    };
    /// The hour alone, `2 PM`.
    const HOUR: Self = Self {
        time: Some(Clock::Hour),
        ..Self::NONE
    };
    /// The day of the month, `8`.
    pub(crate) const DAY: Self = Self {
        day: true,
        ..Self::NONE
    };
    /// `December 2026`.
    pub(crate) const MONTH_YEAR: Self = Self {
        month: Some(Width::Long),
        year: true,
        ..Self::NONE
    };
    /// `8 Dec`.
    pub(crate) const DAY_MONTH: Self = Self {
        month: Some(Width::Short),
        ..Self::DAY
    };
    /// `8 December`.
    pub(crate) const DAY_MONTH_LONG: Self = Self {
        month: Some(Width::Long),
        ..Self::DAY
    };
    /// `8 December` of every year (a birthday), in the Gregorian calendar.
    pub(crate) const YEARLESS_DAY_MONTH: Self = Self {
        calendar: Calendar::Gregorian,
        ..Self::DAY_MONTH_LONG
    };
    /// `08/12/2026`.
    pub(crate) const SHORT_DATE: Self = Self {
        month: Some(Width::Numeric),
        year: true,
        ..Self::DAY
    };
    /// `08/12/2026` in a date field: Gregorian with Latin digits, so it reads back.
    pub(crate) const FIELD_DATE: Self = Self {
        calendar: Calendar::Gregorian,
        digits: Digits::Latin,
        ..Self::SHORT_DATE
    };
    /// `14:05` in a time field, with Latin digits.
    pub(crate) const FIELD_TIME: Self = Self {
        digits: Digits::Latin,
        ..Self::TIME
    };
    /// `8 Dec 2026`.
    pub(crate) const MEDIUM_DATE: Self = Self {
        year: true,
        ..Self::DAY_MONTH
    };
    /// `8 December 2026`.
    pub(crate) const LONG_DATE: Self = Self {
        year: true,
        ..Self::DAY_MONTH_LONG
    };
    /// `Tuesday`.
    pub(crate) const WEEKDAY: Self = Self {
        weekday: Some(Width::Long),
        ..Self::NONE
    };
    /// `Tue`.
    pub(crate) const WEEKDAY_SHORT: Self = Self {
        weekday: Some(Width::Short),
        ..Self::NONE
    };
    /// `Tue 8 December`.
    pub(crate) const WEEKDAY_DAY_MONTH: Self = Self {
        weekday: Some(Width::Short),
        ..Self::DAY_MONTH_LONG
    };
    /// `Tue 8 December 2026`.
    pub(crate) const WEEKDAY_DATE: Self = Self {
        weekday: Some(Width::Short),
        ..Self::LONG_DATE
    };
    /// `Tue 8 December 2026, 14:05`.
    pub(crate) const WEEKDAY_DATE_TIME: Self = Self {
        time: Some(Clock::Minute),
        ..Self::WEEKDAY_DATE
    };
    /// `Tue 8 Dec 2026, 14:05`, the reader's date.
    pub(crate) const FULL: Self = Self {
        weekday: Some(Width::Short),
        time: Some(Clock::Minute),
        ..Self::MEDIUM_DATE
    };
}

#[cfg(target_arch = "wasm32")]
use intl as backend;
#[cfg(not(target_arch = "wasm32"))]
use stand_in as backend;

/// Formats from now on in `format` (once at start, before any date is shown).
pub(crate) fn set_regional(format: &RegionalFormat) {
    backend::set_regional(format);
}

/// The labels of the full hours `hours` of a day, short enough for a narrow column: `14:00`,
/// or `2 PM` with a 12-hour clock.
pub(crate) fn hour_labels(hours: std::ops::Range<i64>) -> Vec<(i64, String)> {
    let style = hour_style(!day_periods().0.is_empty());
    hours
        .map(|hour| (hour, format(style, hour * 3_600)))
        .collect()
}

/// How a full hour is written with a 12-hour clock (`twelve`) or a 24-hour one.
const fn hour_style(twelve: bool) -> Style {
    if twelve { Style::HOUR } else { Style::TIME }
}

/// `local` seconds in `style`.
pub(crate) fn format(style: Style, local: i64) -> String {
    backend::format(style, local)
}

/// The order of day, month and year in [`Style::FIELD_DATE`].
pub(crate) fn date_order() -> [DatePart; 3] {
    backend::date_order()
}

/// The words for AM and PM of [`Style::FIELD_TIME`] (empty with a 24-hour clock).
pub(crate) fn day_periods() -> (String, String) {
    backend::day_periods()
}

/// The days `first` to `last` (local seconds) in `style`, as short as the locale writes them:
/// `8–14 March 2027` rather than `8 March 2027 – 14 March 2027`.
pub(crate) fn range(style: Style, first: i64, last: i64) -> String {
    backend::range(style, first, last)
}

/// The formatters of the web view's `Intl`.
#[cfg(target_arch = "wasm32")]
mod intl {
    use super::{Calendar, Clock, DatePart, Digits, Style, Width};
    use hermod_protocol::{HourCycle, RegionalFormat};
    use js_sys::Intl::{
        DateTimeFormat, DateTimeFormatOptions, DayFormat, MonthFormat, NumericFormat,
        WeekdayFormat, YearFormat,
    };
    use js_sys::{Array, Date};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use wasm_bindgen::JsValue;

    thread_local! {
        static REGIONAL: RefCell<RegionalFormat> = RefCell::default();
        static FORMATTERS: RefCell<HashMap<Style, DateTimeFormat>> = RefCell::default();
    }

    pub(super) fn set_regional(format: &RegionalFormat) {
        REGIONAL.set(format.clone());
        FORMATTERS.with_borrow_mut(HashMap::clear);
    }

    fn date(local: i64) -> Date {
        #[expect(clippy::cast_precision_loss, reason = "Unix milliseconds fit an f64")]
        let milliseconds = local as f64 * 1000.0;
        Date::new(&JsValue::from_f64(milliseconds))
    }

    /// Calls `use_it` with the formatter of `style`, made on first use.
    fn with_formatter<R>(style: Style, use_it: impl FnOnce(&DateTimeFormat) -> R) -> R {
        FORMATTERS.with_borrow_mut(|formatters| {
            use_it(formatters.entry(style).or_insert_with(|| formatter(style)))
        })
    }

    fn formatter(style: Style) -> DateTimeFormat {
        let regional = REGIONAL.with_borrow(Clone::clone);
        let options = options(style);
        if style.time.is_some() {
            match regional.hour_cycle {
                Some(HourCycle::H12) => options.set_hour_cycle(js_sys::Intl::HourCycle::H12),
                Some(HourCycle::H23) => options.set_hour_cycle(js_sys::Intl::HourCycle::H23),
                None => {}
            }
        }
        // The backend passes only well-formed BCP 47 tags (language, maybe a script and a
        // region, maybe `-u-ca-` with a known calendar), which never make the constructor throw.
        let locales: Array = regional
            .locale
            .iter()
            .map(|locale| JsValue::from_str(locale))
            .collect();
        if style.time.is_some() && pads_hours(&locales, regional.hour_cycle) {
            // WebKit writes a numeric hour as `9:30` even where the locale's own clock shows
            // `09:30`; locales that write `9:30` themselves (ja, fi, …) keep the numeric hour.
            options.set_hour(NumericFormat::TwoDigit);
        }
        DateTimeFormat::new(&locales, &options)
    }

    /// Whether the locale's own short time, with the user's clock, writes 9 o'clock as `09`.
    fn pads_hours(locales: &Array, hour_cycle: Option<HourCycle>) -> bool {
        let options = DateTimeFormatOptions::new();
        options.set_time_zone("UTC");
        options.set_time_style(js_sys::Intl::DateTimeStyle::Short);
        match hour_cycle {
            Some(HourCycle::H12) => options.set_hour_cycle(js_sys::Intl::HourCycle::H12),
            Some(HourCycle::H23) => options.set_hour_cycle(js_sys::Intl::HourCycle::H23),
            None => {}
        }
        let nine = date(9 * 3_600);
        let text: String = DateTimeFormat::new(locales, &options)
            .format()
            .call1(&JsValue::UNDEFINED, &nine)
            .ok()
            .and_then(|text| text.as_string())
            .unwrap_or_default();
        text.chars()
            .filter(char::is_ascii_digit)
            .take(2)
            .eq("09".chars())
    }

    fn options(style: Style) -> DateTimeFormatOptions {
        let options = DateTimeFormatOptions::new();
        // Local seconds are wall-clock time read as UTC.
        options.set_time_zone("UTC");
        if style.calendar == Calendar::Gregorian {
            options.set_calendar("gregory");
        }
        if style.digits == Digits::Latin {
            options.set_numbering_system("latn");
        }
        match style.weekday {
            Some(Width::Long) => options.set_weekday(WeekdayFormat::Long),
            Some(_) => options.set_weekday(WeekdayFormat::Short),
            None => {}
        }
        if style.day {
            options.set_day(DayFormat::Numeric);
        }
        match style.month {
            Some(Width::Short) => options.set_month(MonthFormat::Short),
            Some(Width::Long) => options.set_month(MonthFormat::Long),
            Some(Width::Numeric) => options.set_month(MonthFormat::Numeric),
            None => {}
        }
        if style.year {
            options.set_year(YearFormat::Numeric);
        }
        if style.time.is_some() {
            options.set_hour(NumericFormat::Numeric);
        }
        if style.time == Some(Clock::Minute) {
            options.set_minute(NumericFormat::TwoDigit);
        }
        options
    }

    pub(super) fn format(style: Style, local: i64) -> String {
        let date = date(local);
        with_formatter(style, |formatter| {
            formatter
                .format()
                .call1(&JsValue::UNDEFINED, &date)
                .ok()
                .and_then(|text| text.as_string())
                .unwrap_or_default()
        })
    }

    /// The parts of `local` in `style`, as (type, text) pairs.
    fn parts(style: Style, local: i64) -> Vec<(String, String)> {
        let date = date(local);
        with_formatter(style, |formatter| {
            formatter
                .format_to_parts(&date)
                .iter()
                .map(|part| {
                    let field = |name: &str| {
                        js_sys::Reflect::get(&part, &JsValue::from_str(name))
                            .ok()
                            .and_then(|value| value.as_string())
                            .unwrap_or_default()
                    };
                    (field("type"), field("value"))
                })
                .collect()
        })
    }

    pub(super) fn date_order() -> [DatePart; 3] {
        let order: Vec<DatePart> = parts(Style::FIELD_DATE, 0)
            .into_iter()
            .filter_map(|(kind, _)| match kind.as_str() {
                "day" => Some(DatePart::Day),
                "month" => Some(DatePart::Month),
                "year" => Some(DatePart::Year),
                _ => None,
            })
            .collect();
        order
            .try_into()
            .unwrap_or([DatePart::Day, DatePart::Month, DatePart::Year])
    }

    pub(super) fn day_periods() -> (String, String) {
        let period = |local| {
            parts(Style::FIELD_TIME, local)
                .into_iter()
                // Older engines spell it `dayperiod`.
                .find(|(kind, _)| kind.eq_ignore_ascii_case("dayPeriod"))
                .map_or_else(String::new, |(_, text)| text)
        };
        (period(3 * 3_600), period(15 * 3_600))
    }

    pub(super) fn range(style: Style, first: i64, last: i64) -> String {
        let (start, end) = (date(first), date(last));
        with_formatter(style, |formatter| {
            formatter.format_range(&start, &end).map(String::from).ok()
        })
        .unwrap_or_else(|| format!("{} – {}", format(style, first), format(style, last)))
    }
}

/// What native builds show instead: close to `en-GB`, from `strftime` patterns.
#[cfg(not(target_arch = "wasm32"))]
mod stand_in {
    use super::{Clock, DatePart, Style, Width};
    use hermod_protocol::RegionalFormat;
    use jiff::Timestamp;
    use jiff::tz::TimeZone;

    /// Native builds have no `Intl` to hand the format to.
    pub(super) fn set_regional(_format: &RegionalFormat) {}

    pub(super) fn date_order() -> [DatePart; 3] {
        [DatePart::Day, DatePart::Month, DatePart::Year]
    }

    pub(super) fn day_periods() -> (String, String) {
        ("AM".to_owned(), "PM".to_owned())
    }

    /// The `strftime` pattern of `style`.
    fn pattern(style: Style) -> String {
        if style.month == Some(Width::Numeric) {
            return "%d/%m/%Y".to_owned();
        }
        let weekday = style.weekday.map(|width| match width {
            Width::Long => "%A",
            _ => "%a",
        });
        let month = style.month.map(|width| match width {
            Width::Long => "%B",
            _ => "%b",
        });
        let date: Vec<&str> = [weekday, style.day.then_some("%-d"), month]
            .into_iter()
            .flatten()
            .chain(style.year.then_some("%Y"))
            .collect();
        match (date.is_empty(), style.time) {
            (true, Some(Clock::Hour)) => "%-I %p".to_owned(),
            (true, _) => "%H:%M".to_owned(),
            (false, Some(_)) => format!("{}, %H:%M", date.join(" ")),
            (false, None) => date.join(" "),
        }
    }

    pub(super) fn format(style: Style, local: i64) -> String {
        Timestamp::from_second(local).map_or_else(
            |_| String::new(),
            |time| {
                time.to_zoned_datetime(TimeZone::UTC)
                    .strftime(&pattern(style))
                    .to_string()
            },
        )
    }

    /// The shared month and year are written once: `8–14 March 2027`, `24 November – 8
    /// December 2026`.
    pub(super) fn range(style: Style, first: i64, last: i64) -> String {
        let same = |pattern: &str| {
            let part = |local| {
                Timestamp::from_second(local).map_or_else(
                    |_| String::new(),
                    |time| {
                        time.to_zoned_datetime(TimeZone::UTC)
                            .strftime(pattern)
                            .to_string()
                    },
                )
            };
            part(first) == part(last)
        };
        match (same("%Y-%m"), same("%Y")) {
            (true, _) => format!("{}–{}", format(Style::DAY, first), format(style, last)),
            (false, true) => {
                let start = Style {
                    year: false,
                    ..style
                };
                format!("{} – {}", format(start, first), format(style, last))
            }
            (false, false) => format!("{} – {}", format(style, first), format(style, last)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tue, 8 Dec 2026 14:05 (local seconds).
    const AFTERNOON: i64 = 1_796_738_700;
    const DAY_SECONDS: i64 = 86_400;

    #[test]
    fn every_style_has_its_parts() {
        for (style, text) in [
            (Style::TIME, "14:05"),
            (Style::DAY, "8"),
            (Style::MONTH_YEAR, "December 2026"),
            (Style::DAY_MONTH, "8 Dec"),
            (Style::DAY_MONTH_LONG, "8 December"),
            (Style::YEARLESS_DAY_MONTH, "8 December"),
            (Style::SHORT_DATE, "08/12/2026"),
            (Style::FIELD_DATE, "08/12/2026"),
            (Style::FIELD_TIME, "14:05"),
            (Style::MEDIUM_DATE, "8 Dec 2026"),
            (Style::LONG_DATE, "8 December 2026"),
            (Style::WEEKDAY, "Tuesday"),
            (Style::WEEKDAY_SHORT, "Tue"),
            (Style::WEEKDAY_DAY_MONTH, "Tue 8 December"),
            (Style::WEEKDAY_DATE, "Tue 8 December 2026"),
            (Style::WEEKDAY_DATE_TIME, "Tue 8 December 2026, 14:05"),
            (Style::FULL, "Tue 8 Dec 2026, 14:05"),
        ] {
            assert_eq!(format(style, AFTERNOON), text);
        }
    }

    #[test]
    fn full_hours_are_short_with_a_12_hour_clock() {
        let noon = 12 * 3_600;
        assert_eq!(format(hour_style(false), noon), "12:00");
        assert_eq!(format(hour_style(true), noon), "12 PM");
        assert_eq!(format(hour_style(true), 4 * 3_600), "4 AM");
        // The stand-in has words for AM and PM, as a 12-hour locale does.
        let labels = hour_labels(1..24);
        assert_eq!(labels.len(), 23);
        assert_eq!(labels[22], (23, "11 PM".to_owned()));
    }

    #[test]
    fn ranges_write_what_they_share_once() {
        let range_from =
            |days: i64| range(Style::LONG_DATE, AFTERNOON, AFTERNOON + days * DAY_SECONDS);
        assert_eq!(range_from(6), "8–14 December 2026");
        assert_eq!(range_from(30), "8 December 2026 – 7 January 2027");
        assert_eq!(
            range(Style::LONG_DATE, AFTERNOON - 14 * DAY_SECONDS, AFTERNOON),
            "24 November – 8 December 2026"
        );
    }
}
