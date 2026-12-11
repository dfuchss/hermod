//! Choosing one encryption key per recipient address, with pinning against silent key changes.

use serde::{Deserialize, Serialize};

use crate::keys::{Fingerprint, Key};

/// A recipient to resolve, with the fingerprint the caller pinned for it earlier (if any).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientRequest {
    pub address: String,
    pub pinned: Option<Fingerprint>,
}

/// The key chosen for an address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientKey {
    pub fingerprint: Fingerprint,
    /// gpg fully trusts that the key belongs to the address; unverified keys may be used, but the
    /// UI should say so.
    pub verified: bool,
    pub created: Option<i64>,
}

/// What resolving one address gave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resolution {
    /// Use this key; when nothing was pinned yet, the caller pins it now.
    Resolved(RecipientKey),
    /// The best key differs from the pinned one: the user must confirm the new key before it is
    /// used (key-substitution warning). `pinned_still_usable` tells whether the old key can still
    /// be used instead.
    KeyChanged {
        pinned: Fingerprint,
        pinned_still_usable: bool,
        candidate: RecipientKey,
    },
    /// Several usable keys and none stands out (no single verified one): the user must choose,
    /// Hermod never picks one by creation time an attacker could set.
    Ambiguous { candidates: Vec<RecipientKey> },
    /// No usable key for the address.
    NoKey,
}

/// The resolution of one address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientResolution {
    pub address: String,
    pub resolution: Resolution,
}

/// A key `key` can encrypt to `address`: usable, encryption-capable, with a non-revoked user ID
/// whose email equals the address (case-insensitively); verified if any such user ID is.
fn usable_for(key: &Key, address: &str) -> Option<RecipientKey> {
    if key.validity.is_unusable() || !key.can_encrypt {
        return None;
    }
    let user_id = key.best_user_id_for(address)?;
    Some(RecipientKey {
        fingerprint: Fingerprint::parse(&key.fingerprint).ok()?,
        verified: user_id.validity.is_verified(),
        created: key.created,
    })
}

/// Every key usable for `address`.
pub fn usable_keys(keys: &[Key], address: &str) -> Vec<RecipientKey> {
    keys.iter()
        .filter_map(|key| usable_for(key, address))
        .collect()
}

/// The key to use when it is clear without asking: the only verified key, or else the only key.
fn unique_choice(candidates: &[RecipientKey]) -> Option<&RecipientKey> {
    let mut verified = candidates.iter().filter(|candidate| candidate.verified);
    match (verified.next(), verified.next()) {
        (Some(only_verified), None) => Some(only_verified),
        (Some(_), Some(_)) => None,
        (None, _) => match candidates {
            [only] => Some(only),
            _ => None,
        },
    }
}

