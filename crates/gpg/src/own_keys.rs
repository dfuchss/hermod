//! The user's own `OpenPGP` keys: making one, finding the usable ones for an address, checking a
//! key file before it is imported, and the backup export.
//!
//! Passphrases never pass through Hermod: making, importing and exporting a secret key let
//! gpg-agent ask through the user's own pinentry.

use std::ffi::OsString;

use crate::GpgError;
use crate::backend::{ImportSummary, PassphrasePrompt};
use crate::evaluation::{failure, import_summary};
use crate::gpg::{GpgBackend, Network, arguments, run_gpg, validated_email};
use crate::keys::{Fingerprint, Key, Subkey, UserId, parse_key_listing};
use crate::status::StatusEvent;

/// gpg's current default for new keys: Ed25519 to sign and certify, a Cv25519 subkey to
/// encrypt.
const KEY_ALGORITHM: &str = "future-default";

/// The longest expiry Hermod offers to set, in days (100 years).
const MAX_EXPIRY_DAYS: u32 = 36_500;

/// A key to make: the user ID `Name <email>` and the expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewKey {
    /// The name in the user ID; empty: the address alone.
    pub name: String,
    pub email: String,
    /// Days until the key expires; `None`: never.
    pub expires_in_days: Option<u32>,
}

impl NewKey {
    /// The user ID, checked: one plain address that gpg and Hermod read alike, and a name
    /// without brackets or control characters.
    pub fn user_id(&self) -> Result<String, GpgError> {
        let email = validated_email(&self.email)?;
        let name = self.name.trim();
        let bad_name = name.starts_with('-')
            || name
                .chars()
                .any(|character| matches!(character, '<' | '>') || character.is_control());
        if bad_name {
            return Err(GpgError::InvalidUserId(name.to_owned()));
        }
        let user_id = if name.is_empty() {
            email.to_owned()
        } else {
            format!("{name} <{email}>")
        };
        if crate::keys::email_of_user_id(&user_id).as_deref() == Some(email) {
            Ok(user_id)
        } else {
            Err(GpgError::InvalidUserId(user_id))
        }
    }

    /// gpg's expiry argument: `730d`, or `never`.
    fn expiry(&self) -> Result<String, GpgError> {
        match self.expires_in_days {
            None => Ok("never".to_owned()),
            Some(days) if (1..=MAX_EXPIRY_DAYS).contains(&days) => Ok(format!("{days}d")),
            Some(days) => Err(GpgError::Failed(format!(
                "an expiry of {days} days is not possible; choose 1 to {MAX_EXPIRY_DAYS}"
            ))),
        }
    }
}

/// Whether `key` can serve as someone's own key at `now` (Unix seconds): a secret key that can
/// sign, neither revoked, expired nor disabled.
pub fn is_usable_own_key(key: &Key, now: i64) -> bool {
    key.is_secret
        && key.can_sign
        && !key.validity.is_unusable()
        && key.expires.is_none_or(|expires| expires > now)
}

/// The usable user IDs of `key` whose address is one of `addresses` (case-insensitive). The
/// address is the one gpg reads (see [`crate::email_of_user_id`]).
pub fn matching_user_ids<'key>(key: &'key Key, addresses: &[String]) -> Vec<&'key UserId> {
    key.user_ids
        .iter()
        .filter(|user_id| {
            !user_id.validity.is_unusable()
                && addresses
                    .iter()
                    .any(|address| user_id.email.eq_ignore_ascii_case(address.trim()))
        })
        .collect()
}

/// The keys among `keys` that can be the own key for one of `addresses` at `now`.
pub fn own_key_candidates(keys: Vec<Key>, addresses: &[String], now: i64) -> Vec<Key> {
    keys.into_iter()
        .filter(|key| is_usable_own_key(key, now) && !matching_user_ids(key, addresses).is_empty())
        .collect()
}

/// The number of keys (`pub` or `sec` records) in a colon listing.
fn primary_key_count(listing: &str) -> usize {
    listing
        .lines()
        .filter(|line| line.starts_with("pub:") || line.starts_with("sec:"))
        .count()
}

/// gpg's filter expression keeping the user IDs whose address (gpg's `mbox`, compared
/// case-insensitively) is one of `addresses`.
fn keep_uid_expression(addresses: &[String]) -> Result<String, GpgError> {
    let mut terms = Vec::with_capacity(addresses.len());
    for address in addresses {
        let address = validated_email(address)?;
        // `&&` and `||` join the terms of a filter expression; an address with `&` or `|`
        // could change its meaning.
        if address.contains(['&', '|']) {
            return Err(GpgError::InvalidEmail(address.to_owned()));
        }
        terms.push(format!("mbox = {address}"));
    }
    if terms.is_empty() {
        return Err(GpgError::NoRecipients);
    }
    Ok(terms.join(" || "))
}

