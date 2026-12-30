//! The verdict of incoming mail, for both schemes: signatures checked over the exact received
//! bytes, a message encrypted as a whole decrypted for the reader, an S/MIME opaque signature
//! verified and its content unwrapped.
//!
//! Rules: only a message that is encrypted (or opaque-signed) as a whole is unwrapped (EFAIL);
//! the plaintext is never written to the store, the blob store or the search index. A good
//! S/MIME signature on a stored message pins the signer's certificate for the sender address
//! when the address has no S/MIME pin yet and that certificate is the one mail to the address
//! would be encrypted to.

use hermod_gpg::{
    CryptoBackend, GpgError, PassphrasePrompt, RecipientRequest, Resolution, SignatureVerdict,
};
use hermod_mime::{ProtectedHeaders, SignedData, Wrapped, WrappedKind};
use hermod_protocol::{
    EncryptionSummary, FromMismatch, HeaderProtectionSummary, MessageSecurity, ProtectionScheme,
    SignatureLevel, SignatureSummary,
};

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::schemes::SchemeBackend;
use crate::security::{failed_check, locked_reason, signature_summary};

/// The verdict of a message and what the reader may show of it.
pub(crate) struct Checked {
    pub(crate) security: MessageSecurity,
    /// The unwrapped content prepared for the reader, if it was unwrapped.
    pub(crate) shown: Option<hermod_mime::DisplayMessage>,
    /// The unwrapped content itself (a MIME entity), for its attachments and a forward: in
    /// memory only, like the rest of the plaintext.
    pub(crate) content: Option<Vec<u8>>,
    /// Protected headers (RFC 9788) that may be shown: of decrypted content, or covered by a
    /// signature that holds.
    pub(crate) protected: Option<ProtectedHeaders>,
}

impl Checked {
    fn plain(security: MessageSecurity) -> Self {
        Self {
            security,
            shown: None,
            content: None,
            protected: None,
        }
    }
}

