//! The operating system's regional format for dates and times, read once and handed to the UI
//! with [`AppInfo`](hermod_protocol::AppInfo). The web view's own default locale follows the
//! UI language, not the region: on macOS, English with the region Germany is `en-US` there,
//! while the user expects `en-DE` (day before month, 24-hour clock).
//!
//! - macOS: the `AppleLocale` user default (`en_DE`), and `AppleICUForce24HourTime` or
//!   `AppleICUForce12HourTime` for the clock, read in-process from `NSUserDefaults`.
//! - Windows: `LocaleName` and `sShortTime` of `HKCU\Control Panel\International`.
//! - Linux and others: `LC_ALL`, `LC_TIME` or `LANG`; the clock follows the locale.
//!
//! `HERMOD_LOCALE` (a language tag) replaces all of it, the clock too, for reproducible UI
//! tests and screenshots.

use hermod_protocol::{HourCycle, RegionalFormat};
use std::sync::OnceLock;

/// The environment variable that replaces the system's regional format.
const LOCALE_OVERRIDE: &str = "HERMOD_LOCALE";

/// The regional format, read from the system on the first call only.
pub(crate) fn regional_format() -> RegionalFormat {
    static FORMAT: OnceLock<RegionalFormat> = OnceLock::new();
    FORMAT.get_or_init(read).clone()
}

/// The IANA name of the system's time zone as the user set it: `WebKitGTK` may name another
/// zone with the same rules (`Arctic/Longyearbyen` for `Europe/Berlin`). None if `TZ` sets
/// another one for Hermod, which the web view follows, or the system does not tell.
pub(crate) fn time_zone() -> Option<String> {
    if std::env::var_os("TZ").is_some() {
        return None;
    }
    iana_time_zone::get_timezone().ok()
}

/// The clock of the regional format, for texts written outside the web view (notifications).
pub(crate) fn clock() -> HourCycle {
    clock_of(&regional_format())
}

/// The regions that write times with a 12-hour clock (Unicode CLDR, without the smallest).
const TWELVE_HOUR_REGIONS: [&str; 88] = [
    "AE", "AG", "AL", "AS", "AU", "BB", "BD", "BH", "BM", "BN", "BO", "BS", "BT", "CA", "CO", "CR",
    "CU", "CY", "DJ", "DM", "DO", "DZ", "EC", "EG", "ER", "ET", "FJ", "FM", "GD", "GH", "GM", "GR",
    "GT", "GU", "GY", "HK", "HN", "IN", "IQ", "JM", "JO", "KH", "KI", "KN", "KP", "KR", "KW", "KY",
    "LB", "LC", "LR", "LY", "MH", "MO", "MR", "MW", "MX", "MY", "NA", "NI", "NZ", "OM", "PA", "PE",
    "PG", "PH", "PK", "PR", "PS", "PY", "QA", "SA", "SB", "SD", "SG", "SL", "SO", "SV", "SY", "TN",
    "TO", "TT", "TW", "US", "VC", "VE", "WS", "YE",
];

/// The clock the user forced on the system, else the one of the locale's region (of English
/// without a region, the American one), as the web view picks it.
fn clock_of(format: &RegionalFormat) -> HourCycle {
    if let Some(cycle) = format.hour_cycle {
        return cycle;
    }
    let Some(tag) = format.locale.as_deref().and_then(Tag::parse) else {
        return HourCycle::H23;
    };
    let twelve = match (tag.language.as_str(), tag.region.as_deref()) {
        // French Canada writes `14 h 05`.
        ("fr", Some("CA")) => false,
        ("en", None) => true,
        (_, region) => region.is_some_and(|region| TWELVE_HOUR_REGIONS.contains(&region)),
    };
    if twelve {
        HourCycle::H12
    } else {
        HourCycle::H23
    }
}

fn read() -> RegionalFormat {
    if let Some(locale) = std::env::var(LOCALE_OVERRIDE)
        .ok()
        .as_deref()
        .and_then(language_tag)
    {
        return RegionalFormat {
            locale: Some(locale),
            hour_cycle: None,
        };
    }
    let (locale, hour_cycle) = system::read();
    RegionalFormat {
        locale: locale.as_deref().and_then(language_tag),
        hour_cycle,
    }
}