/// When `key` stops working as an own key, in Unix seconds; `None`: never. That is its own
/// expiry, or earlier, when the last usable part that signs (or encrypts) expires: a primary
/// key extended without its subkeys still loses its encryption subkey on the old date.
pub fn effective_expiry(key: &Key, now: i64) -> Option<i64> {
    let signing = capability_expiry(key, now, key.primary_usage.sign, |subkey| subkey.can_sign);
    let encryption = capability_expiry(key, now, key.primary_usage.encrypt, |subkey| {
        subkey.can_encrypt
    });
    [key.expires, signing, encryption]
        .into_iter()
        .flatten()
        .min()
        .filter(|expires| *expires != NEVER)
}

/// [`capability_expiry`]'s "does not expire".
const NEVER: i64 = i64::MAX;

/// Until when some usable part of `key` has a capability: the primary key (if `primary`) and
/// the valid subkeys `has` picks; [`NEVER`] if one does not expire, `None` if no part has it.
fn capability_expiry(key: &Key, now: i64, primary: bool, has: fn(&Subkey) -> bool) -> Option<i64> {
    let subkeys = key
        .subkeys
        .iter()
        .filter(|subkey| {
            has(subkey)
                && !subkey.validity.is_unusable()
                && subkey.expires.is_none_or(|expires| expires > now)
        })
        .map(|subkey| subkey.expires);
    primary
        .then_some(key.expires)
        .into_iter()
        .chain(subkeys)
        .map(|expires| expires.unwrap_or(NEVER))
        .max()
}

/// Whether `key` stops working (see [`effective_expiry`]) within `seconds` after `now`, and
/// has not yet.
pub fn expires_within(key: &Key, now: i64, seconds: i64) -> bool {
    effective_expiry(key, now).is_some_and(|expires| expires > now && expires - now <= seconds)
}

impl GpgBackend {
    /// Makes a new key pair (Ed25519 and Cv25519, gpg's `future-default`) for `new_key`; gpg-agent
    /// asks for its passphrase through the user's pinentry. Returns its fingerprint.
    pub async fn generate_key(&self, new_key: &NewKey) -> Result<Fingerprint, GpgError> {
        let user_id = new_key.user_id()?;
        let expiry = new_key.expiry()?;
        // `--yes`: an expired or revoked key with this user ID does not stop a new one.
        let generate = arguments(&[
            "--yes",
            "--quick-generate-key",
            "--",
            &user_id,
            KEY_ALGORITHM,
            "default",
            &expiry,
        ]);
        let output = run_gpg(
            self.runner(),
            generate,
            &[],
            PassphrasePrompt::Allow,
            Network::Forbidden,
        )
        .await?;
        let created = output.status.iter().find_map(|event| match event {
            StatusEvent::Unknown { keyword, arguments } if keyword == "KEY_CREATED" => {
                arguments.split_whitespace().nth(1).map(str::to_owned)
            }
            _ => None,
        });
        match created {
            Some(fingerprint) if output.succeeded() => Fingerprint::parse(&fingerprint),
            _ => Err(failure(&output, GpgError::Failed(output.diagnostics()))),
        }
    }

    /// The keys in a key file (armored or binary) without importing them; secret keys are
    /// listed as such.
    pub async fn inspect_key_file(&self, data: &[u8]) -> Result<Vec<Key>, GpgError> {
        let show = arguments(&[
            "--with-colons",
            "--fixed-list-mode",
            "--with-fingerprint",
            "--show-keys",
        ]);
        let output = run_gpg(
            self.runner(),
            show,
            data,
            PassphrasePrompt::Never,
            Network::Forbidden,
        )
        .await?;
        let listing = String::from_utf8_lossy(&output.stdout);
        let keys = parse_key_listing(&listing);
        if keys.is_empty() && !output.succeeded() {
            return Err(GpgError::Failed(output.diagnostics()));
        }
        // The parser drops keys without an email user ID (or with an ambiguous one); such a key
        // would still be imported, so the file is refused instead.
        if primary_key_count(&listing) != keys.len() {
            return Err(GpgError::Failed(
                "the key file holds a key without a plain email address".to_owned(),
            ));
        }
        Ok(keys)
    }

