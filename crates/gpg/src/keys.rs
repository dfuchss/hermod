//! Keys as gpg lists them (`--with-colons`), and the parser for that listing.
//!
//! Own code: no maintained crate parses gpg's colon listing format (see `doc/DETAILS` in `GnuPG`).

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::GpgError;

/// A full `OpenPGP` fingerprint (40 hex digits for v4, 64 for v5/v6), uppercase.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Fingerprint(String);

impl Fingerprint {
    pub fn parse(text: &str) -> Result<Self, GpgError> {
        let is_hex = text.chars().all(|character| character.is_ascii_hexdigit());
        if is_hex && matches!(text.len(), 40 | 64) {
            Ok(Self(text.to_ascii_uppercase()))
        } else {
            Err(GpgError::InvalidFingerprint(text.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for Fingerprint {
    type Error = GpgError;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl From<Fingerprint> for String {
    fn from(fingerprint: Fingerprint) -> Self {
        fingerprint.0
    }
}

/// gpg's computed validity of a key or user ID (field 2 of the colon listing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Validity {
    Unknown,
    Invalid,
    Disabled,
    Revoked,
    Expired,
    Undefined,
    Never,
    Marginal,
    Full,
    Ultimate,
}

impl Validity {
    fn from_field(field: &str) -> Self {
        match field {
            "i" => Self::Invalid,
            "d" => Self::Disabled,
            "r" => Self::Revoked,
            "e" => Self::Expired,
            "q" => Self::Undefined,
            "n" => Self::Never,
            "m" => Self::Marginal,
            "f" => Self::Full,
            "u" => Self::Ultimate,
            _ => Self::Unknown,
        }
    }

    /// The key or user ID must not be used at all.
    pub fn is_unusable(self) -> bool {
        matches!(
            self,
            Self::Invalid | Self::Disabled | Self::Revoked | Self::Expired | Self::Never
        )
    }

    /// Verified: gpg fully trusts that the key belongs to the user ID.
    pub fn is_verified(self) -> bool {
        matches!(self, Self::Full | Self::Ultimate)
    }
}

/// A user ID with an email address (Hermod ignores user IDs without one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserId {
    /// The complete user ID, e.g. `Alice <alice@example.org>`.
    pub text: String,
    pub email: String,
    pub validity: Validity,
}

/// A subkey of a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subkey {
    pub fingerprint: String,
    pub key_id: String,
    pub keygrip: Option<String>,
    pub validity: Validity,
    pub can_encrypt: bool,
    pub can_sign: bool,
    pub created: Option<i64>,
    pub expires: Option<i64>,
}

/// What a key or subkey itself can be used for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub sign: bool,
    pub encrypt: bool,
}

/// A key from a gpg listing. Times are seconds since the Unix epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    pub fingerprint: String,
    pub key_id: String,
    pub keygrip: Option<String>,
    /// Listed as a secret key (`sec`).
    pub is_secret: bool,
    pub validity: Validity,
    /// Usable for encryption (key-wide, subkeys included).
    pub can_encrypt: bool,
    /// Usable for signing (key-wide, subkeys included).
    pub can_sign: bool,
    /// What the primary key itself can do (not counting its subkeys).
    #[serde(default)]
    pub primary_usage: Usage,
    pub created: Option<i64>,
    pub expires: Option<i64>,
    pub user_ids: Vec<UserId>,
    pub subkeys: Vec<Subkey>,
    /// The issuer's distinguished name of an X.509 certificate (S/MIME); `None` for `OpenPGP`.
    #[serde(default)]
    pub issuer: Option<String>,
}

impl Key {
    /// All user IDs for `email`, compared case-insensitively.
    pub fn user_ids_for<'key>(&'key self, email: &str) -> impl Iterator<Item = &'key UserId> {
        let email = email.to_owned();
        self.user_ids
            .iter()
            .filter(move |user_id| user_id.email.eq_ignore_ascii_case(&email))
    }

    /// The best usable user ID for `email`: not revoked or expired, verified ones first.
    pub fn best_user_id_for(&self, email: &str) -> Option<&UserId> {
        self.user_ids_for(email)
            .filter(|user_id| !user_id.validity.is_unusable())
            .max_by_key(|user_id| user_id.validity.is_verified())
    }
}

