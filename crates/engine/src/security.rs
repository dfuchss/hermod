//! The `OpenPGP` verdict of a message: what gpg reported, turned into green, yellow or red
//! with a reason for people.
//!
//! Green needs everything: a good signature over the whole message, by a key whose user ID for
//! the (single) `From` address is verified. Anything less is yellow; a broken signature, a
//! revoked key or a failed check is red.

use hermod_gpg::{GpgError, SignatureStatus, SignatureVerdict, UserId};
use hermod_protocol::{SignatureLevel, SignatureSummary};

/// The verdict for the signatures gpg reported over the signed data.
pub(crate) fn signature_summary(
    verdicts: &[SignatureVerdict],
    senders: &[String],
    covers_whole_message: bool,
) -> SignatureSummary {
    let worst = verdicts.iter().find(|verdict| {
        matches!(
            verdict.status,
            SignatureStatus::Bad | SignatureStatus::RevokedKey | SignatureStatus::Error
        )
    });
    let chosen = worst
        .or_else(|| {
            verdicts
                .iter()
                .find(|verdict| verdict.status == SignatureStatus::Good)
        })
        .or_else(|| verdicts.first());
    let Some(verdict) = chosen else {
        return failed_check(&GpgError::NoSignature);
    };
    let sender_user_id = matching_user_id(verdict, senders);
    let sender = sender_user_id.and(senders.first()).cloned();
    let (level, reason) = level_and_reason(verdict, sender_user_id, covers_whole_message);
    SignatureSummary {
        level,
        reason,
        signer: sender_user_id
            .map(|user_id| user_id.text.clone())
            .or_else(|| verdict.user_id.clone()),
        sender,
        fingerprint: verdict
            .primary_fingerprint
            .clone()
            .or_else(|| verdict.signer_fingerprint.clone())
            .or_else(|| Some(verdict.key_id.clone()).filter(|id| !id.is_empty())),
        created: verdict.created,
    }
}

/// The signer's usable user ID for the sender address; `None` unless the message has exactly
/// one `From` mailbox and that has an address. With several, the reader would show one and
/// the signature could belong to another; a mailbox without address is only a display name.
fn matching_user_id<'verdict>(
    verdict: &'verdict SignatureVerdict,
    senders: &[String],
) -> Option<&'verdict UserId> {
    let [sender] = senders else {
        return None;
    };
    if sender.is_empty() {
        return None;
    }
    verdict
        .signer_user_ids
        .iter()
        .filter(|user_id| {
            user_id.email.eq_ignore_ascii_case(sender) && !user_id.validity.is_unusable()
        })
        .max_by_key(|user_id| user_id.validity.is_verified())
}

fn level_and_reason(
    verdict: &SignatureVerdict,
    sender_user_id: Option<&UserId>,
    covers_whole_message: bool,
) -> (SignatureLevel, String) {
    let warning = |reason: &str| (SignatureLevel::Warning, reason.to_owned());
    match verdict.status {
        SignatureStatus::Bad => (
            SignatureLevel::Invalid,
            "The signature is broken: the message was changed after it was signed.".to_owned(),
        ),
        SignatureStatus::RevokedKey => (
            SignatureLevel::Invalid,
            "Signed with a key its owner has revoked.".to_owned(),
        ),
        SignatureStatus::Error => (
            SignatureLevel::Invalid,
            format!(
                "The signature could not be checked (gpg error {}).",
                verdict.error_code.unwrap_or_default()
            ),
        ),
        SignatureStatus::UnknownKey => warning(
            "Signed with a key that is not in your keyring, so the signature cannot be checked.",
        ),
        SignatureStatus::ExpiredSignature => warning("The signature has expired."),
        SignatureStatus::ExpiredKey => warning("Signed with a key that has expired since."),
        SignatureStatus::Good => good_signature(sender_user_id, covers_whole_message),
    }
}

fn good_signature(
    sender_user_id: Option<&UserId>,
    covers_whole_message: bool,
) -> (SignatureLevel, String) {
    let warning = |reason: &str| (SignatureLevel::Warning, reason.to_owned());
    match sender_user_id {
        None => warning("Good signature, but the key does not belong to the sender address."),
        Some(_) if !covers_whole_message => warning(
            "Good signature, but it covers only part of the message; the rest is not signed.",
        ),
        Some(user_id) if !user_id.validity.is_verified() => {
            warning("Good signature by a key you have not verified.")
        }
        Some(_) => (
            SignatureLevel::Verified,
            "Good signature by the sender's verified key.".to_owned(),
        ),
    }
}

/// The verdict when checking the signature failed altogether.
pub(crate) fn failed_check(error: &GpgError) -> SignatureSummary {
    let level = match error {
        // Nothing about the message; gpg is just not usable here.
        GpgError::NotFound | GpgError::Launch(_) | GpgError::TimedOut => SignatureLevel::Warning,
        _ => SignatureLevel::Invalid,
    };
    SignatureSummary {
        level,
        reason: format!("The signature could not be checked: {error}."),
        signer: None,
        sender: None,
        fingerprint: None,
        created: None,
    }
}

