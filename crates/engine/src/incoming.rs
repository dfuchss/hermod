//! The verdict of incoming mail, for both schemes: signatures checked over the exact received
//! bytes, a message encrypted as a whole decrypted for the reader, an S/MIME opaque signature
//! verified and its content unwrapped.
//!
//! Rules: only a message that is encrypted (or opaque-signed) as a whole is unwrapped (EFAIL);
//! the plaintext is never written to the store, the blob store or the search index. A good
//! S/MIME signature pins the signer's certificate for the sender address when the address has
//! no S/MIME pin yet and that certificate is the one mail to the address would be encrypted to.

use hermod_gpg::{
    CryptoBackend, GpgError, PassphrasePrompt, RecipientRequest, Resolution, SignatureVerdict,
};
use hermod_mime::{SignedData, Wrapped, WrappedKind};
use hermod_protocol::{
    EncryptionSummary, MessageSecurity, ProtectionScheme, SignatureLevel, SignatureSummary,
};

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::schemes::SchemeBackend;
use crate::security::{failed_check, locked_reason, signature_summary};

/// The verdict of a message and, if it was unwrapped, its content prepared for the reader.
type Checked = (MessageSecurity, Option<hermod_mime::DisplayMessage>);

/// What a message carries: who sent it and which account's policy checks it.
struct Origin<'a> {
    senders: Vec<String>,
    config: Option<&'a AccountConfig>,
}

impl<C: Connector> Engine<C> {
    /// The verdict of `raw` and, for a message encrypted or opaque-signed as a whole that
    /// could be unwrapped, its content prepared for the reader; `config` is the account the
    /// message is in (its S/MIME revocation policy).
    pub(crate) async fn message_security(
        &self,
        raw: &[u8],
        prompt: PassphrasePrompt,
        config: Option<&AccountConfig>,
    ) -> Result<Checked, Error> {
        let structure = hermod_mime::security_structure(raw);
        let origin = Origin {
            senders: hermod_mime::sender_addresses(raw),
            config,
        };
        if let Some(wrapped) = structure.wrapped {
            return self.unwrap_for_reader(&wrapped, &origin, prompt).await;
        }
        let signature = match structure.signed {
            Some(signed) => Some(self.check_signature(&signed, &origin).await),
            None => None,
        };
        let encryption = if structure.encrypted_elsewhere {
            EncryptionSummary::NotAutomatic
        } else {
            EncryptionSummary::None
        };
        Ok((
            MessageSecurity {
                encryption_scheme: None,
                signature,
                encryption,
            },
            None,
        ))
    }

    /// The verdict of the message `raw` (e.g. a `.eml` file) as the reader would show it, with
    /// `account`'s policy; never asks for a passphrase and stores nothing.
    pub async fn check_message(
        &self,
        raw: &[u8],
        account: Option<&hermod_core::AccountId>,
    ) -> Result<MessageSecurity, Error> {
        let config = account.map(|account| self.account(account)).transpose()?;
        let (security, _) = self
            .message_security(raw, PassphrasePrompt::Never, config.as_ref())
            .await?;
        Ok(security)
    }

    async fn unwrap_for_reader(
        &self,
        wrapped: &Wrapped,
        origin: &Origin<'_>,
        prompt: PassphrasePrompt,
    ) -> Result<Checked, Error> {
        match wrapped.kind {
            WrappedKind::OpenPgpEncrypted | WrappedKind::SmimeEnveloped => {
                self.decrypt_for_reader(wrapped, origin, prompt).await
            }
            WrappedKind::SmimeSigned => self.opaque_for_reader(&wrapped.data, origin).await,
            // No smime-type: signed-data if gpgsm verifies it, else try to decrypt it.
            WrappedKind::SmimeUnknown => {
                match self.opaque_for_reader(&wrapped.data, origin).await {
                    Ok(checked) if checked.1.is_some() => Ok(checked),
                    _ => self.decrypt_for_reader(wrapped, origin, prompt).await,
                }
            }
        }
    }

    /// Verifies an S/MIME opaque signature (signed-data) and unwraps the content it signed;
    /// no content if gpgsm found no signature.
    async fn opaque_for_reader(&self, data: &[u8], origin: &Origin<'_>) -> Result<Checked, Error> {
        let not_unwrapped = |signature| {
            Ok((
                MessageSecurity {
                    encryption_scheme: None,
                    signature: Some(signature),
                    encryption: EncryptionSummary::None,
                },
                None,
            ))
        };
        let Ok(SchemeBackend::Smime(backend)) =
            self.scheme_backend(ProtectionScheme::Smime, origin.config)
        else {
            let missing = failed_check(ProtectionScheme::Smime, &GpgError::GpgsmNotFound);
            return not_unwrapped(missing);
        };
        let (signed_content, verdicts) = match backend.verify_opaque(data).await {
            Ok(verified) if !verified.1.is_empty() => verified,
            Ok(_) => {
                return not_unwrapped(failed_check(
                    ProtectionScheme::Smime,
                    &GpgError::NoSignature,
                ));
            }
            Err(error) => return not_unwrapped(failed_check(ProtectionScheme::Smime, &error)),
        };
        // The signed content is the whole message (its headers are the outer ones).
        let summary = signature_summary(ProtectionScheme::Smime, &verdicts, &origin.senders, true);
        self.pin_verified_signer(&summary, &origin.senders).await;
        let security = MessageSecurity {
            encryption_scheme: None,
            signature: Some(summary),
            encryption: EncryptionSummary::None,
        };
        Ok((security, Some(display(signed_content).await?)))
    }