/// A system locale name as a BCP 47 tag that `Intl.DateTimeFormat` always takes: language,
/// script and region, and the calendar if one is chosen. `en_DE` and `en_DE.UTF-8@euro` give
/// `en-DE`, `zh-Hans_CN` gives `zh-Hans-CN`, `de-DE_phoneb` gives `de-DE`. The keywords after
/// `@` count: macOS' region override `en_US@rg=dezzzz` gives `en-DE`, `calendar=buddhist`
/// adds `-u-ca-buddhist`, glibc's `sr_RS@latin` gives `sr-Latn-RS`. None for `C`, `POSIX`
/// and anything else without a two- or three-letter language.
pub(crate) fn language_tag(name: &str) -> Option<String> {
    let name = name.trim();
    let (base, keywords) = name.split_once('@').unwrap_or((name, ""));
    let mut tag = Tag::parse(base.split('.').next().unwrap_or_default())?;
    for keyword in keywords.split([';', ',']) {
        tag.apply(keyword.trim());
    }
    Some(tag.text())
}

/// The parts of a language tag Hermod passes on.
struct Tag {
    language: String,
    script: Option<String>,
    region: Option<String>,
    calendar: Option<&'static str>,
}

fn letters(subtag: &str, length: usize) -> bool {
    subtag.len() == length && subtag.bytes().all(|byte| byte.is_ascii_alphabetic())
}

fn is_region(subtag: &str) -> bool {
    letters(subtag, 2) || (subtag.len() == 3 && subtag.bytes().all(|byte| byte.is_ascii_digit()))
}

impl Tag {
    /// `language[-Script][-REGION]`, separated by `-` or `_`; whatever follows is left out.
    fn parse(base: &str) -> Option<Self> {
        let mut subtags = base.split(['-', '_']).peekable();
        let language = subtags.next()?;
        if !(letters(language, 2) || letters(language, 3)) {
            return None;
        }
        let script = subtags.next_if(|subtag| letters(subtag, 4)).map(title_case);
        let region = subtags
            .next_if(|subtag| is_region(subtag))
            .map(str::to_ascii_uppercase);
        Some(Self {
            language: language.to_ascii_lowercase(),
            script,
            region,
            calendar: None,
        })
    }

    /// Applies one keyword after `@`: `rg=dezzzz`, `calendar=gregorian` (macOS, ICU) or a
    /// glibc modifier such as `latin`. Unknown ones are left out.
    fn apply(&mut self, keyword: &str) {
        match keyword.split_once('=') {
            Some((key, value)) => match key.trim().to_ascii_lowercase().as_str() {
                "rg" => self.region = override_region(value.trim()).or(self.region.take()),
                "calendar" | "ca" => self.calendar = calendar(value.trim()),
                _ => {}
            },
            None => self.script = self.script.take().or_else(|| modifier_script(keyword)),
        }
    }

    fn text(&self) -> String {
        let mut text = self.language.clone();
        for subtag in [&self.script, &self.region].into_iter().flatten() {
            text.push('-');
            text.push_str(subtag);
        }
        if let Some(calendar) = self.calendar {
            text.push_str("-u-ca-");
            text.push_str(calendar);
        }
        text
    }
}

fn title_case(subtag: &str) -> String {
    let (first, rest) = subtag.split_at(1);
    format!(
        "{}{}",
        first.to_ascii_uppercase(),
        rest.to_ascii_lowercase()
    )
}

/// The region of an ICU region override, `dezzzz` (a region and `zzzz`).
fn override_region(value: &str) -> Option<String> {
    let (region, rest) = value.split_at_checked(2)?;
    (letters(region, 2) && rest.eq_ignore_ascii_case("zzzz")).then(|| region.to_ascii_uppercase())
}

