//! Turning a finished gpg run into a result or an error (the security rules live here).

use crate::GpgError;
use crate::backend::{Decrypted, ImportSummary};
use crate::error::InvalidKey;
use crate::runner::RunOutput;
use crate::status::StatusEvent;
use crate::verdict::{SignatureStatus, SignatureVerdict, signature_verdicts};

/// gpg-error codes meaning "a passphrase would have been needed": `BAD_PASSPHRASE` (11),
/// `NO_PIN_ENTRY` (85, `--pinentry-mode error`), `CANCELED` (99), `NO_PASSPHRASE` (177).
const PASSPHRASE_ERROR_CODES: [u32; 4] = [11, 85, 99, 177];

/// Log texts gpg uses when a message lacks or fails integrity protection.
const INTEGRITY_FAILURE_TEXTS: [&str; 4] = [
    "not integrity protected",
    "integrity check failed",
    "MDC check failed",
    "has been manipulated",
];

/// The most specific error the status lines explain, else `fallback`.
pub(crate) fn failure(output: &RunOutput, fallback: GpgError) -> GpgError {
    let mut invalid_signers = Vec::new();
    for event in &output.status {
        match event {
            StatusEvent::BadPassphrase | StatusEvent::MissingPassphrase => {
                return GpgError::PassphraseNeeded;
            }
            StatusEvent::Error { code, .. } | StatusEvent::Failure { code, .. }
                if PASSPHRASE_ERROR_CODES.contains(code) =>
            {
                return GpgError::PassphraseNeeded;
            }
            StatusEvent::InvSgnr { reason, spec } => invalid_signers.push(InvalidKey {
                reason: *reason,
                spec: spec.clone(),
            }),
            _ => {}
        }
    }
    if invalid_signers.is_empty() {
        fallback
    } else {
        GpgError::InvalidSigner(invalid_signers)
    }
}

