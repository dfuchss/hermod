//! Display texts of dates, addresses and sizes. Addresses and sizes are pure. Dates are
//! chosen by pure code (which day, which form) and spelled out by [`crate::dates`] in the
//! regional format set at start; [`now_seconds`], [`local_offset_seconds`] and [`day`] read
//! the browser (natively, the offset is UTC).

use crate::dates::{self, Style};
use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, ZonedDateTime};

/// Now as Unix seconds, from the browser clock.
pub(crate) fn now_seconds() -> i64 {
    // Milliseconds since 1970 fit an f64 exactly; whole seconds fit an i64.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "whole seconds of the clock"
    )]
    let seconds = (js_sys::Date::now() / 1000.0) as i64;
    seconds
}

/// The local UTC offset at `timestamp` (it changes with daylight saving time), from the browser.
#[cfg(target_arch = "wasm32")]
pub(crate) fn local_offset_seconds(timestamp: i64) -> i32 {
    #[expect(clippy::cast_precision_loss, reason = "Unix milliseconds fit an f64")]
    let date = js_sys::Date::new(&(timestamp as f64 * 1000.0).into());
    // Minutes *west* of UTC, at most a day.
    #[expect(clippy::cast_possible_truncation, reason = "at most 1440 minutes")]
    let minutes_west = date.get_timezone_offset() as i32;
    -minutes_west * 60
}

/// Native builds (the unit tests) have no browser: UTC.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const fn local_offset_seconds(_timestamp: i64) -> i32 {
    0
}

fn local(timestamp: i64, offset_seconds: i32) -> Option<ZonedDateTime> {
    let offset = Offset::from_seconds(offset_seconds).ok()?;
    let instant = Timestamp::from_second(timestamp).ok()?;
    Some(instant.to_zoned_datetime(TimeZone::fixed(offset)))
}

/// Which form a date takes in the message list: the time today, day and month this year, else
/// a short date (all in the viewer's local time).
fn list_style(timestamp: i64, now: i64, offset_seconds: i32) -> Option<Style> {
    let date = local(timestamp, offset_seconds)?;
    let today = local(now, offset_seconds)?;
    Some(if date.date() == today.date() {
        Style::TIME
    } else if date.year() == today.year() {
        Style::DAY_MONTH
    } else {
        Style::SHORT_DATE
    })
}

/// A date in the message list: the time today, day and month this year, else a short date.
pub(crate) fn list_date(timestamp: i64, now: i64, offset_seconds: i32) -> String {
    list_style(timestamp, now, offset_seconds).map_or_else(String::new, |style| {
        dates::format(style, timestamp + i64::from(offset_seconds))
    })
}

/// A date in the reader, with weekday and time, e.g. `Tue 8 Dec 2026, 14:05`.
pub(crate) fn full_date(timestamp: i64, offset_seconds: i32) -> String {
    local(timestamp, offset_seconds).map_or_else(String::new, |_| {
        dates::format(Style::FULL, timestamp + i64::from(offset_seconds))
    })
}

/// A moment in the user's time zone with weekday and time, e.g. `Tue 8 Dec 2026, 14:05`.
pub(crate) fn day_time(timestamp: i64) -> String {
    full_date(timestamp, local_offset_seconds(timestamp))
}