/// The BCP 47 name of an ICU calendar keyword; None for unknown ones.
fn calendar(value: &str) -> Option<&'static str> {
    const CALENDARS: [&str; 18] = [
        "buddhist",
        "chinese",
        "coptic",
        "dangi",
        "ethioaa",
        "ethiopic",
        "gregory",
        "hebrew",
        "indian",
        "islamic",
        "islamic-civil",
        "islamic-rgsa",
        "islamic-tbla",
        "islamic-umalqura",
        "iso8601",
        "japanese",
        "persian",
        "roc",
    ];
    let value = value.to_ascii_lowercase();
    let value = match value.as_str() {
        "gregorian" => "gregory",
        "ethiopic-amete-alem" => "ethioaa",
        other => other,
    };
    CALENDARS.into_iter().find(|known| *known == value)
}

/// The script a glibc locale modifier names, e.g. `sr_RS@latin`.
fn modifier_script(modifier: &str) -> Option<String> {
    match modifier.to_ascii_lowercase().as_str() {
        "latin" => Some("Latn".to_owned()),
        "cyrillic" => Some("Cyrl".to_owned()),
        _ => None,
    }
}

/// The clock of a Windows time pattern such as `HH:mm` or `h:mm tt`: `H` is the 24-hour,
/// `h` the 12-hour clock; text in single quotes is literal.
#[cfg_attr(not(any(windows, test)), expect(dead_code, reason = "Windows only"))]
fn windows_hour_cycle(pattern: &str) -> Option<HourCycle> {
    let fields: String = pattern.split('\'').step_by(2).collect();
    if fields.contains('H') {
        Some(HourCycle::H23)
    } else if fields.contains('h') {
        Some(HourCycle::H12)
    } else {
        None
    }
}

/// The clock of the macOS user defaults `AppleICUForce24HourTime` and
/// `AppleICUForce12HourTime` (as their text, None if not set). The 24-hour switch, once used,
/// stays set: on is the 24-hour clock, off the 12-hour one. Neither set follows the locale.
#[cfg_attr(
    not(any(target_os = "macos", test)),
    expect(dead_code, reason = "macOS only")
)]
fn macos_hour_cycle(force_24: Option<&str>, force_12: Option<&str>) -> Option<HourCycle> {
    let on = |value: &str| matches!(value.trim(), "1" | "true" | "YES");
    match (force_24, force_12) {
        (Some(value), _) if on(value) => Some(HourCycle::H23),
        (Some(_), _) => Some(HourCycle::H12),
        (None, Some(value)) if on(value) => Some(HourCycle::H12),
        (None, _) => None,
    }
}

#[cfg(target_os = "macos")]
mod system {
    use hermod_protocol::HourCycle;
    use objc2_foundation::{NSString, NSUserDefaults};

    /// Read in-process: the global domain is in the app's search list of user defaults. A
    /// boolean comes back as `1` or `0`; a value that is not set as None.
    pub(super) fn read() -> (Option<String>, Option<HourCycle>) {
        let defaults = NSUserDefaults::standardUserDefaults();
        let value = |key: &str| {
            defaults
                .stringForKey(&NSString::from_str(key))
                .map(|value| value.to_string())
        };
        let hour_cycle = super::macos_hour_cycle(
            value("AppleICUForce24HourTime").as_deref(),
            value("AppleICUForce12HourTime").as_deref(),
        );
        (value("AppleLocale"), hour_cycle)
    }
}

