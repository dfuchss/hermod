//! The signature verdict of a message: what gpg (`OpenPGP`) or gpgsm (S/MIME) reported,
//! turned into green, yellow or red with a reason for people.
//!
//! Green needs everything: a good signature over the whole message, whose key's user ID
//! (`OpenPGP`: verified by the user's web of trust) or certificate (S/MIME: its chain leads to a
//! trusted root) is for the (single) `From` address. Anything less is yellow; a broken
//! signature, a revoked key or certificate or a failed check is red.

use hermod_gpg::{
    GpgError, RevocationCheck, SignatureStatus, SignatureVerdict, TrustLevel, UserId,
};
use hermod_protocol::{
    CertificateChain, CertificateStatus, ProtectionScheme, RevocationStatus, SignatureLevel,
    SignatureSummary,
};

/// gpg-error codes of a failed certificate chain (`TRUST_*` lines of gpgsm).
const CERT_REVOKED: u32 = 94;
const NOT_TRUSTED: u32 = 98;
const MISSING_ISSUER_CERT: u32 = 185;

/// The verdict for the signatures `scheme`'s backend reported over the signed data.
pub(crate) fn signature_summary(
    scheme: ProtectionScheme,
    verdicts: &[SignatureVerdict],
    senders: &[String],
    covers_whole_message: bool,
) -> SignatureSummary {
    match scheme {
        ProtectionScheme::OpenPgp => openpgp_summary(verdicts, senders, covers_whole_message),
        ProtectionScheme::Smime => smime_summary(verdicts, senders, covers_whole_message),
    }
}

/// The signature the verdict is about: the worst one (bad, revoked, failed), else a good one,
/// else the first.
fn chosen_verdict(verdicts: &[SignatureVerdict]) -> Option<&SignatureVerdict> {
    let worst = verdicts.iter().find(|verdict| {
        matches!(
            verdict.status,
            SignatureStatus::Bad | SignatureStatus::RevokedKey | SignatureStatus::Error
        )
    });
    worst
        .or_else(|| {
            verdicts
                .iter()
                .find(|verdict| verdict.status == SignatureStatus::Good)
        })
        .or_else(|| verdicts.first())
}

fn openpgp_summary(
    verdicts: &[SignatureVerdict],
    senders: &[String],
    covers_whole_message: bool,
) -> SignatureSummary {
    let Some(verdict) = chosen_verdict(verdicts) else {
        return failed_check(ProtectionScheme::OpenPgp, &GpgError::NoSignature);
    };
    let sender_user_id = matching_user_id(verdict, senders);
    let sender = sender_user_id.and(senders.first()).cloned();
    let (level, reason) = level_and_reason(verdict, sender_user_id, covers_whole_message);
    SignatureSummary {
        scheme: ProtectionScheme::OpenPgp,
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
        certificate: None,
        valid: holds(verdict, level),
    }
}

fn smime_summary(
    verdicts: &[SignatureVerdict],
    senders: &[String],
    covers_whole_message: bool,
) -> SignatureSummary {
    let Some(verdict) = chosen_verdict(verdicts) else {
        return failed_check(ProtectionScheme::Smime, &GpgError::NoSignature);
    };
    let sender_user_id = matching_user_id(verdict, senders);
    let sender = sender_user_id.and(senders.first()).cloned();
    let chain = chain_of(verdict);
    let (level, reason) = smime_level(verdict, chain, sender_user_id, covers_whole_message);
    let (level, reason) = capped_for_revocation(verdict, level, reason);
    SignatureSummary {
        scheme: ProtectionScheme::Smime,
        level,
        reason,
        signer: sender_user_id
            .map(|user_id| user_id.email.clone())
            .or_else(|| verdict.user_id.clone()),
        sender,
        fingerprint: verdict
            .primary_fingerprint
            .clone()
            .or_else(|| verdict.signer_fingerprint.clone())
            .or_else(|| Some(verdict.key_id.clone()).filter(|id| !id.is_empty())),
        created: verdict.created,
        certificate: Some(CertificateStatus {
            chain,
            issuer: verdict.issuer.clone(),
            revocation: revocation_status(&verdict.revocation),
        }),
        valid: holds(verdict, level),
    }
}

