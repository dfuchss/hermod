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

/// The best key for `address` among `keys`: verified before unverified, then the newest.
pub fn best_key(keys: &[Key], address: &str) -> Option<RecipientKey> {
    keys.iter()
        .filter_map(|key| usable_for(key, address))
        .max_by_key(|candidate| (candidate.verified, candidate.created))
}

/// Resolves one address against `keys`, honouring the pinned fingerprint.
pub fn resolve(keys: &[Key], request: &RecipientRequest) -> Resolution {
    let Some(best) = best_key(keys, &request.address) else {
        return Resolution::NoKey;
    };
    match &request.pinned {
        Some(pinned) if *pinned != best.fingerprint => {
            let pinned_still_usable = keys
                .iter()
                .filter_map(|key| usable_for(key, &request.address))
                .any(|candidate| candidate.fingerprint == *pinned);
            Resolution::KeyChanged {
                pinned: pinned.clone(),
                pinned_still_usable,
                candidate: best,
            }
        }
        _ => Resolution::Resolved(best),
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
            created: Some(created),
            expires: None,
            user_ids: vec![UserId {
                text: "Bob <Bob@Example.org>".into(),
                email: "Bob@Example.org".into(),
                validity,
            }],
            subkeys: Vec::new(),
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
    fn prefers_the_newest_among_equally_trusted_and_flags_unverified() {
        let keys = [
            key(OLD, 1, Validity::Unknown),
            key(NEW, 2, Validity::Unknown),
        ];
        let Resolution::Resolved(best) = resolve(&keys, &request(None)) else {
            panic!("not resolved");
        };
        assert_eq!(best.fingerprint.as_str(), NEW);
        assert!(!best.verified);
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
        let keys = [
            key(OLD, 1, Validity::Unknown),
            key(NEW, 2, Validity::Unknown),
        ];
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
