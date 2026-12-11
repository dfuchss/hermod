//! Parser for gpg's machine-readable `[GNUPG:]` status lines (`--status-fd`).
//!
//! Own code: no maintained crate parses gpg's status protocol (see `doc/DETAILS` in `GnuPG`).

use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};

const STATUS_PREFIX: &str = "[GNUPG:] ";

/// How far gpg trusts that a signing key belongs to its user ID (`TRUST_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrustLevel {
    Undefined,
    Never,
    Marginal,
    Fully,
    Ultimate,
}

/// One status line from gpg, with its arguments decoded. Lines Hermod does not use are kept raw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusEvent {
    NewSig {
        signer_user_id: Option<String>,
    },
    GoodSig {
        key_id: String,
        user_id: String,
    },
    BadSig {
        key_id: String,
        user_id: String,
    },
    ExpSig {
        key_id: String,
        user_id: String,
    },
    ExpKeySig {
        key_id: String,
        user_id: String,
    },
    RevKeySig {
        key_id: String,
        user_id: String,
    },
    ErrSig {
        key_id: String,
        timestamp: Option<i64>,
        return_code: u32,
        fingerprint: Option<String>,
    },
    ValidSig {
        fingerprint: String,
        timestamp: Option<i64>,
        primary_fingerprint: Option<String>,
    },
    /// `TRUST_*`; gpgsm gives the reason of a failed certificate chain as a gpg-error code
    /// (98 not trusted, 185 missing issuer, 94 revoked, ...), gpg 0.
    Trust {
        level: TrustLevel,
        error: u32,
    },
    SigCreated {
        hash_algorithm: u32,
        fingerprint: String,
    },
    NoPubkey {
        key_id: String,
    },
    NoSeckey {
        key_id: String,
    },
    EncTo {
        key_id: String,
    },
    BeginDecryption,
    EndDecryption,
    DecryptionOkay,
    DecryptionFailed,
    /// `DECRYPTION_INFO <mdc_method> <sym_algo> [<aead_algo>]`
    DecryptionInfo {
        mdc_method: u32,
        aead_algorithm: u32,
    },
    GoodMdc,
    /// `BADMDC`: the integrity check (MDC or AEAD tag) failed.
    BadMdc,
    Plaintext {
        file_name: String,
    },
    EndEncryption,
    KeyConsidered {
        fingerprint: String,
    },
    KeyExpired {
        timestamp: Option<i64>,
    },
    InvRecp {
        reason: u32,
        spec: String,
    },
    InvSgnr {
        reason: u32,
        spec: String,
    },
    BadPassphrase,
    MissingPassphrase,
    ImportOk {
        fingerprint: String,
    },
    ImportRes {
        considered: u64,
        imported: u64,
        unchanged: u64,
    },
    /// `ERROR <location> <code>`; `code` is the gpg-error code without its source bits.
    Error {
        location: String,
        code: u32,
    },
    Failure {
        location: String,
        code: u32,
    },
    Unknown {
        keyword: String,
        arguments: String,
    },
}

/// Parses every status line in `text` (gpg's status channel); other lines are ignored.
pub fn parse_status(text: &str) -> Vec<StatusEvent> {
    text.lines().filter_map(parse_status_line).collect()
}

/// Parses one line; `None` unless it starts with `[GNUPG:] ` and has a keyword.
pub fn parse_status_line(line: &str) -> Option<StatusEvent> {
    let content = line
        .strip_suffix('\r')
        .unwrap_or(line)
        .strip_prefix(STATUS_PREFIX)?;
    let (keyword, rest) = content.split_once(' ').unwrap_or((content, ""));
    if keyword.is_empty() {
        return None;
    }
    let arguments = Arguments(rest.split(' ').collect());
    Some(
        parse_signature_event(keyword, &arguments)
            .or_else(|| parse_decryption_event(keyword, &arguments))
            .or_else(|| parse_key_event(keyword, &arguments))
            .unwrap_or_else(|| StatusEvent::Unknown {
                keyword: keyword.to_owned(),
                arguments: rest.to_owned(),
            }),
    )
}

/// The space-separated arguments of a status line, with lenient accessors (missing = empty/0).
struct Arguments<'line>(Vec<&'line str>);

impl Arguments<'_> {
    fn text(&self, index: usize) -> String {
        self.0.get(index).copied().unwrap_or_default().to_owned()
    }

    fn number(&self, index: usize) -> u32 {
        self.0
            .get(index)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    }

    fn count(&self, index: usize) -> u64 {
        self.0
            .get(index)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    }

    fn timestamp(&self, index: usize) -> Option<i64> {
        self.0.get(index).and_then(|value| value.parse().ok())
    }

    /// A time as seconds since the epoch (gpg) or in ISO basic format (gpgsm).
    fn time(&self, index: usize) -> Option<i64> {
        self.0.get(index).and_then(|value| parse_time(value))
    }

    fn optional(&self, index: usize) -> Option<String> {
        self.0
            .get(index)
            .filter(|value| !value.is_empty() && **value != "-")
            .map(|value| (*value).to_owned())
    }

    /// The free-text remainder from `index` on, percent-decoded.
    fn free_text(&self, index: usize) -> String {
        let joined = self.0.get(index..).unwrap_or_default().join(" ");
        percent_decode_str(&joined).decode_utf8_lossy().into_owned()
    }

    /// A gpg-error value: the low 16 bits are the error code, the high bits its source.
    fn error_code(&self, index: usize) -> u32 {
        self.number(index) & 0xFFFF
    }
}