    /// Imports the user's own key (secret key included) with only its user IDs for
    /// `addresses`: user IDs for other addresses stay out of the keyring, and a key without one
    /// is not imported at all. gpg-agent may ask for its passphrase. Check the file with
    /// [`Self::inspect_key_file`] first.
    pub async fn import_secret_key(
        &self,
        data: &[u8],
        addresses: &[String],
    ) -> Result<ImportSummary, GpgError> {
        let filter = format!("keep-uid={}", keep_uid_expression(addresses)?);
        let output = run_gpg(
            self.runner(),
            arguments(&["--import-filter", &filter, "--import"]),
            data,
            PassphrasePrompt::Allow,
            Network::Forbidden,
        )
        .await?;
        let summary = import_summary(&output);
        if summary.fingerprints.is_empty() {
            return Err(failure(&output, GpgError::Failed(output.diagnostics())));
        }
        Ok(summary)
    }

    /// The secret key, ASCII-armored, for a backup; gpg-agent asks for its passphrase.
    pub async fn export_secret_key(&self, fingerprint: &Fingerprint) -> Result<Vec<u8>, GpgError> {
        let mut export = arguments(&["--armor", "--export-secret-keys", "--"]);
        export.push(OsString::from(fingerprint.as_str()));
        let output = run_gpg(
            self.runner(),
            export,
            &[],
            PassphrasePrompt::Allow,
            Network::Forbidden,
        )
        .await?;
        if !output.succeeded() || output.stdout.is_empty() {
            return Err(failure(&output, GpgError::Failed(output.diagnostics())));
        }
        Ok(output.stdout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Validity;

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    fn user_id(text: &str, validity: Validity) -> UserId {
        UserId {
            text: text.to_owned(),
            email: crate::keys::email_of_user_id(text).unwrap_or_default(),
            validity,
        }
    }

    fn key(email: &str) -> Key {
        Key {
            fingerprint: "5116578A7D44604D375E84915AA36DA296B7E534".to_owned(),
            key_id: "5AA36DA296B7E534".to_owned(),
            keygrip: None,
            is_secret: true,
            validity: Validity::Ultimate,
            can_encrypt: true,
            can_sign: true,
            primary_usage: crate::keys::Usage {
                sign: true,
                encrypt: false,
            },
            created: Some(NOW - DAY),
            expires: Some(NOW + 365 * DAY),
            user_ids: vec![user_id(&format!("Alice <{email}>"), Validity::Ultimate)],
            subkeys: Vec::new(),
            issuer: None,
        }
    }

    fn addresses() -> Vec<String> {
        vec!["alice@example.org".to_owned(), "a@work.example".to_owned()]
    }

    #[test]
    fn a_valid_secret_key_for_one_of_the_addresses_is_a_candidate() {
        let candidates = own_key_candidates(
            vec![key("Alice@Example.org"), key("a@work.example")],
            &addresses(),
            NOW,
        );
        assert_eq!(candidates.len(), 2);
    }

    #[test]
    fn expired_revoked_public_and_other_address_keys_are_not() {
        let expired = Key {
            expires: Some(NOW - 1),
            ..key("alice@example.org")
        };
        let marked_expired = Key {
            validity: Validity::Expired,
            ..key("alice@example.org")
        };
        let revoked = Key {
            validity: Validity::Revoked,
            ..key("alice@example.org")
        };
        let public = Key {
            is_secret: false,
            ..key("alice@example.org")
        };
        let encrypt_only = Key {
            can_sign: false,
            ..key("alice@example.org")
        };
        let mut revoked_user_id = key("alice@example.org");
        revoked_user_id.user_ids[0].validity = Validity::Revoked;
        let keys = vec![
            expired,
            marked_expired,
            revoked,
            public,
            encrypt_only,
            revoked_user_id,
            key("mallory@example.org"),
        ];
        assert_eq!(own_key_candidates(keys, &addresses(), NOW), Vec::new());
    }

    #[test]
    fn a_user_id_naming_two_addresses_matches_neither() {
        let mut sneaky = key("x@y.org");
        sneaky.user_ids = vec![user_id(
            "Mallory <m@evil.org> <alice@example.org>",
            Validity::Ultimate,
        )];
        assert_eq!(
            matching_user_ids(&sneaky, &addresses()),
            Vec::<&UserId>::new()
        );
    }

    #[test]
    fn expiry_within_a_window() {
        let soon = Key {
            expires: Some(NOW + 10 * DAY),
            ..key("alice@example.org")
        };
        assert!(expires_within(&soon, NOW, 30 * DAY));
        assert!(!expires_within(&soon, NOW, 5 * DAY));
        assert!(!expires_within(&key("alice@example.org"), NOW, 30 * DAY));
        let never = Key {
            expires: None,
            ..key("alice@example.org")
        };
        assert!(!expires_within(&never, NOW, 30 * DAY));
        let gone = Key {
            expires: Some(NOW - DAY),
            ..key("alice@example.org")
        };
        assert!(!expires_within(&gone, NOW, 30 * DAY));
    }

    #[test]
    fn the_import_keeps_only_user_ids_for_the_addresses() {
        assert_eq!(
            keep_uid_expression(&addresses()).unwrap(),
            "mbox = alice@example.org || mbox = a@work.example"
        );
        assert!(keep_uid_expression(&[]).is_err());
        assert!(keep_uid_expression(&["a||b@x.org".to_owned()]).is_err());
        assert!(keep_uid_expression(&["a@x.org && uid =~ b".to_owned()]).is_err());
        let listing =
            "sec:u:255:22:AA:1::::::scSC:\nuid:u::::::::A <a@x.org>:\npub:-:1:1:BB:1::::::e:\n";
        assert_eq!(primary_key_count(listing), 2);
    }

    fn subkey(can_sign: bool, expires: Option<i64>, validity: Validity) -> Subkey {
        Subkey {
            fingerprint: String::new(),
            key_id: String::new(),
            keygrip: None,
            validity,
            can_encrypt: !can_sign,
            can_sign,
            created: Some(NOW - DAY),
            expires,
        }
    }

    #[test]
    fn a_subkey_expiring_before_the_key_counts() {
        // Extended without its encryption subkey: it stops encrypting in ten days.
        let mut stale = key("alice@example.org");
        stale.subkeys = vec![subkey(false, Some(NOW + 10 * DAY), Validity::Ultimate)];
        assert_eq!(effective_expiry(&stale, NOW), Some(NOW + 10 * DAY));
        assert!(expires_within(&stale, NOW, 30 * DAY));
        // A newer encryption subkey that lasts keeps it working.
        stale
            .subkeys
            .push(subkey(false, Some(NOW + 300 * DAY), Validity::Ultimate));
        assert_eq!(effective_expiry(&stale, NOW), Some(NOW + 300 * DAY));
        assert!(!expires_within(&stale, NOW, 30 * DAY));
        // Expired or revoked subkeys do not.
        let mut gone = key("alice@example.org");
        gone.subkeys = vec![
            subkey(false, Some(NOW + 10 * DAY), Validity::Ultimate),
            subkey(false, Some(NOW - DAY), Validity::Expired),
            subkey(false, None, Validity::Revoked),
        ];
        assert_eq!(effective_expiry(&gone, NOW), Some(NOW + 10 * DAY));
        // A certify-only primary key signs through its subkey.
        let mut certifying = Key {
            primary_usage: crate::keys::Usage::default(),
            expires: None,
            ..key("alice@example.org")
        };
        certifying.subkeys = vec![
            subkey(true, Some(NOW + 20 * DAY), Validity::Ultimate),
            subkey(false, None, Validity::Ultimate),
        ];
        assert_eq!(effective_expiry(&certifying, NOW), Some(NOW + 20 * DAY));
        // A primary key that signs itself is not limited by a signing subkey.
        let mut signing = key("alice@example.org");
        signing.subkeys = vec![subkey(true, Some(NOW + 20 * DAY), Validity::Ultimate)];
        assert_eq!(effective_expiry(&signing, NOW), Some(NOW + 365 * DAY));
    }

    #[test]
    fn user_ids_and_expiry_of_a_new_key_are_checked() {
        let new_key = |name: &str, email: &str, days: Option<u32>| NewKey {
            name: name.to_owned(),
            email: email.to_owned(),
            expires_in_days: days,
        };
        let alice = new_key(" Alice Liddell ", "alice@example.org", Some(730));
        assert_eq!(
            alice.user_id().unwrap(),
            "Alice Liddell <alice@example.org>"
        );
        assert_eq!(alice.expiry().unwrap(), "730d");
        assert_eq!(
            new_key("", "alice@example.org", None).user_id().unwrap(),
            "alice@example.org"
        );
        assert_eq!(new_key("", "a@b.org", None).expiry().unwrap(), "never");
        assert!(
            new_key("Eve <e@evil.org>", "alice@example.org", None)
                .user_id()
                .is_err()
        );
        assert!(
            new_key("-Alice", "alice@example.org", None)
                .user_id()
                .is_err()
        );
        assert!(
            new_key("A\nB", "alice@example.org", None)
                .user_id()
                .is_err()
        );
        assert!(new_key("Alice", "not an address", None).user_id().is_err());
        assert!(new_key("Alice", "-a@b.org", None).user_id().is_err());
        assert!(new_key("Alice", "a@b.org", Some(0)).expiry().is_err());
        assert!(new_key("Alice", "a@b.org", Some(40_000)).expiry().is_err());
    }
}
