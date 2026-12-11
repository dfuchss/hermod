//! Keys a network lookup found, kept until the user confirms one. A key is bound to the
//! address it was looked up for and must be usable for that address, so an import can only
//! bring in what the user was shown for exactly this recipient.

use std::collections::HashMap;

use hermod_gpg::{ExternalKey, usable_keys};
use hermod_protocol::FoundKey;

/// Armored keys by (lower-case address, fingerprint).
#[derive(Debug, Default)]
pub(crate) struct LocatedKeys(HashMap<(String, String), Vec<u8>>);

impl LocatedKeys {
    /// Keeps `external` for `address` and describes it for the UI; `None` (and nothing kept)
    /// if the key cannot be used to encrypt to the address: no user ID for it, revoked,
    /// expired or not an encryption key.
    pub(crate) fn remember(&mut self, address: &str, external: ExternalKey) -> Option<FoundKey> {
        let ExternalKey { key, armored } = external;
        let usable = usable_keys(std::slice::from_ref(&key), address);
        let fingerprint = usable.first()?.fingerprint.to_string();
        self.0.insert(entry(address, &fingerprint), armored);
        Some(FoundKey {
            user_ids: key
                .user_ids_for(address.trim())
                .map(|user_id| user_id.text.clone())
                .collect(),
            fingerprint,
            created: key.created,
            expires: key.expires,
        })
    }

    /// Hands out the key found for exactly this address and fingerprint, once.
    pub(crate) fn take(&mut self, address: &str, fingerprint: &str) -> Option<Vec<u8>> {
        self.0.remove(&entry(address, fingerprint))
    }
}

fn entry(address: &str, fingerprint: &str) -> (String, String) {
    (
        address.trim().to_lowercase(),
        fingerprint.trim().to_ascii_uppercase(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_gpg::{Key, UserId, Validity};

    const FINGERPRINT: &str = "0123456789ABCDEF0123456789ABCDEF01234567";

    fn found(email: &str, validity: Validity) -> ExternalKey {
        ExternalKey {
            key: Key {
                fingerprint: FINGERPRINT.to_owned(),
                key_id: FINGERPRINT[24..].to_owned(),
                keygrip: None,
                is_secret: false,
                validity,
                can_encrypt: true,
                can_sign: true,
                primary_usage: hermod_gpg::Usage::default(),
                created: Some(1),
                expires: None,
                user_ids: vec![UserId {
                    text: format!("Bob <{email}>"),
                    email: email.to_owned(),
                    validity,
                }],
                subkeys: Vec::new(),
                issuer: None,
            },
            armored: b"armored key".to_vec(),
        }
    }

    #[test]
    fn a_located_key_is_only_handed_out_for_its_address() {
        let mut located = LocatedKeys::default();
        let shown = located
            .remember(
                "Bob@Example.org",
                found("bob@example.org", Validity::Unknown),
            )
            .expect("usable key");
        assert_eq!(shown.fingerprint, FINGERPRINT);
        assert_eq!(shown.user_ids, ["Bob <bob@example.org>"]);
        // Found for Bob: not importable as Carol's key.
        assert_eq!(located.take("carol@example.org", FINGERPRINT), None);
        let lower = FINGERPRINT.to_lowercase();
        assert_eq!(
            located.take(" bob@example.org", &lower),
            Some(b"armored key".to_vec())
        );
        assert_eq!(located.take("bob@example.org", FINGERPRINT), None);
    }

    #[test]
    fn a_key_that_is_not_usable_for_the_address_is_not_kept() {
        let mut located = LocatedKeys::default();
        // The keyserver answered with a key that has no user ID for the address asked for.
        let other = found("mallory@example.org", Validity::Unknown);
        assert_eq!(located.remember("bob@example.org", other), None);
        let revoked = found("bob@example.org", Validity::Revoked);
        assert_eq!(located.remember("bob@example.org", revoked), None);
        assert_eq!(located.take("bob@example.org", FINGERPRINT), None);
    }
}