pub(crate) fn invalid_recipients(output: &RunOutput) -> Vec<InvalidKey> {
    output
        .status
        .iter()
        .filter_map(|event| match event {
            StatusEvent::InvRecp { reason, spec } => Some(InvalidKey {
                reason: *reason,
                spec: spec.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// What the status lines of a decryption say (one flag per status line kind, hence the bools).
#[allow(clippy::struct_excessive_bools)]
#[derive(Default)]
struct DecryptionFacts {
    encrypted_to: Vec<String>,
    missing_secret_keys: Vec<String>,
    began: bool,
    okay: bool,
    failed: bool,
    unprotected: bool,
    /// Positive evidence of integrity protection (MDC or AEAD).
    protected: bool,
    /// An `ERROR` line once decryption began (a session-key failure for one of several
    /// recipients comes before `BEGIN_DECRYPTION` and is harmless).
    error_in_content: bool,
    plaintext_count: usize,
}

impl DecryptionFacts {
    fn collect(output: &RunOutput) -> Self {
        let mut facts = Self {
            unprotected: INTEGRITY_FAILURE_TEXTS
                .iter()
                .any(|text| output.log.contains(text)),
            ..Self::default()
        };
        for event in &output.status {
            match event {
                StatusEvent::EncTo { key_id } => facts.encrypted_to.push(key_id.clone()),
                StatusEvent::NoSeckey { key_id } => facts.missing_secret_keys.push(key_id.clone()),
                StatusEvent::BeginDecryption => facts.began = true,
                StatusEvent::DecryptionOkay => facts.okay = true,
                StatusEvent::DecryptionFailed => facts.failed = true,
                StatusEvent::DecryptionInfo {
                    mdc_method,
                    aead_algorithm,
                } => {
                    let protected = *mdc_method != 0 || *aead_algorithm != 0;
                    facts.protected |= protected;
                    facts.unprotected |= !protected;
                }
                StatusEvent::GoodMdc => facts.protected = true,
                StatusEvent::Error { location, .. } => {
                    facts.failed |= location.starts_with("decrypt");
                    facts.error_in_content |= facts.began;
                }
                StatusEvent::Plaintext { .. } => facts.plaintext_count += 1,
                _ => {}
            }
        }
        facts
    }
}

/// Applies the decryption rules: plaintext only for data that was encrypted, decrypted without
/// failure and integrity protected (MDC or AEAD).
pub(crate) fn evaluate_decryption(output: RunOutput) -> Result<Decrypted, GpgError> {
    let facts = DecryptionFacts::collect(&output);
    if !facts.began && facts.encrypted_to.is_empty() {
        let has_literal_data = output.has(|event| matches!(event, StatusEvent::Plaintext { .. }));
        return Err(if has_literal_data {
            GpgError::NotEncrypted
        } else {
            failure(&output, GpgError::DecryptionFailed(output.diagnostics()))
        });
    }
    if facts.unprotected {
        return Err(GpgError::IntegrityCheckFailed);
    }
    if facts.failed || !facts.okay {
        let mapped = failure(&output, GpgError::DecryptionFailed(output.diagnostics()));
        let no_usable_secret_key = !facts.missing_secret_keys.is_empty()
            && facts.missing_secret_keys.len() >= facts.encrypted_to.len();
        return Err(
            if mapped != GpgError::PassphraseNeeded && no_usable_secret_key {
                GpgError::NoSecretKey(facts.missing_secret_keys)
            } else {
                mapped
            },
        );
    }
    if !facts.protected {
        return Err(GpgError::IntegrityCheckFailed);
    }
    let signatures = signature_verdicts(&output.status);
    check_content(&facts, &output, &signatures)?;
    Ok(Decrypted {
        signatures,
        plaintext: output.stdout,
        integrity_protected: true,
        encrypted_to: facts.encrypted_to,
    })
}

/// Refuses decrypted content gpg did not process cleanly: several literal data packets (one
/// could hide or replace the signed one), an error while processing the content, or a failure
/// exit that a non-good signature does not explain.
fn check_content(
    facts: &DecryptionFacts,
    output: &RunOutput,
    signatures: &[SignatureVerdict],
) -> Result<(), GpgError> {
    if facts.plaintext_count > 1 {
        return Err(GpgError::DecryptionFailed(
            "the message contains more than one literal data packet".into(),
        ));
    }
    if facts.error_in_content {
        return Err(GpgError::DecryptionFailed(format!(
            "gpg reported an error while processing the content: {}",
            output.diagnostics()
        )));
    }
    let explained_by_signature = signatures
        .iter()
        .any(|signature| signature.status != SignatureStatus::Good);
    if !output.succeeded() && !explained_by_signature {
        return Err(GpgError::DecryptionFailed(output.diagnostics()));
    }
    Ok(())
}

/// What the `IMPORT_OK` and `IMPORT_RES` lines of an import say.
pub(crate) fn import_summary(output: &RunOutput) -> ImportSummary {
    let mut summary = ImportSummary::default();
    for event in &output.status {
        match event {
            StatusEvent::ImportOk { fingerprint } => {
                summary.fingerprints.push(fingerprint.clone());
            }
            StatusEvent::ImportRes {
                considered,
                imported,
                unchanged,
            } => {
                summary.considered = *considered;
                summary.imported = *imported;
                summary.unchanged = *unchanged;
            }
            _ => {}
        }
    }
    summary
}

/// The RFC 3156 `micalg` name for an `OpenPGP` hash algorithm ID.
pub(crate) fn micalg(hash_algorithm: u32) -> Option<&'static str> {
    Some(match hash_algorithm {
        2 => "pgp-sha1",
        3 => "pgp-ripemd160",
        8 => "pgp-sha256",
        9 => "pgp-sha384",
        10 => "pgp-sha512",
        11 => "pgp-sha224",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::parse_status;

    fn output(status: &str, log: &str) -> RunOutput {
        RunOutput {
            exit_code: Some(0),
            stdout: b"secret".to_vec(),
            status: parse_status(status),
            log: log.into(),
        }
    }

    #[test]
    fn a_skipped_pinentry_is_a_passphrase_error_even_with_no_seckey() {
        let run = output(
            "[GNUPG:] ENC_TO 2BE6 18 0\n[GNUPG:] NO_SECKEY 2BE6\n\
             [GNUPG:] ERROR pkdecrypt_failed 67108949\n[GNUPG:] BEGIN_DECRYPTION\n\
             [GNUPG:] DECRYPTION_FAILED\n[GNUPG:] END_DECRYPTION\n",
            "",
        );
        assert_eq!(evaluate_decryption(run), Err(GpgError::PassphraseNeeded));
    }

    #[test]
    fn a_missing_secret_key_is_reported() {
        let run = output(
            "[GNUPG:] ENC_TO 2BE6 18 0\n[GNUPG:] NO_SECKEY 2BE6\n\
             [GNUPG:] BEGIN_DECRYPTION\n[GNUPG:] DECRYPTION_FAILED\n",
            "",
        );
        assert_eq!(
            evaluate_decryption(run),
            Err(GpgError::NoSecretKey(vec!["2BE6".into()]))
        );
    }

    #[test]
    fn data_without_integrity_protection_is_refused() {
        let run = output(
            "[GNUPG:] ENC_TO 2BE6 18 0\n[GNUPG:] BEGIN_DECRYPTION\n\
             [GNUPG:] DECRYPTION_INFO 0 9 0\n[GNUPG:] DECRYPTION_OKAY\n",
            "",
        );
        assert_eq!(
            evaluate_decryption(run),
            Err(GpgError::IntegrityCheckFailed)
        );
        let run = output(
            "[GNUPG:] BEGIN_DECRYPTION\n[GNUPG:] DECRYPTION_OKAY\n",
            "gpg: WARNING: message was not integrity protected",
        );
        assert_eq!(
            evaluate_decryption(run),
            Err(GpgError::IntegrityCheckFailed)
        );
        let without_evidence = output(
            "[GNUPG:] BEGIN_DECRYPTION\n[GNUPG:] PLAINTEXT 62 0 \n[GNUPG:] DECRYPTION_OKAY\n",
            "",
        );
        assert_eq!(
            evaluate_decryption(without_evidence),
            Err(GpgError::IntegrityCheckFailed)
        );
    }

    #[test]
    fn signed_only_data_is_not_encrypted() {
        let run = output(
            "[GNUPG:] PLAINTEXT 62 0 \n[GNUPG:] GOODSIG 1 A <a@b.org>\n",
            "",
        );
        assert_eq!(evaluate_decryption(run), Err(GpgError::NotEncrypted));
    }

    #[test]
    fn a_successful_decryption_returns_plaintext_and_signatures() {
        let run = output(
            "[GNUPG:] ENC_TO 2BE6 18 0\n[GNUPG:] BEGIN_DECRYPTION\n\
             [GNUPG:] DECRYPTION_INFO 2 9 0\n[GNUPG:] PLAINTEXT 62 0 \n[GNUPG:] NEWSIG\n\
             [GNUPG:] GOODSIG 1 A <a@b.org>\n[GNUPG:] DECRYPTION_OKAY\n[GNUPG:] GOODMDC\n",
            "",
        );
        let decrypted = evaluate_decryption(run).unwrap();
        assert_eq!(decrypted.plaintext, b"secret");
        assert_eq!(decrypted.signatures.len(), 1);
        assert_eq!(decrypted.encrypted_to, ["2BE6"]);
    }

    #[test]
    fn a_second_literal_packet_with_a_processing_error_is_refused() {
        // [literal ATTACKER][one-pass sig][literal][sig] in an AEAD message (security review).
        let run = output(
            "[GNUPG:] ENC_TO 2BE6 18 0\n[GNUPG:] BEGIN_DECRYPTION\n\
             [GNUPG:] DECRYPTION_INFO 0 9 2\n[GNUPG:] PLAINTEXT 62 0 \n\
             [GNUPG:] ERROR proc_pkt.plaintext 89\n[GNUPG:] DECRYPTION_OKAY\n\
             [GNUPG:] GOODMDC\n[GNUPG:] END_DECRYPTION\n",
            "",
        );
        assert!(matches!(
            evaluate_decryption(run),
            Err(GpgError::DecryptionFailed(_))
        ));
        let run = output(
            "[GNUPG:] BEGIN_DECRYPTION\n[GNUPG:] DECRYPTION_INFO 2 9 0\n\
             [GNUPG:] PLAINTEXT 62 0 \n[GNUPG:] PLAINTEXT 62 0 \n[GNUPG:] DECRYPTION_OKAY\n",
            "",
        );
        assert!(matches!(
            evaluate_decryption(run),
            Err(GpgError::DecryptionFailed(_))
        ));
    }

    #[test]
    fn a_failure_exit_is_accepted_only_when_a_signature_explains_it() {
        let status = "[GNUPG:] ENC_TO 2BE6 18 0\n[GNUPG:] BEGIN_DECRYPTION\n\
             [GNUPG:] DECRYPTION_INFO 2 9 0\n[GNUPG:] PLAINTEXT 62 0 \n";
        let mut unexplained = output(&format!("{status}[GNUPG:] DECRYPTION_OKAY\n"), "");
        unexplained.exit_code = Some(2);
        assert!(matches!(
            evaluate_decryption(unexplained),
            Err(GpgError::DecryptionFailed(_))
        ));
        let mut bad_signature = output(
            &format!(
                "{status}[GNUPG:] NEWSIG\n[GNUPG:] BADSIG 1 A <a@b.org>\n[GNUPG:] DECRYPTION_OKAY\n"
            ),
            "",
        );
        bad_signature.exit_code = Some(1);
        let decrypted = evaluate_decryption(bad_signature).unwrap();
        assert_eq!(decrypted.signatures[0].status, SignatureStatus::Bad);
    }

    #[test]
    fn an_error_for_another_recipient_before_decryption_is_harmless() {
        let run = output(
            "[GNUPG:] ENC_TO 1111 18 0\n[GNUPG:] ENC_TO 2222 18 0\n\
             [GNUPG:] ERROR pkdecrypt_failed 67108949\n[GNUPG:] BEGIN_DECRYPTION\n\
             [GNUPG:] DECRYPTION_INFO 2 9 0\n[GNUPG:] PLAINTEXT 62 0 \n[GNUPG:] DECRYPTION_OKAY\n",
            "",
        );
        assert!(evaluate_decryption(run).is_ok());
    }

    #[test]
    fn collects_invalid_signers() {
        let run = output("[GNUPG:] INV_SGNR 9 ABCD\n", "");
        let error = failure(&run, GpgError::Failed(String::new()));
        assert_eq!(
            error,
            GpgError::InvalidSigner(vec![InvalidKey {
                reason: 9,
                spec: "ABCD".into()
            }])
        );
    }
}