#[cfg(windows)]
mod system {
    use hermod_protocol::HourCycle;
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    pub(super) fn read() -> (Option<String>, Option<HourCycle>) {
        let Ok(international) =
            RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Control Panel\International")
        else {
            return (None, None);
        };
        let value = |name: &str| international.get_value::<String, _>(name).ok();
        let hour_cycle = value("sShortTime")
            .as_deref()
            .and_then(super::windows_hour_cycle);
        (value("LocaleName"), hour_cycle)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod system {
    use hermod_protocol::HourCycle;

    /// The locale of dates and times as the C library picks it; the clock follows it.
    pub(super) fn read() -> (Option<String>, Option<HourCycle>) {
        let locale = ["LC_ALL", "LC_TIME", "LANG"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
        (locale, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_locale_names_become_language_tags() {
        for (name, tag) in [
            ("en_DE", Some("en-DE")),
            ("en-DE", Some("en-DE")),
            ("de_DE.UTF-8", Some("de-DE")),
            ("sr_RS@latin", Some("sr-Latn-RS")),
            ("uz_UZ@cyrillic", Some("uz-Cyrl-UZ")),
            ("zh-Hans_CN@latin", Some("zh-Hans-CN")),
            ("de_DE.UTF-8@euro", Some("de-DE")),
            ("en_DE@rg=gbzzzz", Some("en-GB")),
            ("en_US@rg=dezzzz", Some("en-DE")),
            ("en@rg=DEZZZZ", Some("en-DE")),
            ("en_US@rg=de", Some("en-US")),
            ("en_US@rg=1234zz", Some("en-US")),
            ("de_DE@calendar=gregorian", Some("de-DE-u-ca-gregory")),
            (
                "en_US@rg=dezzzz;calendar=buddhist",
                Some("en-DE-u-ca-buddhist"),
            ),
            (
                "ar_SA@calendar=islamic-umalqura",
                Some("ar-SA-u-ca-islamic-umalqura"),
            ),
            (
                "am_ET@calendar=ethiopic-amete-alem",
                Some("am-ET-u-ca-ethioaa"),
            ),
            ("en_US@calendar=bogus", Some("en-US")),
            ("en_US@calendar=-u-x", Some("en-US")),
            ("zh-Hans_CN", Some("zh-Hans-CN")),
            ("ZH-hans-cn", Some("zh-Hans-CN")),
            ("de-DE_phoneb", Some("de-DE")),
            ("es-419", Some("es-419")),
            ("fil", Some("fil")),
            ("en_US_POSIX", Some("en-US")),
            ("C", None),
            ("C.UTF-8", None),
            ("POSIX", None),
            ("", None),
            ("e1_DE", None),
            ("en;DE", None),
        ] {
            assert_eq!(language_tag(name).as_deref(), tag, "{name}");
        }
    }

    #[test]
    fn the_clock_follows_the_forced_one_then_the_region() {
        let clock = |locale: Option<&str>, hour_cycle| {
            clock_of(&RegionalFormat {
                locale: locale.map(str::to_owned),
                hour_cycle,
            })
        };
        for (locale, expected) in [
            (Some("en-US"), HourCycle::H12),
            (Some("zh-Hant-TW"), HourCycle::H12),
            (Some("ar-EG-u-ca-gregory"), HourCycle::H12),
            (Some("en"), HourCycle::H12),
            (Some("en-CA"), HourCycle::H12),
            (Some("fr-CA"), HourCycle::H23),
            (Some("en-DE"), HourCycle::H23),
            (Some("en-GB"), HourCycle::H23),
            (Some("de"), HourCycle::H23),
            (None, HourCycle::H23),
        ] {
            assert_eq!(clock(locale, None), expected, "{locale:?}");
        }
        assert_eq!(clock(Some("en-US"), Some(HourCycle::H23)), HourCycle::H23);
        assert_eq!(clock(Some("de-DE"), Some(HourCycle::H12)), HourCycle::H12);
    }

    #[test]
    fn windows_time_patterns_name_the_clock() {
        assert_eq!(windows_hour_cycle("HH:mm"), Some(HourCycle::H23));
        assert_eq!(windows_hour_cycle("H:mm"), Some(HourCycle::H23));
        assert_eq!(windows_hour_cycle("h:mm tt"), Some(HourCycle::H12));
        assert_eq!(windows_hour_cycle("'h'HH:mm"), Some(HourCycle::H23));
        assert_eq!(windows_hour_cycle("'Uhr' h:mm"), Some(HourCycle::H12));
        assert_eq!(windows_hour_cycle("mm"), None);
    }

    #[test]
    fn the_macos_24_hour_switch_counts_on_and_off() {
        assert_eq!(macos_hour_cycle(Some("1"), None), Some(HourCycle::H23));
        assert_eq!(
            macos_hour_cycle(Some("YES\n"), Some("1")),
            Some(HourCycle::H23)
        );
        assert_eq!(macos_hour_cycle(Some("0"), None), Some(HourCycle::H12));
        assert_eq!(macos_hour_cycle(None, Some("1")), Some(HourCycle::H12));
        assert_eq!(macos_hour_cycle(None, Some("0")), None);
        assert_eq!(macos_hour_cycle(None, None), None);
    }
}