/// A fingerprint in groups of four, e.g. `ABCD 1234 …`, as gpg shows it.
pub(crate) fn fingerprint(fingerprint: &str) -> String {
    let characters: Vec<char> = fingerprint.chars().collect();
    characters
        .chunks(4)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The local day of `timestamp`, e.g. `9 Dec 2026`, for the dates of keys.
pub(crate) fn day(timestamp: i64) -> String {
    day_at(timestamp, local_offset_seconds(timestamp))
}

fn day_at(timestamp: i64, offset_seconds: i32) -> String {
    local(timestamp, offset_seconds).map_or_else(String::new, |_| {
        dates::format(Style::MEDIUM_DATE, timestamp + i64::from(offset_seconds))
    })
}

/// The name of the first sender in a `Name <address>, ...` list (the address if it has no
/// name), for the message list.
pub(crate) fn sender_name(from: &str) -> String {
    let first = first_address(from.trim());
    if let Some(quoted) = first.strip_prefix('"') {
        return quoted.split('"').next().unwrap_or_default().to_owned();
    }
    match first.split_once(" <") {
        Some((name, _)) => name.trim().to_owned(),
        None => first.trim_matches(['<', '>']).to_owned(),
    }
}

/// The recipients of a `Name <address>, ...` list as the list of the Sent folder shows them:
/// the first one's name (else address) and how many more, e.g. `Ann +2`.
pub(crate) fn recipients_label(to: &str) -> String {
    let first = sender_name(to);
    match address_count(to) {
        0 | 1 => first,
        count => format!("{first} +{}", count - 1),
    }
}

/// How many addresses a `Name <address>, ...` list has; commas in quoted names and inside the
/// angle brackets do not count.
pub(crate) fn address_count(list: &str) -> usize {
    let (mut count, mut entry, mut quoted, mut bracketed) = (0, false, false, false);
    for character in list.chars() {
        match character {
            '"' if !bracketed => quoted = !quoted,
            '<' if !quoted => bracketed = true,
            '>' if !quoted => bracketed = false,
            ',' if !quoted && !bracketed => {
                count += usize::from(entry);
                entry = false;
                continue;
            }
            _ => {}
        }
        entry |= !character.is_whitespace();
    }
    count + usize::from(entry)
}

/// The address of the first sender in a `Name <address>, ...` list; None if it is only an
/// address (then [`sender_name`] already shows it).
pub(crate) fn sender_address(from: &str) -> Option<String> {
    let first = first_address(from.trim());
    let start = first.rfind('<')?;
    let address = first[start + 1..].trim_end_matches('>').trim();
    (!address.is_empty() && first[..start].trim() != "").then(|| address.to_owned())
}

/// Up to two initials for an avatar: of the first and the last word, e.g. `MO` for
/// `Mara Olsen`; the first letter of an address.
pub(crate) fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|character: char| character.is_whitespace() || character == '@' || character == '.')
        .filter(|word| word.chars().next().is_some_and(char::is_alphanumeric))
        .collect();
    let first_letter = |word: &&str| word.chars().next();
    let letters: String = match (words.first(), words.last()) {
        _ if name.contains('@') => words.first().and_then(first_letter).into_iter().collect(),
        (Some(first), Some(last)) if words.len() > 1 => first_letter(first)
            .into_iter()
            .chain(first_letter(last))
            .collect(),
        (Some(first), _) => first_letter(first).into_iter().collect(),
        _ => String::new(),
    };
    letters.to_uppercase()
}

/// Number of avatar colours in the stylesheet (`.avatar.tone-N`).
const AVATAR_TONES: u32 = 8;

/// A stable avatar colour for a name, so a person keeps theirs.
pub(crate) fn avatar_tone(name: &str) -> u32 {
    name.bytes().fold(0u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u32::from(byte))
    }) % AVATAR_TONES
}

/// The first entry of a comma-separated address list; quoted names may contain commas.
fn first_address(list: &str) -> &str {
    let search_from = list.strip_prefix('"').map_or(0, |quoted| {
        quoted.find('"').map_or(list.len(), |end| end + 2)
    });
    match list[search_from..].find(", ") {
        Some(comma) => &list[..search_from + comma],
        None => list,
    }
}