    async fn check_signature(&self, signed: &SignedData, origin: &Origin<'_>) -> SignatureSummary {
        let missing = match signed.scheme {
            ProtectionScheme::OpenPgp => GpgError::NotFound,
            ProtectionScheme::Smime => GpgError::GpgsmNotFound,
        };
        let Ok(backend) = self.scheme_backend(signed.scheme, origin.config) else {
            return failed_check(signed.scheme, &missing);
        };
        let summary = match backend
            .verify_detached(&signed.signed, &signed.signature)
            .await
        {
            Ok(verdicts) => signature_summary(
                signed.scheme,
                &verdicts,
                &origin.senders,
                signed.covers_whole_message,
            ),
            Err(error) => failed_check(signed.scheme, &error),
        };
        self.pin_verified_signer(&summary, &origin.senders).await;
        summary
    }

    async fn decrypt_for_reader(
        &self,
        wrapped: &Wrapped,
        origin: &Origin<'_>,
        prompt: PassphrasePrompt,
    ) -> Result<Checked, Error> {
        let scheme = wrapped.kind.scheme();
        let locked = |reason: String, needs_passphrase: bool| MessageSecurity {
            encryption_scheme: Some(scheme),
            signature: None,
            encryption: EncryptionSummary::Locked {
                reason,
                needs_passphrase,
            },
        };
        let backend = match self.scheme_backend(scheme, origin.config) {
            Ok(backend) => backend,
            Err(error) => return Ok((locked(error.to_string(), false), None)),
        };
        let decrypted = match backend.decrypt(&wrapped.data, prompt).await {
            Ok(decrypted) => decrypted,
            Err(error) => {
                let needs_passphrase = error == GpgError::PassphraseNeeded;
                return Ok((locked(locked_reason(&error), needs_passphrase), None));
            }
        };
        let (signature, shown) = self
            .inner_signature(scheme, decrypted.plaintext, &decrypted.signatures, origin)
            .await?;
        let security = MessageSecurity {
            encryption_scheme: Some(scheme),
            signature,
            encryption: EncryptionSummary::Decrypted,
        };
        Ok((security, Some(display(shown).await?)))
    }

    /// The signature of decrypted content and the content to show: a `multipart/signed`
    /// inside (RFC 3156 6.1, RFC 8551 3.7), an S/MIME opaque signature inside (its content is
    /// shown), or a signature in the encrypted data itself (`OpenPGP`, RFC 3156 6.2).
    async fn inner_signature(
        &self,
        scheme: ProtectionScheme,
        plaintext: Vec<u8>,
        combined: &[SignatureVerdict],
        origin: &Origin<'_>,
    ) -> Result<(Option<SignatureSummary>, Vec<u8>), Error> {
        let inner = hermod_mime::security_structure(&plaintext);
        if let Some(signed) = inner.signed {
            return Ok((Some(self.check_signature(&signed, origin).await), plaintext));
        }
        let opaque = inner.wrapped.filter(|wrapped| {
            scheme == ProtectionScheme::Smime
                && matches!(
                    wrapped.kind,
                    WrappedKind::SmimeSigned | WrappedKind::SmimeUnknown
                )
        });
        if let (Some(opaque), Ok(SchemeBackend::Smime(backend))) =
            (opaque, self.scheme_backend(scheme, origin.config))
        {
            return Ok(match backend.verify_opaque(&opaque.data).await {
                Ok((signed_content, verdicts)) if !verdicts.is_empty() => {
                    let summary = signature_summary(scheme, &verdicts, &origin.senders, true);
                    self.pin_verified_signer(&summary, &origin.senders).await;
                    (Some(summary), signed_content)
                }
                Ok(_) => (None, plaintext),
                Err(error) => (Some(failed_check(scheme, &error)), plaintext),
            });
        }
        let summary = (!combined.is_empty())
            .then(|| signature_summary(scheme, combined, &origin.senders, true));
        Ok((summary, plaintext))
    }

    /// Pins the certificate of a green S/MIME signature for the sender address if the address
    /// has no S/MIME pin and mail to it would be encrypted to exactly this certificate (a
    /// signing-only certificate is not pinned). A pin that cannot be stored does not change
    /// the verdict.
    async fn pin_verified_signer(&self, summary: &SignatureSummary, senders: &[String]) {
        self.try_pin_verified_signer(summary, senders).await.ok();
    }

    async fn try_pin_verified_signer(
        &self,
        summary: &SignatureSummary,
        senders: &[String],
    ) -> Result<(), Error> {
        let (ProtectionScheme::Smime, SignatureLevel::Verified, Some(fingerprint), [sender]) =
            (summary.scheme, summary.level, &summary.fingerprint, senders)
        else {
            return Ok(());
        };
        let scheme = ProtectionScheme::Smime;
        let address = sender.clone();
        let pinned = self
            .store
            .run(move |store| store.pinned_key(scheme, &address))
            .await?;
        if pinned.is_some() {
            return Ok(());
        }
        let backend = self.scheme_backend(scheme, None)?;
        let request = RecipientRequest {
            address: sender.clone(),
            pinned: None,
        };
        let resolved = backend.resolve_recipients(&[request]).await?;
        let Some(Resolution::Resolved(key)) = resolved.into_iter().next().map(|r| r.resolution)
        else {
            return Ok(());
        };
        if !key.fingerprint.as_str().eq_ignore_ascii_case(fingerprint) {
            return Ok(());
        }
        let address = sender.clone();
        self.store
            .run(move |store| store.pin_key(scheme, &address, key.fingerprint.as_str()))
            .await
    }
}

/// `content` prepared for the reader (off the async runtime).
async fn display(content: Vec<u8>) -> Result<hermod_mime::DisplayMessage, Error> {
    tokio::task::spawn_blocking(move || hermod_mime::display(&content))
        .await
        .map_err(|error| Error::StoreTask(error.to_string()))
}