/// The signature itself is good (the signed data is unchanged), whatever the trust in the key.
fn holds(verdict: &SignatureVerdict, level: SignatureLevel) -> bool {
    level != SignatureLevel::Invalid
        && matches!(
            verdict.status,
            SignatureStatus::Good | SignatureStatus::ExpiredKey | SignatureStatus::ExpiredSignature
        )
}

/// A signature that would be verified is only a warning when its certificate should have been
/// checked for revocation but could not be: it may have been revoked.
fn capped_for_revocation(
    verdict: &SignatureVerdict,
    level: SignatureLevel,
    reason: String,
) -> (SignatureLevel, String) {
    if level == SignatureLevel::Verified
        && matches!(verdict.revocation, RevocationCheck::Unavailable(_))
    {
        return (
            SignatureLevel::Warning,
            "Good signature, but the certificate could not be checked for revocation (dirmngr \
             unavailable)."
                .to_owned(),
        );
    }
    (level, reason)
}

fn revocation_status(check: &RevocationCheck) -> RevocationStatus {
    match check {
        RevocationCheck::Checked => RevocationStatus::Checked,
        RevocationCheck::Off => RevocationStatus::Off,
        RevocationCheck::Unavailable(reason) => RevocationStatus::Unavailable {
            reason: reason.clone(),
        },
    }
}

/// Where the signer's certificate chain stands, from gpgsm's verdict.
fn chain_of(verdict: &SignatureVerdict) -> CertificateChain {
    match verdict.status {
        SignatureStatus::Bad | SignatureStatus::Error | SignatureStatus::UnknownKey => {
            CertificateChain::Unchecked
        }
        SignatureStatus::ExpiredKey => CertificateChain::Expired,
        SignatureStatus::RevokedKey => CertificateChain::Revoked,
        SignatureStatus::Good | SignatureStatus::ExpiredSignature => {
            match (verdict.trust, verdict.trust_error) {
                (_, Some(CERT_REVOKED)) => CertificateChain::Revoked,
                (Some(TrustLevel::Fully | TrustLevel::Ultimate), _) => CertificateChain::Trusted,
                _ => CertificateChain::Untrusted,
            }
        }
    }
}

fn smime_level(
    verdict: &SignatureVerdict,
    chain: CertificateChain,
    sender_user_id: Option<&UserId>,
    covers_whole_message: bool,
) -> (SignatureLevel, String) {
    let warning = |reason: &str| (SignatureLevel::Warning, reason.to_owned());
    let invalid = |reason: &str| (SignatureLevel::Invalid, reason.to_owned());
    match (verdict.status, chain) {
        (SignatureStatus::Bad, _) => {
            invalid("The signature is broken: the message was changed after it was signed.")
        }
        (SignatureStatus::Error, _) => (
            SignatureLevel::Invalid,
            format!(
                "The signature could not be checked (gpgsm error {}).",
                verdict.error_code.unwrap_or_default()
            ),
        ),
        (_, CertificateChain::Revoked) => invalid("Signed with a certificate that was revoked."),
        (SignatureStatus::UnknownKey, _) => warning(
            "The signer's certificate is neither in the message nor known, so the signature \
             cannot be checked.",
        ),
        (_, CertificateChain::Expired) => {
            warning("Good signature, but the signer's certificate has expired.")
        }
        (SignatureStatus::ExpiredSignature, _) => warning("The signature has expired."),
        (_, CertificateChain::Untrusted) => (
            SignatureLevel::Warning,
            format!(
                "Good signature, but the certificate is not issued by a CA you trust ({}).",
                untrusted_reason(verdict.trust_error)
            ),
        ),
        _ => good_smime_signature(sender_user_id, covers_whole_message),
    }
}

fn untrusted_reason(error: Option<u32>) -> String {
    match error {
        Some(NOT_TRUSTED) => "its root CA is not in your trustlist".to_owned(),
        Some(MISSING_ISSUER_CERT) => "an issuer certificate is missing".to_owned(),
        Some(code) => format!("gpgsm reports error {code} for its chain"),
        None => "its chain could not be validated".to_owned(),
    }
}