/// What a message carries: who sent it and to whom, when, and which account's policy checks
/// it.
struct Origin<'a> {
    senders: Vec<String>,
    recipients: Vec<String>,
    date: Option<i64>,
    config: Option<&'a AccountConfig>,
    /// A message in the store (not a file the user opened): its Autocrypt gossip counts and
    /// its S/MIME signer may be pinned.
    stored: bool,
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
        self.security_of(raw, prompt, config, true).await
    }

    /// [`Self::message_security`]; `stored`: `raw` is a message in the store.
    async fn security_of(
        &self,
        raw: &[u8],
        prompt: PassphrasePrompt,
        config: Option<&AccountConfig>,
        stored: bool,
    ) -> Result<Checked, Error> {
        let structure = hermod_mime::security_structure(raw);
        let origin = Origin {
            senders: hermod_mime::sender_addresses(raw),
            recipients: hermod_mime::recipient_addresses(raw),
            date: hermod_mime::envelope_of(raw).date,
            config,
            stored,
        };
        if let Some(wrapped) = structure.wrapped {
            return self.unwrap_for_reader(&wrapped, &origin, prompt).await;
        }
        let mut protected = None;
        let signature = match structure.signed {
            Some(signed) => {
                let summary = self.check_signature(&signed, &origin).await;
                // Only a signature over the whole message that holds protects its headers.
                if signed.covers_whole_message && summary.valid {
                    protected = hermod_mime::protected_headers(&signed.signed);
                }
                Some(summary)
            }
            None => None,
        };
        let encryption = if structure.encrypted_elsewhere {
            EncryptionSummary::NotAutomatic
        } else {
            EncryptionSummary::None
        };
        Ok(Checked {
            security: MessageSecurity {
                encryption_scheme: None,
                signature,
                encryption,
                without_integrity: false,
            },
            shown: None,
            content: None,
            protected,
        })
    }

    /// The verdict of the message `raw` (e.g. a `.eml` file) as the reader would show it, with
    /// `account`'s policy; never asks for a passphrase and stores nothing.
    pub async fn check_message(
        &self,
        raw: &[u8],
        account: Option<&hermod_core::AccountId>,
    ) -> Result<MessageSecurity, Error> {
        let config = account.map(|account| self.account(account)).transpose()?;
        let checked = self
            .security_of(raw, PassphrasePrompt::Never, config.as_ref(), false)
            .await?;
        Ok(checked.security)
    }

    /// The encrypted subject of the message `raw`, whose outer subject is only a placeholder,
    /// for the compose form of an answer: decrypted without asking for the passphrase (the
    /// user just read it) and kept in memory only, like the rest of the plaintext.
    pub(crate) async fn encrypted_subject(
        &self,
        raw: &[u8],
        config: &AccountConfig,
    ) -> Option<String> {
        let outer = hermod_mime::envelope_of(raw).subject;
        if !outer.is_some_and(|subject| hermod_protocol::is_obscured_subject(&subject)) {
            return None;
        }
        let checked = self
            .security_of(raw, PassphrasePrompt::Never, Some(config), false)
            .await
            .ok()?;
        if checked.security.encryption != EncryptionSummary::Decrypted {
            return None;
        }
        match checked.protected {
            Some(protected) => protected.envelope.subject,
            None => older_subject(&checked),
        }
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
                    Ok(checked) if checked.shown.is_some() => Ok(checked),
                    _ => self.decrypt_for_reader(wrapped, origin, prompt).await,
                }
            }
        }
    }

    /// Verifies an S/MIME opaque signature (signed-data) and unwraps the content it signed;
    /// no content if gpgsm found no signature.
    async fn opaque_for_reader(&self, data: &[u8], origin: &Origin<'_>) -> Result<Checked, Error> {
        let not_unwrapped = |signature| {
            Ok(Checked::plain(MessageSecurity {
                encryption_scheme: None,
                signature: Some(signature),
                encryption: EncryptionSummary::None,
                without_integrity: false,
            }))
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
        self.pin_verified_signer(&summary, origin).await;
        let protected = summary
            .valid
            .then(|| hermod_mime::protected_headers(&signed_content))
            .flatten();
        let security = MessageSecurity {
            encryption_scheme: None,
            signature: Some(summary),
            encryption: EncryptionSummary::None,
            without_integrity: false,
        };
        Ok(Checked {
            security,
            shown: Some(display(signed_content.clone()).await?),
            content: Some(signed_content),
            protected,
        })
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
        self.pin_verified_signer(&summary, origin).await;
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
            without_integrity: false,
        };
        let backend = match self.scheme_backend(scheme, origin.config) {
            Ok(backend) => backend,
            Err(error) => return Ok(Checked::plain(locked(error.to_string(), false))),
        };
        let decrypted = match backend.decrypt(&wrapped.data, prompt).await {
            Ok(decrypted) => decrypted,
            Err(error) => {
                let needs_passphrase = error == GpgError::PassphraseNeeded;
                return Ok(Checked::plain(locked(
                    locked_reason(&error),
                    needs_passphrase,
                )));
            }
        };
        let without_integrity = !decrypted.integrity_protected;
        let (signature, shown) = self
            .inner_signature(scheme, decrypted.plaintext, &decrypted.signatures, origin)
            .await?;
        let payload = hermod_mime::payload_of(&shown).into_owned();
        // Decrypted, so its headers are the sender's, signed or not (RFC 9788, 4.3.1).
        let protected = hermod_mime::protected_headers(&payload);
        if scheme == ProtectionScheme::OpenPgp
            && signature
                .as_ref()
                .is_some_and(|signature| signature.valid && signature.sender.is_some())
        {
            self.take_gossip(&payload, protected.as_ref(), origin).await;
        }
        let security = MessageSecurity {
            encryption_scheme: Some(scheme),
            signature,
            encryption: EncryptionSummary::Decrypted,
            without_integrity,
        };
        Ok(Checked {
            security,
            shown: Some(display(shown.clone()).await?),
            content: Some(shown),
            protected,
        })
    }

    /// Takes the `Autocrypt-Gossip` of the decrypted `payload`, whose signature holds and is
    /// the sender's: only of a stored message with a `Date` that is not in the future (without
    /// one, "now" would make it newer again at every opening), and only about other
    /// recipients: never about the sender (their own header speaks for them) nor the user.
    async fn take_gossip(
        &self,
        payload: &[u8],
        protected: Option<&ProtectedHeaders>,
        origin: &Origin<'_>,
    ) {
        let Some(date) = origin
            .date
            .filter(|date| *date <= hermod_protocol::unix_now())
        else {
            return;
        };
        if !origin.stored {
            return;
        }
        let mut excluded: Vec<String> = origin.config.map_or_else(Vec::new, Self::own_addresses);
        excluded.extend(origin.senders.iter().cloned());
        let recipients = match protected {
            Some(protected) => {
                excluded.extend(protected.senders.iter().cloned());
                &protected.recipients
            }
            None => &origin.recipients,
        };
        let recipients = gossip_recipients(recipients, &excluded);
        self.record_gossip(payload, &recipients, date).await;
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
                    self.pin_verified_signer(&summary, origin).await;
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
    /// signing-only certificate is not pinned), only for a stored message: checking a file
    /// stores nothing. A pin that cannot be stored does not change the verdict.
    async fn pin_verified_signer(&self, summary: &SignatureSummary, origin: &Origin<'_>) {
        if origin.stored {
            self.try_pin_verified_signer(summary, &origin.senders)
                .await
                .ok();
        }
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
    tokio::task::spawn_blocking(move || hermod_mime::display_with_remote_images(&content))
        .await
        .map_err(|error| Error::StoreTask(error.to_string()))
}

/// The subject in the decrypted content of `checked` in the format from before RFC 9788.
fn older_subject(checked: &Checked) -> Option<String> {
    if checked.security.encryption != EncryptionSummary::Decrypted {
        return None;
    }
    let content = checked.content.as_deref()?;
    hermod_mime::older_protected_subject(&hermod_mime::payload_of(content))
}

/// Shows the protected headers of `checked` in `shown` (the outer message prepared for the
/// reader) instead of the outer ones and says how they differ. On a `From` mismatch the outer
/// `From` stays (RFC 9788, 4.4): the signature verdict and the server's checks are about it.
/// Of mail in the older format only the subject is shown, in place of a placeholder.
pub(crate) fn apply_protected_headers(
    shown: &mut hermod_mime::DisplayMessage,
    checked: &Checked,
    outer_senders: &[String],
) -> Option<HeaderProtectionSummary> {
    let signed = checked
        .security
        .signature
        .as_ref()
        .is_some_and(|signature| signature.valid);
    let obscured = shown
        .headers
        .subject
        .as_deref()
        .is_some_and(hermod_protocol::is_obscured_subject);
    let Some(protected) = checked.protected.as_ref() else {
        if !obscured {
            return None;
        }
        shown.headers.subject = Some(older_subject(checked)?);
        return Some(HeaderProtectionSummary {
            encrypted: true,
            signed,
            ..HeaderProtectionSummary::default()
        });
    };
    let decrypted = checked.security.encryption == EncryptionSummary::Decrypted;
    let encrypted = decrypted && protected.protection == hermod_mime::HeaderProtection::Cipher;
    let inner = &protected.envelope;
    let outer = shown.headers.clone();
    let mut summary = HeaderProtectionSummary {
        encrypted,
        signed,
        from_mismatch: None,
        changed: Vec::new(),
    };
    if same_addresses(&protected.senders, outer_senders) {
        shown.headers.from.clone_from(&inner.from);
    } else {
        summary.from_mismatch = Some(FromMismatch {
            outer: outer.from.clone().unwrap_or_default(),
            protected: inner.from.clone().unwrap_or_default(),
        });
    }
    let fields = [
        (
            "Subject",
            &outer.subject,
            &inner.subject,
            encrypted && obscured,
        ),
        ("To", &outer.to, &inner.to, false),
        ("Cc", &outer.cc, &inner.cc, false),
    ];
    for (name, outer_value, inner_value, expected) in fields {
        let differs =
            outer_value.as_deref().map(str::trim) != inner_value.as_deref().map(str::trim);
        if differs && !expected {
            summary.changed.push(name.to_owned());
        }
    }
    shown.headers.subject.clone_from(&inner.subject);
    shown.headers.to.clone_from(&inner.to);
    shown.headers.cc.clone_from(&inner.cc);
    Some(summary)
}

/// The `recipients` gossip may be about: all but the `excluded` addresses, compared as
/// Autocrypt keys them ([`hermod_mime::canonical_address`], so `bücher.example` is
/// `xn--bcher-kva.example`).
fn gossip_recipients(recipients: &[String], excluded: &[String]) -> Vec<String> {
    let excluded: Vec<String> = excluded
        .iter()
        .filter_map(|address| hermod_mime::canonical_address(address))
        .collect();
    recipients
        .iter()
        .filter_map(|recipient| hermod_mime::canonical_address(recipient))
        .filter(|recipient| !excluded.contains(recipient))
        .collect()
}

/// The same addresses, compared case-insensitively and in any order.
fn same_addresses(left: &[String], right: &[String]) -> bool {
    let normalized = |addresses: &[String]| {
        let mut all: Vec<String> = addresses
            .iter()
            .map(|address| address.trim().to_lowercase())
            .collect();
        all.sort();
        all.dedup();
        all
    };
    normalized(left) == normalized(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gossip_is_never_about_the_sender_or_the_user() {
        let recipients = [
            "Alice@example.org".to_owned(),
            "bob@example.org".to_owned(),
            "carol@example.org".to_owned(),
        ];
        let excluded = [
            " alice@example.org".to_owned(),
            "BOB@example.org".to_owned(),
        ];
        assert_eq!(
            gossip_recipients(&recipients, &excluded),
            ["carol@example.org"]
        );
        // The sender's domain spelled in Unicode once and as A-label once is still the sender.
        let recipients = [
            "bob@xn--bcher-kva.example".to_owned(),
            "carol@b\u{fc}cher.example".to_owned(),
        ];
        let excluded = ["Bob@B\u{fc}cher.example".to_owned()];
        assert_eq!(
            gossip_recipients(&recipients, &excluded),
            ["carol@xn--bcher-kva.example"]
        );
    }
}
