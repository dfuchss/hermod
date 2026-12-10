//! Display texts of dates, addresses and sizes. Everything except [`local_offset_seconds`] and
//! [`now_seconds`] is pure.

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
pub(crate) fn local_offset_seconds(timestamp: i64) -> i32 {
    #[expect(clippy::cast_precision_loss, reason = "Unix milliseconds fit an f64")]
    let date = js_sys::Date::new(&(timestamp as f64 * 1000.0).into());
    // Minutes *west* of UTC, at most a day.
    #[expect(clippy::cast_possible_truncation, reason = "at most 1440 minutes")]
    let minutes_west = date.get_timezone_offset() as i32;
    -minutes_west * 60
}

fn local(timestamp: i64, offset_seconds: i32) -> Option<ZonedDateTime> {
    let offset = Offset::from_seconds(offset_seconds).ok()?;
    let instant = Timestamp::from_second(timestamp).ok()?;
    Some(instant.to_zoned_datetime(TimeZone::fixed(offset)))
}

/// A date in the message list: the time today, day and month this year, else the full date.
pub(crate) fn list_date(timestamp: i64, now: i64, offset_seconds: i32) -> String {
    let (Some(date), Some(today)) = (local(timestamp, offset_seconds), local(now, offset_seconds))
    else {
        return String::new();
    };
    let pattern = if date.date() == today.date() {
        "%H:%M"
    } else if date.year() == today.year() {
        "%-d %b"
    } else {
        "%Y-%m-%d"
    };
    date.strftime(pattern).to_string()
}

/// A date in the reader, e.g. `Tue, 8 Dec 2026 14:05`.
pub(crate) fn full_date(timestamp: i64, offset_seconds: i32) -> String {
    local(timestamp, offset_seconds).map_or_else(String::new, |date| {
        date.strftime("%a, %-d %b %Y %H:%M").to_string()
    })
}

/// The name of the first sender in a `Name <address>, ...` list (the address if it has no
/// name), for the message list.
/// A fingerprint in groups of four, e.g. `ABCD 1234 …`, as gpg shows it.
pub(crate) fn fingerprint(fingerprint: &str) -> String {
    let characters: Vec<char> = fingerprint.chars().collect();
    characters
        .chunks(4)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A day as `2026-12-09`, for key creation dates.
pub(crate) fn day(timestamp: i64) -> String {
    Timestamp::from_second(timestamp).map_or_else(
        |_| String::new(),
        |date| date.strftime("%Y-%m-%d").to_string(),
    )
}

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
        assert_eq!(day(1_796_731_200), "2026-12-08");
    }

    /// Tue, 8 Dec 2026 12:00:00 UTC.
    const NOON: i64 = 1_796_731_200;
    const HOUR: i32 = 3600;

    #[test]
    fn list_dates_get_shorter_the_more_recent() {
        assert_eq!(list_date(NOON - 3600, NOON, HOUR), "12:00");
        assert_eq!(list_date(NOON - 86_400 * 3, NOON, 0), "5 Dec");
        assert_eq!(list_date(NOON - 86_400 * 400, NOON, 0), "2025-11-03");
    }

    #[test]
    fn list_dates_use_the_local_day() {
        // 23:30 UTC on the 7th is already the 8th at UTC+1.
        let late_evening = NOON - 12 * 3600 - 1800;
        assert_eq!(list_date(late_evening, NOON, HOUR), "00:30");
        assert_eq!(list_date(late_evening, NOON, 0), "7 Dec");
    }

    #[test]
    fn full_date_names_the_weekday() {
        assert_eq!(full_date(NOON, HOUR), "Tue, 8 Dec 2026 13:00");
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
