//! What gpg says about each signature: the data the engine needs for its security verdict.
//!
//! Whether a message counts as "signed" (good signature over the whole message, signer matching
//! From) is decided by the engine; this layer only reports what gpg found.

use serde::{Deserialize, Serialize};

use crate::keys::UserId;
use crate::status::{StatusEvent, TrustLevel};

/// `ERRSIG` return code for "no public key".
const NO_PUBLIC_KEY_CODE: u32 = 9;

/// The outcome of checking one signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignatureStatus {
    Good,
    /// The signed data was modified (or the signature is broken).
    Bad,
    /// The signer's public key is not in the keyring.
    UnknownKey,
    /// Good, but the signature itself has expired.
    ExpiredSignature,
    /// Good, but made by a key that has expired.
    ExpiredKey,
    /// Good, but made by a key that was revoked.
    RevokedKey,
    /// Could not be checked (unsupported algorithm, ...).
    Error,
}

/// What became of the check of a signer's certificate for revocation (S/MIME); only a good
/// signature by a certificate with a valid chain can have been checked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RevocationCheck {
    /// gpgsm checked the certificate (CRL or OCSP) and found it valid.
    Checked,
    /// Not checked: the checks are off (the default), no CRL covers the certificate, or the
    /// signature is `OpenPGP`.
    #[default]
    Off,
    /// The checks are on but could not be made; the cause in a few words, for people.
    Unavailable(String),
}

/// One signature as gpg reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureVerdict {
    pub status: SignatureStatus,
    /// The 16-digit key ID of the signing (sub)key.
    pub key_id: String,
    /// Fingerprint of the signing (sub)key.
    pub signer_fingerprint: Option<String>,
    /// Fingerprint of the signer's primary key.
    pub primary_fingerprint: Option<String>,
    /// The user ID gpg named for the signer (its primary user ID).
    pub user_id: Option<String>,
    /// All email user IDs of the signer's key in the keyring, to match against From.
    pub signer_user_ids: Vec<UserId>,
    /// How far gpg trusts the signer's key (`None` for bad or uncheckable signatures); for
    /// S/MIME whether the certificate chain is valid.
    pub trust: Option<TrustLevel>,
    /// Why gpgsm does not trust the certificate chain (a gpg-error code, see
    /// [`StatusEvent::Trust`]).
    #[serde(default)]
    pub trust_error: Option<u32>,
    /// The issuer of the signer's certificate (S/MIME).
    #[serde(default)]
    pub issuer: Option<String>,
    /// What became of the check of the certificate for revocation (S/MIME).
    #[serde(default)]
    pub revocation: RevocationCheck,
    /// Signature creation time, seconds since the epoch.
    pub created: Option<i64>,
    /// The `ERRSIG` return code, for [`SignatureStatus::Error`] and [`SignatureStatus::UnknownKey`].
    pub error_code: Option<u32>,
}

impl SignatureVerdict {
    fn new(status: SignatureStatus, key_id: String) -> Self {
        Self {
            status,
            key_id,
            signer_fingerprint: None,
            primary_fingerprint: None,
            user_id: None,
            signer_user_ids: Vec::new(),
            trust: None,
            trust_error: None,
            issuer: None,
            revocation: RevocationCheck::Off,
            created: None,
            error_code: None,
        }
    }
}

/// Groups the signature status lines of one run into one verdict per signature. Each signature
/// starts at `NEWSIG` or at its result line (`GOODSIG`, `BADSIG`, `ERRSIG`, ...).
pub fn signature_verdicts(events: &[StatusEvent]) -> Vec<SignatureVerdict> {
    let mut verdicts: Vec<SignatureVerdict> = Vec::new();
    let mut current_open = false;
    for event in events {
        if matches!(event, StatusEvent::NewSig { .. }) {
            current_open = false;
        } else if let Some(verdict) = result_of(event) {
            verdicts.push(verdict);
            current_open = true;
        } else if current_open && let Some(current) = verdicts.last_mut() {
            add_details(current, event);
        }
    }
    verdicts
}