/// Why an encrypted message stays locked, for people.
pub(crate) fn locked_reason(error: &GpgError) -> String {
    match error {
        GpgError::PassphraseNeeded => {
            "It is encrypted to your key, whose passphrase is needed to decrypt it.".to_owned()
        }
        GpgError::NoSecretKey(_) => {
            "This message is not encrypted to any of your secret keys.".to_owned()
        }
        GpgError::IntegrityCheckFailed => "This message is not integrity protected or was \
             modified; Hermod does not show its content."
            .to_owned(),
        other => format!("The message could not be decrypted: {other}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_gpg::Validity;

    fn verdict(status: SignatureStatus, email: &str, validity: Validity) -> SignatureVerdict {
        SignatureVerdict {
            status,
            key_id: "1111222233334444".to_owned(),
            signer_fingerprint: Some("SUB".to_owned()),
            primary_fingerprint: Some("PRIMARY".to_owned()),
            user_id: Some(format!("Ann <{email}>")),
            signer_user_ids: vec![UserId {
                text: format!("Ann <{email}>"),
                email: email.to_owned(),
                validity,
            }],
            trust: None,
            trust_error: None,
            issuer: None,
            revocation_checked: false,
            created: Some(1),
            error_code: None,
        }
    }

    fn level(verdicts: &[SignatureVerdict], senders: &[&str], whole: bool) -> SignatureLevel {
        let senders: Vec<String> = senders.iter().map(|&text| text.to_owned()).collect();
        signature_summary(verdicts, &senders, whole).level
    }

    #[test]
    fn green_needs_a_verified_key_of_the_single_sender_over_the_whole_message() {
        let good = verdict(SignatureStatus::Good, "ann@example.org", Validity::Full);
        assert_eq!(
            level(std::slice::from_ref(&good), &["Ann@Example.org"], true),
            SignatureLevel::Verified
        );
        assert_eq!(
            level(std::slice::from_ref(&good), &["ann@example.org"], false),
            SignatureLevel::Warning
        );
        assert_eq!(
            level(std::slice::from_ref(&good), &["eve@example.org"], true),
            SignatureLevel::Warning
        );
        assert_eq!(
            level(
                std::slice::from_ref(&good),
                &["ann@example.org", "eve@example.org"],
                true
            ),
            SignatureLevel::Warning
        );
        // An address-less mailbox beside the signer's, or alone, is never vouched for.
        assert_eq!(
            level(std::slice::from_ref(&good), &["", "ann@example.org"], true),
            SignatureLevel::Warning
        );
        let nameless = verdict(SignatureStatus::Good, "", Validity::Full);
        assert_eq!(level(&[nameless], &[""], true), SignatureLevel::Warning);
        let summary = signature_summary(
            std::slice::from_ref(&good),
            &["Ann@Example.org".to_owned()],
            true,
        );
        assert_eq!(summary.sender.as_deref(), Some("Ann@Example.org"));
        assert_eq!(level(&[good], &[], true), SignatureLevel::Warning);
        let unverified = verdict(SignatureStatus::Good, "ann@example.org", Validity::Unknown);
        assert_eq!(
            level(&[unverified], &["ann@example.org"], true),
            SignatureLevel::Warning
        );
    }

    #[test]
    fn a_revoked_user_id_does_not_match_the_sender() {
        let revoked = verdict(SignatureStatus::Good, "ann@example.org", Validity::Revoked);
        let summary = signature_summary(&[revoked], &["ann@example.org".to_owned()], true);
        assert_eq!(summary.level, SignatureLevel::Warning);
        assert!(
            summary.reason.contains("does not belong"),
            "{}",
            summary.reason
        );
    }

    #[test]
    fn bad_revoked_and_failed_signatures_are_red_even_next_to_a_good_one() {
        let good = verdict(SignatureStatus::Good, "ann@example.org", Validity::Full);
        for status in [
            SignatureStatus::Bad,
            SignatureStatus::RevokedKey,
            SignatureStatus::Error,
        ] {
            let other = verdict(status, "ann@example.org", Validity::Full);
            assert_eq!(
                level(&[good.clone(), other], &["ann@example.org"], true),
                SignatureLevel::Invalid
            );
        }
        assert_eq!(
            level(&[], &["ann@example.org"], true),
            SignatureLevel::Invalid
        );
    }

    #[test]
    fn unknown_and_expired_keys_are_yellow() {
        for status in [
            SignatureStatus::UnknownKey,
            SignatureStatus::ExpiredKey,
            SignatureStatus::ExpiredSignature,
        ] {
            let checked = verdict(status, "ann@example.org", Validity::Full);
            assert_eq!(
                level(&[checked], &["ann@example.org"], true),
                SignatureLevel::Warning
            );
        }
    }

    #[test]
    fn the_summary_names_the_matching_user_id_and_the_primary_key() {
        let good = verdict(SignatureStatus::Good, "ann@example.org", Validity::Full);
        let summary = signature_summary(&[good], &["ann@example.org".to_owned()], true);
        assert_eq!(summary.signer.as_deref(), Some("Ann <ann@example.org>"));
        assert_eq!(summary.fingerprint.as_deref(), Some("PRIMARY"));
    }
}