/// A size such as `12.3 kB`.
pub(crate) fn size(bytes: usize) -> String {
    let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
    bytesize::ByteSize::b(bytes).display().si().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_come_in_groups_of_four() {
        assert_eq!(fingerprint("01B77AC750683"), "01B7 7AC7 5068 3");
    }

    #[test]
    fn days_of_keys_are_local() {
        assert_eq!(day_at(NOON, 0), "8 Dec 2026");
        assert_eq!(day_at(NOON + 11 * 3600, HOUR), "9 Dec 2026");
    }

    /// Tue, 8 Dec 2026 12:00:00 UTC.
    const NOON: i64 = 1_796_731_200;
    const HOUR: i32 = 3600;

    #[test]
    fn list_dates_get_shorter_the_more_recent() {
        assert_eq!(list_style(NOON - 3600, NOON, HOUR), Some(Style::TIME));
        assert_eq!(
            list_style(NOON - 86_400 * 3, NOON, 0),
            Some(Style::DAY_MONTH)
        );
        assert_eq!(
            list_style(NOON - 86_400 * 400, NOON, 0),
            Some(Style::SHORT_DATE)
        );
        // Spelled out natively by the stand-in of `Intl`, close to en-GB.
        assert_eq!(list_date(NOON - 3600, NOON, HOUR), "12:00");
        assert_eq!(list_date(NOON - 86_400 * 3, NOON, 0), "5 Dec");
        assert_eq!(list_date(NOON - 86_400 * 400, NOON, 0), "03/11/2025");
    }

    #[test]
    fn list_dates_use_the_local_day() {
        // 23:30 UTC on the 7th is already the 8th at UTC+1.
        let late_evening = NOON - 12 * 3600 - 1800;
        assert_eq!(list_style(late_evening, NOON, HOUR), Some(Style::TIME));
        assert_eq!(list_date(late_evening, NOON, HOUR), "00:30");
        assert_eq!(list_style(late_evening, NOON, 0), Some(Style::DAY_MONTH));
        assert_eq!(list_date(late_evening, NOON, 0), "7 Dec");
        // The new year starts at local midnight too.
        let new_year = 1_798_761_600 - 1800;
        assert_eq!(
            list_style(new_year, new_year + 7200, HOUR),
            Some(Style::TIME)
        );
        assert_eq!(
            list_style(new_year, new_year + 7200, 0),
            Some(Style::SHORT_DATE)
        );
    }

    #[test]
    fn full_date_names_the_weekday() {
        assert_eq!(full_date(NOON, HOUR), "Tue 8 Dec 2026, 13:00");
    }

    #[test]
    fn sender_name_prefers_the_display_name() {
        assert_eq!(
            sender_name("Alice Example <alice@example.org>"),
            "Alice Example"
        );
        assert_eq!(sender_name("bob@example.org"), "bob@example.org");
        assert_eq!(sender_name("<bob@example.org>"), "bob@example.org");
        assert_eq!(
            sender_name("\"Doe, Jane\" <jane@example.org>, Bob <bob@example.org>"),
            "Doe, Jane"
        );
        assert_eq!(
            sender_name("Alice <alice@example.org>, Bob <bob@example.org>"),
            "Alice"
        );
        assert_eq!(
            sender_name("carol@example.org, dave@example.org"),
            "carol@example.org"
        );
    }

    #[test]
    fn recipients_show_the_first_and_how_many_more() {
        assert_eq!(recipients_label("Ann <ann@example.org>"), "Ann");
        assert_eq!(recipients_label("bob@example.org"), "bob@example.org");
        assert_eq!(
            recipients_label("\"Doe, Jane\" <jane@example.org>, Bob <bob@example.org>"),
            "Doe, Jane +1"
        );
        assert_eq!(
            recipients_label("a@example.org, b@example.org, c@example.org"),
            "a@example.org +2"
        );
        assert_eq!(address_count(""), 0);
        assert_eq!(address_count(" a@example.org, "), 1);
        assert_eq!(address_count("\"x, y\" <a@example.org>,b@example.org"), 2);
    }

    #[test]
    fn list_dates_of_this_year_show_day_and_month() {
        // 200 days before the 8th of December 2026.
        assert_eq!(
            list_style(NOON - 86_400 * 200, NOON, 0),
            Some(Style::DAY_MONTH)
        );
        assert_eq!(list_date(NOON - 86_400 * 200, NOON, 0), "22 May");
    }

    #[test]
    fn sender_address_needs_a_name_before_it() {
        assert_eq!(
            sender_address("Alice Example <alice@example.org>").as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(sender_address("bob@example.org"), None);
        assert_eq!(sender_address("<bob@example.org>"), None);
    }

    #[test]
    fn initials_take_the_first_and_last_word() {
        assert_eq!(initials("Mara Lindqvist"), "ML");
        assert_eq!(initials("Ada"), "A");
        assert_eq!(initials("Jean-Luc de la Vega"), "JV");
        assert_eq!(initials("bob@example.org"), "B");
        assert_eq!(initials("  "), "");
        assert_eq!(initials("élodie roux"), "ÉR");
    }

    #[test]
    fn avatar_tones_are_stable_and_in_range() {
        assert_eq!(avatar_tone("Mara"), avatar_tone("Mara"));
        assert!((0..AVATAR_TONES).contains(&avatar_tone("Tobias Okafor")));
    }

    #[test]
    fn sizes_use_decimal_units() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(12_300), "12.3 kB");
    }
}