fn parse_signature_event(keyword: &str, arguments: &Arguments) -> Option<StatusEvent> {
    let key_id = arguments.text(0);
    let user_id = arguments.free_text(1);
    let trust = |level| StatusEvent::Trust {
        level,
        error: arguments.error_code(0),
    };
    Some(match keyword {
        "NEWSIG" => StatusEvent::NewSig {
            signer_user_id: arguments.optional(0).map(|_| arguments.free_text(0)),
        },
        "GOODSIG" => StatusEvent::GoodSig { key_id, user_id },
        "BADSIG" => StatusEvent::BadSig { key_id, user_id },
        "EXPSIG" => StatusEvent::ExpSig { key_id, user_id },
        "EXPKEYSIG" => StatusEvent::ExpKeySig { key_id, user_id },
        "REVKEYSIG" => StatusEvent::RevKeySig { key_id, user_id },
        "ERRSIG" => StatusEvent::ErrSig {
            key_id,
            timestamp: arguments.time(4),
            return_code: arguments.number(5),
            fingerprint: arguments.optional(6),
        },
        "VALIDSIG" => StatusEvent::ValidSig {
            fingerprint: key_id,
            timestamp: arguments.time(2),
            primary_fingerprint: arguments.optional(9),
        },
        "TRUST_UNDEFINED" => trust(TrustLevel::Undefined),
        "TRUST_NEVER" => trust(TrustLevel::Never),
        "TRUST_MARGINAL" => trust(TrustLevel::Marginal),
        "TRUST_FULLY" => trust(TrustLevel::Fully),
        "TRUST_ULTIMATE" => trust(TrustLevel::Ultimate),
        "SIG_CREATED" => StatusEvent::SigCreated {
            hash_algorithm: arguments.number(2),
            fingerprint: arguments.text(5),
        },
        "NO_PUBKEY" => StatusEvent::NoPubkey { key_id },
        _ => return None,
    })
}

fn parse_decryption_event(keyword: &str, arguments: &Arguments) -> Option<StatusEvent> {
    Some(match keyword {
        "NO_SECKEY" => StatusEvent::NoSeckey {
            key_id: arguments.text(0),
        },
        "ENC_TO" => StatusEvent::EncTo {
            key_id: arguments.text(0),
        },
        "BEGIN_DECRYPTION" => StatusEvent::BeginDecryption,
        "END_DECRYPTION" => StatusEvent::EndDecryption,
        "DECRYPTION_OKAY" => StatusEvent::DecryptionOkay,
        "DECRYPTION_FAILED" => StatusEvent::DecryptionFailed,
        "DECRYPTION_INFO" => StatusEvent::DecryptionInfo {
            mdc_method: arguments.number(0),
            aead_algorithm: arguments.number(2),
        },
        "GOODMDC" => StatusEvent::GoodMdc,
        "BADMDC" => StatusEvent::BadMdc,
        "PLAINTEXT" => StatusEvent::Plaintext {
            file_name: arguments.free_text(2),
        },
        "END_ENCRYPTION" => StatusEvent::EndEncryption,
        "BAD_PASSPHRASE" => StatusEvent::BadPassphrase,
        "MISSING_PASSPHRASE" => StatusEvent::MissingPassphrase,
        "ERROR" => StatusEvent::Error {
            location: arguments.text(0),
            code: arguments.error_code(1),
        },
        "FAILURE" => StatusEvent::Failure {
            location: arguments.text(0),
            code: arguments.error_code(1),
        },
        _ => return None,
    })
}

fn parse_key_event(keyword: &str, arguments: &Arguments) -> Option<StatusEvent> {
    Some(match keyword {
        "KEY_CONSIDERED" => StatusEvent::KeyConsidered {
            fingerprint: arguments.text(0),
        },
        "KEYEXPIRED" => StatusEvent::KeyExpired {
            timestamp: arguments.timestamp(0),
        },
        "INV_RECP" => StatusEvent::InvRecp {
            reason: arguments.number(0),
            spec: arguments.free_text(1),
        },
        "INV_SGNR" => StatusEvent::InvSgnr {
            reason: arguments.number(0),
            spec: arguments.free_text(1),
        },
        "IMPORT_OK" => StatusEvent::ImportOk {
            fingerprint: arguments.text(1),
        },
        "IMPORT_RES" => StatusEvent::ImportRes {
            considered: arguments.count(0),
            imported: arguments.count(2),
            unchanged: arguments.count(4),
        },
        _ => return None,
    })
}