/// Resolves one address against `keys`, honouring the pinned fingerprint: a pinned key that is
/// still usable settles an ambiguity, but a different clear choice needs confirmation.
pub fn resolve(keys: &[Key], request: &RecipientRequest) -> Resolution {
    let candidates = usable_keys(keys, &request.address);
    if candidates.is_empty() {
        return Resolution::NoKey;
    }
    let pinned_key = request.pinned.as_ref().and_then(|pinned| {
        candidates
            .iter()
            .find(|candidate| candidate.fingerprint == *pinned)
    });
    match (unique_choice(&candidates), &request.pinned) {
        (Some(choice), Some(pinned)) if choice.fingerprint != *pinned => Resolution::KeyChanged {
            pinned: pinned.clone(),
            pinned_still_usable: pinned_key.is_some(),
            candidate: choice.clone(),
        },
        (Some(choice), _) => Resolution::Resolved(choice.clone()),
        (None, _) => match pinned_key {
            Some(pinned) => Resolution::Resolved(pinned.clone()),
            None => Resolution::Ambiguous { candidates },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{UserId, Validity};

    const OLD: &str = "1111111111111111111111111111111111111111";
    const NEW: &str = "2222222222222222222222222222222222222222";

    fn key(fingerprint: &str, created: i64, validity: Validity) -> Key {
        Key {
            fingerprint: fingerprint.into(),
            key_id: fingerprint[24..].into(),
            keygrip: None,
            is_secret: false,
            validity,
            can_encrypt: true,
            can_sign: true,
            primary_usage: crate::keys::Usage::default(),
            created: Some(created),
            expires: None,
            user_ids: vec![UserId {
                text: "Bob <Bob@Example.org>".into(),
                email: "Bob@Example.org".into(),
                validity,
            }],
            subkeys: Vec::new(),
            issuer: None,
        }
    }

    fn request(pinned: Option<&str>) -> RecipientRequest {
        RecipientRequest {
            address: "bob@example.org".into(),
            pinned: pinned.map(|text| Fingerprint::parse(text).unwrap()),
        }
    }

    fn fingerprint_of(resolution: &Resolution) -> &str {
        match resolution {
            Resolution::Resolved(key) => key.fingerprint.as_str(),
            other => panic!("not resolved: {other:?}"),
        }
    }

    #[test]
    fn prefers_verified_over_newer_unverified() {
        let keys = [key(OLD, 1, Validity::Full), key(NEW, 2, Validity::Unknown)];
        assert_eq!(fingerprint_of(&resolve(&keys, &request(None))), OLD);
    }

    #[test]
    fn several_unverified_keys_are_ambiguous_instead_of_taking_the_newest() {
        let keys = [
            key(OLD, 1, Validity::Unknown),
            key(NEW, 2, Validity::Unknown),
        ];
        let Resolution::Ambiguous { candidates } = resolve(&keys, &request(None)) else {
            panic!("not ambiguous");
        };
        assert_eq!(candidates.len(), 2);
    }

    #[test]
    fn several_verified_keys_are_ambiguous() {
        let keys = [key(OLD, 1, Validity::Full), key(NEW, 2, Validity::Ultimate)];
        assert!(matches!(
            resolve(&keys, &request(None)),
            Resolution::Ambiguous { .. }
        ));
    }

    #[test]
    fn a_single_unverified_key_is_used_and_flagged() {
        let keys = [key(NEW, 2, Validity::Unknown)];
        let Resolution::Resolved(only) = resolve(&keys, &request(None)) else {
            panic!("not resolved");
        };
        assert!(!only.verified);
    }

    #[test]
    fn a_pin_settles_an_ambiguity() {
        let keys = [
            key(OLD, 1, Validity::Unknown),
            key(NEW, 2, Validity::Unknown),
        ];
        assert_eq!(fingerprint_of(&resolve(&keys, &request(Some(OLD)))), OLD);
    }

    #[test]
    fn skips_revoked_expired_and_non_encrypting_keys() {
        let mut no_encryption = key(NEW, 3, Validity::Full);
        no_encryption.can_encrypt = false;
        let keys = [
            key(OLD, 1, Validity::Revoked),
            key(OLD, 2, Validity::Expired),
            no_encryption,
        ];
        assert_eq!(resolve(&keys, &request(None)), Resolution::NoKey);
    }

    #[test]
    fn a_revoked_older_user_id_does_not_hide_a_valid_one() {
        let mut bob = key(OLD, 1, Validity::Full);
        let mut revoked = bob.user_ids[0].clone();
        revoked.validity = Validity::Revoked;
        bob.user_ids.insert(0, revoked);
        let Resolution::Resolved(best) = resolve(&[bob], &request(None)) else {
            panic!("not resolved");
        };
        assert!(best.verified);
    }

    #[test]
    fn requires_an_exact_email_match() {
        let keys = [key(OLD, 1, Validity::Full)];
        let other = RecipientRequest {
            address: "bob@example.org.evil".into(),
            pinned: None,
        };
        assert_eq!(resolve(&keys, &other), Resolution::NoKey);
    }

    #[test]
    fn keeps_the_pinned_key_when_it_is_still_the_best() {
        let keys = [key(OLD, 1, Validity::Full)];
        assert_eq!(fingerprint_of(&resolve(&keys, &request(Some(OLD)))), OLD);
    }

    #[test]
    fn reports_a_changed_key_instead_of_switching_silently() {
        let keys = [key(OLD, 1, Validity::Unknown), key(NEW, 2, Validity::Full)];
        let resolution = resolve(&keys, &request(Some(OLD)));
        let Resolution::KeyChanged {
            pinned,
            pinned_still_usable,
            candidate,
        } = resolution
        else {
            panic!("expected a key change, got {resolution:?}");
        };
        assert_eq!(pinned.as_str(), OLD);
        assert!(pinned_still_usable);
        assert_eq!(candidate.fingerprint.as_str(), NEW);
    }

    #[test]
    fn reports_a_change_when_the_pinned_key_was_revoked() {
        let keys = [key(OLD, 1, Validity::Revoked), key(NEW, 2, Validity::Full)];
        let resolution = resolve(&keys, &request(Some(OLD)));
        assert!(matches!(
            resolution,
            Resolution::KeyChanged {
                pinned_still_usable: false,
                ..
            }
        ));
    }
}