/// The email address of a user ID: `Name <address>` or a bare `address`; `None` without one.
///
/// Own code: user IDs are not RFC 5322 headers, so mail header parsers do not fit; this mirrors
/// gpg's own `<...>` rule.
pub fn email_of_user_id(user_id: &str) -> Option<String> {
    let opening_count = user_id.matches('<').count();
    let closing_count = user_id.matches('>').count();
    // Like gpg (`mailbox_from_userid`): the address is between the first `<` and the next `>`.
    // A user ID with several brackets is refused outright, so Hermod and gpg can never disagree
    // about which address it names.
    let candidate = match (opening_count, closing_count) {
        (0, 0) => user_id,
        (1, 1) => {
            let start = user_id.find('<')?;
            let end = user_id.find('>')?;
            user_id.get(start + 1..end)?
        }
        _ => return None,
    }
    .trim();
    let (local, domain) = candidate.split_once('@')?;
    let well_formed = !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && !candidate.chars().any(char::is_whitespace);
    well_formed.then(|| candidate.to_owned())
}

/// Parses a `--with-colons --fixed-list-mode` key listing. Keys without an email user ID are
/// dropped (Sigil rule: Hermod works with keys only through their email addresses).
pub fn parse_key_listing(text: &str) -> Vec<Key> {
    parse_listing(text, ListingFormat::OpenPgp)
}

/// Parses gpgsm's `--with-colons` certificate listing into [`Key`]s: one per certificate
/// (`crt`, or `crs` with a secret key), its email addresses as user IDs. Only the `<address>`
/// entries gpgsm lists for the certificate's email addresses count; a distinguished name is
/// never read as an address. Certificates without an email address (CAs) are dropped.
pub fn parse_certificate_listing(text: &str) -> Vec<Key> {
    parse_listing(text, ListingFormat::X509)
}