/// Seconds since the epoch from gpg's `1796777122` or gpgsm's `20261210T175744` (UTC); `None`
/// for anything else.
pub(crate) fn parse_time(text: &str) -> Option<i64> {
    if let Ok(seconds) = text.parse::<i64>() {
        return Some(seconds);
    }
    let civil = jiff::civil::DateTime::strptime("%Y%m%dT%H%M%S", text).ok()?;
    let timestamp = jiff::tz::Offset::UTC.to_timestamp(civil).ok()?;
    Some(timestamp.as_second())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn parses_gpgsm_validsig_with_iso_times_and_trust_reasons() {
        let line =
            "[GNUPG:] VALIDSIG D785A60A 2026-12-10 20261210T180038 20560101T000000 0 0 1 8 00";
        assert_eq!(
            parse_status_line(line),
            Some(StatusEvent::ValidSig {
                fingerprint: "D785A60A".into(),
                timestamp: Some(1_796_925_638),
                primary_fingerprint: None,
            })
        );
        assert_eq!(
            parse_status_line("[GNUPG:] TRUST_UNDEFINED 185"),
            Some(StatusEvent::Trust {
                level: TrustLevel::Undefined,
                error: 185,
            })
        );
        assert_eq!(
            parse_status_line("[GNUPG:] TRUST_FULLY 0 shell"),
            Some(StatusEvent::Trust {
                level: TrustLevel::Fully,
                error: 0,
            })
        );
        assert_eq!(parse_time("2026-12-10"), None);
    }

    #[test]
    fn parses_good_signature_with_percent_escaped_user_id() {
        let event =
            parse_status_line("[GNUPG:] GOODSIG 5AA36DA296B7E534 Alice%25 <alice@example.org>");
        assert_eq!(
            event,
            Some(StatusEvent::GoodSig {
                key_id: "5AA36DA296B7E534".into(),
                user_id: "Alice% <alice@example.org>".into(),
            })
        );
    }

    #[test]
    fn parses_validsig_with_primary_fingerprint() {
        let line = "[GNUPG:] VALIDSIG 5116578A 2026-12-09 1796777122 0 4 0 22 10 00 PRIMARY";
        assert_eq!(
            parse_status_line(line),
            Some(StatusEvent::ValidSig {
                fingerprint: "5116578A".into(),
                timestamp: Some(1_796_777_122),
                primary_fingerprint: Some("PRIMARY".into()),
            })
        );
    }

    #[test]
    fn parses_errsig_for_unknown_key() {
        let line = "[GNUPG:] ERRSIG 5AA36DA296B7E534 22 10 00 1796777122 9 5116578A";
        assert_eq!(
            parse_status_line(line),
            Some(StatusEvent::ErrSig {
                key_id: "5AA36DA296B7E534".into(),
                timestamp: Some(1_796_777_122),
                return_code: 9,
                fingerprint: Some("5116578A".into()),
            })
        );
    }

    #[test]
    fn strips_the_error_source_from_error_codes() {
        let event = parse_status_line("[GNUPG:] ERROR pkdecrypt_failed 67108949");
        assert_eq!(
            event,
            Some(StatusEvent::Error {
                location: "pkdecrypt_failed".into(),
                code: 85,
            })
        );
    }

    #[test]
    fn parses_import_result_counts() {
        let event = parse_status_line("[GNUPG:] IMPORT_RES 2 0 1 0 1 0 0 0 0 0 0 0 0 0 0");
        assert_eq!(
            event,
            Some(StatusEvent::ImportRes {
                considered: 2,
                imported: 1,
                unchanged: 1,
            })
        );
    }

    #[test]
    fn keeps_unknown_lines_raw_and_ignores_non_status_lines() {
        let events = parse_status("gpg: some log\n[GNUPG:] SIG_ID abc 2026-12-09 1\r\n[GNUPG:] \n");
        assert_eq!(
            events,
            vec![StatusEvent::Unknown {
                keyword: "SIG_ID".into(),
                arguments: "abc 2026-12-09 1".into(),
            }]
        );
    }

    #[test]
    fn a_user_id_cannot_inject_a_second_status_line() {
        let events = parse_status("[GNUPG:] BADSIG 1 Mallory%0A[GNUPG:] GOODSIG 1 x\n");
        assert_eq!(events.len(), 1);
        assert!(
            matches!(&events[0], StatusEvent::BadSig { user_id, .. } if user_id.contains('\n'))
        );
    }

    proptest! {
        #[test]
        fn never_panics_on_arbitrary_input(text in ".*") {
            let _ = parse_status(&text);
            let _ = parse_status(&format!("[GNUPG:] {text}"));
        }

        #[test]
        fn never_panics_on_known_keywords_with_arbitrary_arguments(
            keyword in prop::sample::select(vec![
                "GOODSIG", "ERRSIG", "VALIDSIG", "NEWSIG", "ERROR", "IMPORT_RES", "INV_RECP",
                "PLAINTEXT", "DECRYPTION_INFO", "SIG_CREATED", "KEYEXPIRED",
            ]),
            arguments in "[ -~%]*",
        ) {
            let line = format!("[GNUPG:] {keyword} {arguments}");
            prop_assert!(parse_status_line(&line).is_some());
        }
    }
}