fn good_smime_signature(
    sender_user_id: Option<&UserId>,
    covers_whole_message: bool,
) -> (SignatureLevel, String) {
    let warning = |reason: &str| (SignatureLevel::Warning, reason.to_owned());
    match sender_user_id {
        None => {
            warning("Good signature, but the certificate does not belong to the sender address.")
        }
        Some(_) if !covers_whole_message => warning(
            "Good signature, but it covers only part of the message; the rest is not signed.",
        ),
        Some(_) => (
            SignatureLevel::Verified,
            "Good signature by the sender's certificate, issued by a CA you trust.".to_owned(),
        ),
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
pub(crate) fn failed_check(scheme: ProtectionScheme, error: &GpgError) -> SignatureSummary {
    let level = match error {
        // Nothing about the message; gpg or gpgsm is just not usable here.
        GpgError::NotFound
        | GpgError::GpgsmNotFound
        | GpgError::PosixRuntimeBuild(_)
        | GpgError::ChocolateyShim(_)
        | GpgError::TooOld { .. }
        | GpgError::Launch(_)
        | GpgError::TimedOut => SignatureLevel::Warning,
        _ => SignatureLevel::Invalid,
    };
    SignatureSummary {
        scheme,
        level,
        reason: format!("The signature could not be checked: {error}."),
        signer: None,
        sender: None,
        fingerprint: None,
        created: None,
        certificate: None,
        valid: false,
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
            revocation: RevocationCheck::Off,
            created: Some(1),
            error_code: None,
        }
    }

    fn level(verdicts: &[SignatureVerdict], senders: &[&str], whole: bool) -> SignatureLevel {
        let senders: Vec<String> = senders.iter().map(|&text| text.to_owned()).collect();
        signature_summary(ProtectionScheme::OpenPgp, verdicts, &senders, whole).level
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
            ProtectionScheme::OpenPgp,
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
        let summary = signature_summary(
            ProtectionScheme::OpenPgp,
            &[revoked],
            &["ann@example.org".to_owned()],
            true,
        );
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
    fn smime_reasons_read_as_one_sentence() {
        let unknown = verdict(
            SignatureStatus::UnknownKey,
            "ann@example.org",
            Validity::Full,
        );
        let summary = signature_summary(
            ProtectionScheme::Smime,
            &[unknown],
            &["ann@example.org".to_owned()],
            true,
        );
        assert!(
            summary.reason.contains("signature cannot"),
            "{}",
            summary.reason
        );
        assert!(!summary.reason.contains("  "), "{}", summary.reason);
    }

    #[test]
    fn a_trusted_certificate_that_could_not_be_checked_for_revocation_is_yellow() {
        let mut good = verdict(SignatureStatus::Good, "ann@example.org", Validity::Full);
        good.trust = Some(TrustLevel::Fully);
        let senders = ["ann@example.org".to_owned()];
        let summary = signature_summary(ProtectionScheme::Smime, &[good.clone()], &senders, true);
        assert_eq!(summary.level, SignatureLevel::Verified);
        good.revocation = RevocationCheck::Unavailable("dirmngr failed".to_owned());
        let summary = signature_summary(ProtectionScheme::Smime, &[good], &senders, true);
        assert_eq!(summary.level, SignatureLevel::Warning);
        assert!(summary.reason.contains("revocation"), "{}", summary.reason);
        assert_eq!(
            summary
                .certificate
                .map(|certificate| certificate.revocation),
            Some(RevocationStatus::Unavailable {
                reason: "dirmngr failed".to_owned()
            })
        );
    }

    #[test]
    fn the_summary_names_the_matching_user_id_and_the_primary_key() {
        let good = verdict(SignatureStatus::Good, "ann@example.org", Validity::Full);
        let summary = signature_summary(
            ProtectionScheme::OpenPgp,
            &[good],
            &["ann@example.org".to_owned()],
            true,
        );
        assert_eq!(summary.signer.as_deref(), Some("Ann <ann@example.org>"));
        assert_eq!(summary.fingerprint.as_deref(), Some("PRIMARY"));
    }
}