/// The subject (distinguished name) of the first certificate in a gpgsm `--with-colons`
/// listing: its first user ID that is no `<address>`.
pub(crate) fn first_certificate_subject(text: &str) -> Option<String> {
    let mut in_certificate = false;
    for line in text.lines() {
        let fields: Vec<&str> = line.trim_end_matches('\r').split(':').collect();
        match field_at(&fields, 0) {
            "crt" | "crs" if in_certificate => return None,
            "crt" | "crs" => in_certificate = true,
            "uid" if in_certificate => {
                let subject = unescape_colon_field(field_at(&fields, 9));
                if !subject.is_empty() && !subject.starts_with('<') {
                    return Some(subject);
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListingFormat {
    OpenPgp,
    X509,
}

fn parse_listing(text: &str, format: ListingFormat) -> Vec<Key> {
    let mut keys: Vec<Key> = Vec::new();
    // Whether the last pub/sub record was a subkey, so fpr/grp records attach to it.
    let mut in_subkey = false;
    for line in text.lines() {
        let fields: Vec<&str> = line.trim_end_matches('\r').split(':').collect();
        let field = |index: usize| field_at(&fields, index);
        match (format, field(0)) {
            (ListingFormat::OpenPgp, "pub" | "sec") | (ListingFormat::X509, "crt" | "crs") => {
                keys.push(primary_key(&fields));
                in_subkey = false;
            }
            (ListingFormat::OpenPgp, "sub" | "ssb") => {
                if let Some(key) = keys.last_mut() {
                    key.subkeys.push(subkey(&fields));
                    in_subkey = true;
                }
            }
            (_, "fpr" | "grp") => {
                if let Some(key) = keys.last_mut() {
                    attach_identifier(key, in_subkey, field(0) == "fpr", field(9));
                }
            }
            (_, "uid") => {
                if let Some(key) = keys.last_mut() {
                    add_user_id(key, &fields, format);
                }
                in_subkey = false;
            }
            _ => {}
        }
    }
    keys.retain(|key| !key.user_ids.is_empty());
    keys
}

fn add_user_id(key: &mut Key, fields: &[&str], format: ListingFormat) {
    let text = unescape_colon_field(field_at(fields, 9));
    let email = match format {
        ListingFormat::OpenPgp => email_of_user_id(&text),
        ListingFormat::X509 => text
            .strip_prefix('<')
            .and_then(|rest| rest.strip_suffix('>'))
            .filter(|address| !address.contains(['<', '>']))
            .and_then(email_of_user_id),
    };
    if let Some(email) = email {
        let validity = Validity::from_field(field_at(fields, 1));
        key.user_ids.push(UserId {
            text,
            email,
            validity,
        });
    }
}

fn field_at<'line>(fields: &[&'line str], index: usize) -> &'line str {
    fields.get(index).copied().unwrap_or_default()
}

fn primary_key(fields: &[&str]) -> Key {
    let field = |index: usize| field_at(fields, index);
    let capabilities = field(11);
    Key {
        fingerprint: String::new(),
        key_id: field(4).to_owned(),
        keygrip: None,
        is_secret: matches!(field(0), "sec" | "crs"),
        validity: if capabilities.contains('D') {
            Validity::Disabled
        } else {
            Validity::from_field(field(1))
        },
        can_encrypt: capabilities.contains('E'),
        can_sign: capabilities.contains('S'),
        primary_usage: Usage {
            sign: capabilities.contains('s'),
            encrypt: capabilities.contains('e'),
        },
        created: parse_time(field(5)),
        expires: parse_time(field(6)),
        user_ids: Vec::new(),
        subkeys: Vec::new(),
        // Field 10 is the issuer of a certificate; empty for `OpenPGP` keys.
        issuer: Some(unescape_colon_field(field(9))).filter(|issuer| !issuer.is_empty()),
    }
}

fn subkey(fields: &[&str]) -> Subkey {
    let field = |index: usize| field_at(fields, index);
    let capabilities = field(11);
    Subkey {
        fingerprint: String::new(),
        key_id: field(4).to_owned(),
        keygrip: None,
        validity: Validity::from_field(field(1)),
        can_encrypt: capabilities.contains('e'),
        can_sign: capabilities.contains('s'),
        created: parse_time(field(5)),
        expires: parse_time(field(6)),
    }
}

fn attach_identifier(key: &mut Key, in_subkey: bool, is_fingerprint: bool, value: &str) {
    let (fingerprint, keygrip) = match key.subkeys.last_mut() {
        Some(subkey) if in_subkey => (&mut subkey.fingerprint, &mut subkey.keygrip),
        _ => (&mut key.fingerprint, &mut key.keygrip),
    };
    if is_fingerprint && fingerprint.is_empty() {
        value.clone_into(fingerprint);
    } else if !is_fingerprint && keygrip.is_none() {
        *keygrip = Some(value.to_owned());
    }
}

/// Seconds since the epoch (gpg) or an ISO basic time (gpgsm); empty or 0 means none.
fn parse_time(field: &str) -> Option<i64> {
    crate::status::parse_time(field).filter(|seconds| *seconds != 0)
}

/// Undoes the `\xHH` escaping of colon listings.
fn unescape_colon_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = bytes
            .get(index..index + 4)
            .filter(|chunk| chunk.starts_with(b"\\x"))
            .and_then(|chunk| std::str::from_utf8(&chunk[2..]).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escaped {
            decoded.push(byte);
            index += 4;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const LISTING: &str = "\
tru:o:1:1796777122:1:3:1:5
pub:u:255:22:5AA36DA296B7E534:1796777122:1900000000::u:::scESC:::::ed25519:::0:
fpr:::::::::5116578A7D44604D375E84915AA36DA296B7E534:
grp:::::::::AAAA:
uid:u::::1796777122::76BD::Alice\\x3a Work <Alice@Example.org>::::::::::0:
uid:r::::1796777122::76BE::Alice (no mail)::::::::::0:
sub:u:255:18:162C0048801D147D:1796777122::::::e:::::cv25519::
fpr:::::::::E54756C15A729C8A04A4044A162C0048801D147D:
grp:::::::::BBBB:
pub:f:255:22:FD55C121A0E44A66:1796777143:::-:::scSC:::::ed25519:::0:
fpr:::::::::FBAC5A2EA10EAC8614F26072FD55C121A0E44A66:
uid:f::::1796777143::CE9C::Bob only a name::::::::::0:
";

    #[test]
    fn parses_keys_subkeys_and_email_user_ids() {
        let keys = parse_key_listing(LISTING);
        assert_eq!(keys.len(), 1, "the key without an email user ID is dropped");
        let alice = &keys[0];
        assert_eq!(
            alice.fingerprint,
            "5116578A7D44604D375E84915AA36DA296B7E534"
        );
        assert_eq!(alice.keygrip.as_deref(), Some("AAAA"));
        assert_eq!(alice.validity, Validity::Ultimate);
        assert!(alice.can_encrypt && alice.can_sign);
        assert!(alice.primary_usage.sign && !alice.primary_usage.encrypt);
        assert_eq!(alice.expires, Some(1_900_000_000));
        assert_eq!(alice.user_ids.len(), 1);
        assert_eq!(alice.user_ids[0].text, "Alice: Work <Alice@Example.org>");
        assert_eq!(alice.user_ids[0].email, "Alice@Example.org");
        assert_eq!(
            alice.subkeys[0].fingerprint,
            "E54756C15A729C8A04A4044A162C0048801D147D"
        );
        assert_eq!(alice.subkeys[0].keygrip.as_deref(), Some("BBBB"));
        assert!(alice.subkeys[0].can_encrypt);
        assert!(alice.best_user_id_for("alice@example.ORG").is_some());
    }

    const CERTIFICATES: &str = "\
crt:f:2048:1:BEA4E680857B4739:20260101T000000:20560101T000000:66::CN=Hermod Test Intermediate CA,O=Hermod Test::esES:::::::
fpr:::::::::D785A60AE6EF87AB8CAEB80BBEA4E680857B4739:::5B65F734F43B9BE0B3B7D2C81004432E6A588F1C:
fp2:::::::::04FA1D86E399C3A3F0EEEB1B305D70C88C193C8E65E720372C330D3FBDB0E940::::
grp:::::::::C147C0EC810AB0BD10E38DDB3347FC766C4456EA:
uid:f::::::::CN=alice@example.invalid,O=Hermod Test:::
uid:f::::::::<alice@example.invalid>::
crs:n:2048:1:1004432E6A588F1C:20260101T000000:20560101T000000:02::CN=Hermod Test Root CA::cC:::::::
fpr:::::::::5B65F734F43B9BE0B3B7D2C81004432E6A588F1C:::17AFE1B63689AA5B88B2A953503C60ED77696981:
uid:n::::::::CN=Hermod Test Intermediate CA,O=Hermod Test:::
";

    #[test]
    fn parses_certificates_with_their_email_addresses_only() {
        let certificates = parse_certificate_listing(CERTIFICATES);
        assert_eq!(
            certificates.len(),
            1,
            "the CA without an address is dropped"
        );
        let alice = &certificates[0];
        assert_eq!(
            alice.fingerprint,
            "D785A60AE6EF87AB8CAEB80BBEA4E680857B4739"
        );
        assert_eq!(alice.validity, Validity::Full);
        assert!(alice.can_encrypt && alice.can_sign && !alice.is_secret);
        assert_eq!(alice.created, Some(1_767_225_600));
        assert_eq!(alice.expires, Some(2_713_910_400));
        assert_eq!(
            alice.issuer.as_deref(),
            Some("CN=Hermod Test Intermediate CA,O=Hermod Test")
        );
        // The distinguished name is not an address, even with an @ in it.
        assert_eq!(alice.user_ids.len(), 1);
        assert_eq!(alice.user_ids[0].email, "alice@example.invalid");
        assert_eq!(parse_key_listing(CERTIFICATES), Vec::new());
        // `crs`: a certificate with a secret key.
        let own = parse_certificate_listing(&CERTIFICATES.replacen("crt:", "crs:", 1));
        assert!(own[0].is_secret);
        assert_eq!(parse_certificate_listing(LISTING), Vec::new());
    }

    #[test]
    fn names_the_subject_of_the_first_certificate() {
        assert_eq!(
            first_certificate_subject(CERTIFICATES).as_deref(),
            Some("CN=alice@example.invalid,O=Hermod Test")
        );
        assert_eq!(first_certificate_subject(LISTING), None);
    }

    #[test]
    fn extracts_email_addresses_from_user_ids() {
        assert_eq!(email_of_user_id("A <a@b.org>").as_deref(), Some("a@b.org"));
        assert_eq!(email_of_user_id("a@b.org").as_deref(), Some("a@b.org"));
        assert_eq!(email_of_user_id("Just a name"), None);
        assert_eq!(email_of_user_id("Name <>"), None);
        assert_eq!(email_of_user_id("x@y z@w"), None);
        assert_eq!(email_of_user_id("Name <a@b.org"), None);
        assert_eq!(email_of_user_id("a@b.org>"), None);
    }

    #[test]
    fn refuses_user_ids_with_several_addresses_in_brackets() {
        // gpg reads the first address; Hermod must never read a different one.
        assert_eq!(
            email_of_user_id("Mallory <m@evil.org> <alice@example.org>"),
            None
        );
        assert_eq!(email_of_user_id("<alice@example.org> <m@evil.org>"), None);
        assert_eq!(
            email_of_user_id("Mallory <m@evil.org> alice@example.org>"),
            None
        );
    }

    #[test]
    fn a_revoked_user_id_does_not_hide_a_valid_one_for_the_same_address() {
        let listing = "\
pub:f:255:22:AAAA:1:::-:::scESC:::::ed25519:::0:
fpr:::::::::5116578A7D44604D375E84915AA36DA296B7E534:
uid:r::::1::01::Old <bob@example.org>::::::::::0:
uid:f::::2::02::Bob <bob@example.org>::::::::::0:
";
        let key = &parse_key_listing(listing)[0];
        let best = key.best_user_id_for("bob@example.org").unwrap();
        assert_eq!(best.validity, Validity::Full);
    }

    #[test]
    fn validates_fingerprints() {
        let fingerprint = Fingerprint::parse("5116578a7d44604d375e84915aa36da296b7e534").unwrap();
        assert_eq!(
            fingerprint.as_str(),
            "5116578A7D44604D375E84915AA36DA296B7E534"
        );
        assert!(Fingerprint::parse("5AA36DA296B7E534").is_err());
        assert!(Fingerprint::parse("--recipient-file-of-forty-characters-xxx").is_err());
    }

    proptest! {
        #[test]
        fn never_panics_on_arbitrary_listings(text in "(?s).*") {
            let _ = parse_key_listing(&text);
            let _ = parse_certificate_listing(&text);
            let _ = unescape_colon_field(&text);
        }

        #[test]
        fn never_panics_on_record_like_lines(
            kind in prop::sample::select(vec!["pub", "sec", "sub", "ssb", "fpr", "grp", "uid"]),
            rest in "[:a-zA-Z0-9\\\\@<> ]*",
        ) {
            let _ = parse_key_listing(&format!("{kind}:{rest}\nuid:{rest}\nfpr:{rest}"));
        }
    }
}