fn result_of(event: &StatusEvent) -> Option<SignatureVerdict> {
    let (status, key_id, user_id) = match event {
        StatusEvent::GoodSig { key_id, user_id } => (SignatureStatus::Good, key_id, user_id),
        StatusEvent::BadSig { key_id, user_id } => (SignatureStatus::Bad, key_id, user_id),
        StatusEvent::ExpSig { key_id, user_id } => {
            (SignatureStatus::ExpiredSignature, key_id, user_id)
        }
        StatusEvent::ExpKeySig { key_id, user_id } => {
            (SignatureStatus::ExpiredKey, key_id, user_id)
        }
        StatusEvent::RevKeySig { key_id, user_id } => {
            (SignatureStatus::RevokedKey, key_id, user_id)
        }
        StatusEvent::ErrSig {
            key_id,
            timestamp,
            return_code,
            fingerprint,
        } => {
            let status = if *return_code == NO_PUBLIC_KEY_CODE {
                SignatureStatus::UnknownKey
            } else {
                SignatureStatus::Error
            };
            let mut verdict = SignatureVerdict::new(status, key_id.clone());
            verdict.signer_fingerprint.clone_from(fingerprint);
            verdict.created = *timestamp;
            verdict.error_code = Some(*return_code);
            return Some(verdict);
        }
        _ => return None,
    };
    let mut verdict = SignatureVerdict::new(status, key_id.clone());
    verdict.user_id = Some(user_id.clone()).filter(|text| !text.is_empty());
    Some(verdict)
}

fn add_details(verdict: &mut SignatureVerdict, event: &StatusEvent) {
    match event {
        StatusEvent::ValidSig {
            fingerprint,
            timestamp,
            primary_fingerprint,
        } => {
            verdict.signer_fingerprint = Some(fingerprint.clone());
            verdict.primary_fingerprint.clone_from(primary_fingerprint);
            verdict.created = *timestamp;
        }
        StatusEvent::Trust { level, error } => {
            verdict.trust = Some(*level);
            verdict.trust_error = Some(*error).filter(|code| *code != 0);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::parse_status;

    #[test]
    fn collects_a_good_signature_with_fingerprints_and_trust() {
        let events = parse_status(
            "[GNUPG:] NEWSIG\n\
             [GNUPG:] KEY_CONSIDERED 5116 0\n\
             [GNUPG:] GOODSIG 5AA3 Alice <alice@example.org>\n\
             [GNUPG:] VALIDSIG SUB 2026-12-09 1796777122 0 4 0 22 10 00 PRIMARY\n\
             [GNUPG:] TRUST_ULTIMATE 0 pgp\n",
        );
        let verdicts = signature_verdicts(&events);
        assert_eq!(verdicts.len(), 1);
        let verdict = &verdicts[0];
        assert_eq!(verdict.status, SignatureStatus::Good);
        assert_eq!(
            verdict.user_id.as_deref(),
            Some("Alice <alice@example.org>")
        );
        assert_eq!(verdict.signer_fingerprint.as_deref(), Some("SUB"));
        assert_eq!(verdict.primary_fingerprint.as_deref(), Some("PRIMARY"));
        assert_eq!(verdict.trust, Some(TrustLevel::Ultimate));
        assert_eq!(verdict.created, Some(1_796_777_122));
    }

    #[test]
    fn separates_several_signatures_and_maps_unknown_keys() {
        let events = parse_status(
            "[GNUPG:] NEWSIG\n\
             [GNUPG:] BADSIG 1111 Mallory <m@example.org>\n\
             [GNUPG:] NEWSIG\n\
             [GNUPG:] ERRSIG 2222 22 10 00 1796777122 9 FPR\n\
             [GNUPG:] NO_PUBKEY 2222\n\
             [GNUPG:] TRUST_FULLY 0 pgp\n",
        );
        let verdicts = signature_verdicts(&events);
        assert_eq!(verdicts.len(), 2);
        assert_eq!(verdicts[0].status, SignatureStatus::Bad);
        assert_eq!(verdicts[0].trust, None);
        assert_eq!(verdicts[1].status, SignatureStatus::UnknownKey);
        assert_eq!(verdicts[1].signer_fingerprint.as_deref(), Some("FPR"));
        assert_eq!(verdicts[1].error_code, Some(9));
    }

    #[test]
    fn trust_after_a_new_signature_without_result_is_not_attributed() {
        let events = parse_status(
            "[GNUPG:] GOODSIG 1111 A <a@example.org>\n[GNUPG:] NEWSIG\n[GNUPG:] TRUST_ULTIMATE 0 pgp\n",
        );
        let verdicts = signature_verdicts(&events);
        assert_eq!(verdicts.len(), 1);
        assert_eq!(verdicts[0].trust, None);
    }
}
