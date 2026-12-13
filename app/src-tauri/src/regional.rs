//! The operating system's regional format for dates and times, read once and handed to the UI
//! with [`AppInfo`](hermod_protocol::AppInfo). The web view's own default locale follows the
//! UI language, not the region: on macOS, English with the region Germany is `en-US` there,
//! while the user expects `en-DE` (day before month, 24-hour clock).
//!
//! - macOS: the `AppleLocale` user default (`en_DE`), and `AppleICUForce24HourTime` or
//!   `AppleICUForce12HourTime` for the clock, read with `defaults read -g`.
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

/// The language, script and region of a system locale name as a BCP 47 tag that
/// `Intl.DateTimeFormat` always takes: `en_DE` and `en_DE.UTF-8@euro` give `en-DE`,
/// `zh-Hans_CN` gives `zh-Hans-CN`, `de-DE_phoneb` gives `de-DE`. None for `C`, `POSIX` and
/// anything else without a two- or three-letter language.
pub(crate) fn language_tag(name: &str) -> Option<String> {
    let base = name.trim().split(['.', '@']).next().unwrap_or_default();
    let mut subtags = base.split(['-', '_']).peekable();
    let language = subtags.next()?;
    let letters = |subtag: &str, length: usize| {
        subtag.len() == length && subtag.bytes().all(|byte| byte.is_ascii_alphabetic())
    };
    if !(letters(language, 2) || letters(language, 3)) {
        return None;
    }
    let mut tag = language.to_ascii_lowercase();
    if let Some(script) = subtags.next_if(|subtag| letters(subtag, 4)) {
        let (first, rest) = script.split_at(1);
        tag.push('-');
        tag.push_str(&first.to_ascii_uppercase());
        tag.push_str(&rest.to_ascii_lowercase());
    }
    let is_region = |subtag: &&str| {
        letters(subtag, 2)
            || (subtag.len() == 3 && subtag.bytes().all(|byte| byte.is_ascii_digit()))
    };
    if let Some(region) = subtags.next_if(is_region) {
        tag.push('-');
        tag.push_str(&region.to_ascii_uppercase());
    }
    Some(tag)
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

/// Whether a boolean user default as `defaults read` prints it is set.
#[cfg_attr(
    not(any(target_os = "macos", test)),
    expect(dead_code, reason = "macOS only")
)]
fn macos_flag(printed: Option<&str>) -> bool {
    printed.is_some_and(|value| matches!(value.trim(), "1" | "true" | "YES"))
}

#[cfg(target_os = "macos")]
mod system {
    use hermod_protocol::HourCycle;
    use std::process::{Command, Stdio};

    pub(super) fn read() -> (Option<String>, Option<HourCycle>) {
        let hour_cycle = if super::macos_flag(global("AppleICUForce24HourTime").as_deref()) {
            Some(HourCycle::H23)
        } else if super::macos_flag(global("AppleICUForce12HourTime").as_deref()) {
            Some(HourCycle::H12)
        } else {
            None
        };
        (global("AppleLocale"), hour_cycle)
    }

    /// A value of the global user defaults domain; None if it is not set.
    fn global(key: &str) -> Option<String> {
        let output = Command::new("/usr/bin/defaults")
            .args(["read", "-g", key])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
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
            ("sr_RS@latin", Some("sr-RS")),
            ("en_DE@rg=gbzzzz", Some("en-DE")),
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
    fn windows_time_patterns_name_the_clock() {
        assert_eq!(windows_hour_cycle("HH:mm"), Some(HourCycle::H23));
        assert_eq!(windows_hour_cycle("H:mm"), Some(HourCycle::H23));
        assert_eq!(windows_hour_cycle("h:mm tt"), Some(HourCycle::H12));
        assert_eq!(windows_hour_cycle("'h'HH:mm"), Some(HourCycle::H23));
        assert_eq!(windows_hour_cycle("'Uhr' h:mm"), Some(HourCycle::H12));
        assert_eq!(windows_hour_cycle("mm"), None);
    }

    #[test]
    fn macos_flags_are_on_only_when_set() {
        assert!(macos_flag(Some("1\n")));
        assert!(!macos_flag(Some("0")));
        assert!(!macos_flag(None));
    }
}
