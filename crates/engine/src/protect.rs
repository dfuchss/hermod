//! Signing and encrypting outgoing mail, for both schemes: the MIME wrappers are hermod-mime's
//! (PGP/MIME, S/MIME), the crypto is gpg's or gpgsm's.
//!
//! Rules: sign, then encrypt the signed entity (RFC 3156 6.1, RFC 8551 3.7); the signed or
//! encrypted entity carries the message's header fields (RFC 9788), and an encrypted
//! message's outer subject is `[...]`. Bcc recipients
//! stay hidden: `OpenPGP` encrypts to them without key IDs; S/MIME (CMS names every
//! recipient's certificate) sends each of them a copy of their own, encrypted to them and the
//! sender only, and Sent keeps the copy for the visible recipients.
//!
//! An account without any own key of the scheme cannot sign, but can encrypt: to the
//! recipients only, so nobody else can read the message, not even the sender in Sent.

use hermod_gpg::{CryptoBackend, EncryptRequest, Fingerprint, PassphrasePrompt, Resolution};
use hermod_mime::{ComposedMessage, Draft, HeaderProtection, MessageIdentity, OuterHeaders};
use hermod_protocol::ProtectionScheme;

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::crypto::{Protection, problem_text};
use crate::engine::Engine;
use crate::error::Error;
use crate::schemes::SchemeBackend;

/// One message to queue: its body (a complete MIME entity) and who gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProtectedCopy {
    pub(crate) body: Vec<u8>,
    /// SMTP recipients; `None` for every recipient of the draft.
    pub(crate) recipients: Option<Vec<String>>,
    /// This copy goes to Sent (exactly one copy of a message does).
    pub(crate) sent_copy: bool,
}

/// The keys one message is encrypted to.
struct EncryptionKeys {
    /// The sender's own key: everything is also encrypted to it, to read it in Sent; `None`
    /// without one.
    own: Option<Fingerprint>,
    /// To and Cc.
    visible: Vec<Fingerprint>,
    /// Bcc addresses and their keys.
    hidden: Vec<(String, Fingerprint)>,
    /// Addresses used without a pin so far, pinned once the message is encrypted.
    new_pins: Vec<(String, Fingerprint)>,
    /// Keydata of Autocrypt keys among the recipients' (in no keyring).
    autocrypt: Vec<Vec<u8>>,
}

impl<C: Connector> Engine<C> {
    /// The messages to queue for `draft` (built as `composed`, which fixed its identity), each
    /// with whether it stays out of Sent: one, or for S/MIME with Bcc one per Bcc recipient.
    /// They carry the account's `Autocrypt` header; protected ones also protected headers.
    pub(crate) async fn outgoing_messages(
        &self,
        config: &AccountConfig,
        draft: &Draft,
        composed: &ComposedMessage,
        protection: Protection,
    ) -> Result<Vec<(ComposedMessage, bool)>, Error> {
        let identity = MessageIdentity {
            message_id: composed.message_id.clone(),
            date: composed.date,
        };
        let autocrypt = self.own_autocrypt_header(config).await;
        let header_protection = protection.is_protected().then_some(if protection.encrypt {
            HeaderProtection::Cipher
        } else {
            HeaderProtection::Clear
        });
        let headers = OuterHeaders {
            identity: &identity,
            protection: header_protection,
            autocrypt: autocrypt.as_deref(),
        };
        let copies = if protection.is_protected() {
            self.protected_copies(config, draft, &identity, protection)
                .await?
        } else {
            vec![everyone(hermod_mime::plain_body(draft))]
        };
        copies
            .into_iter()
            .map(|copy| {
                let recipients = copy
                    .recipients
                    .unwrap_or_else(|| composed.recipients.clone());
                let message = hermod_mime::compose_copy(draft, &copy.body, &headers, recipients)?;
                Ok((message, !copy.sent_copy))
            })
            .collect()
    }

    /// The signed and/or encrypted copies of `draft`. gpg or gpgsm may ask for the passphrase:
    /// the user is sending right now.
    async fn protected_copies(
        &self,
        config: &AccountConfig,
        draft: &Draft,
        identity: &MessageIdentity,
        protection: Protection,
    ) -> Result<Vec<ProtectedCopy>, Error> {
        let backend = self.scheme_backend(protection.scheme, Some(config))?;
        let own_key = self.sender_key(config, protection).await?;
        let keys = if protection.encrypt {
            Some(
                self.encryption_keys(&backend, draft, own_key.clone(), config)
                    .await?,
            )
        } else {
            None
        };
        let header_protection = if protection.encrypt {
            HeaderProtection::Cipher
        } else {
            HeaderProtection::Clear
        };
        let mut body = hermod_mime::protected_body(draft, identity, header_protection);
        if let (true, Some(own_key)) = (protection.sign, &own_key) {
            let signature = backend
                .sign_detached(&body, own_key, PassphrasePrompt::Allow)
                .await?;
            body = match protection.scheme {
                ProtectionScheme::OpenPgp => {
                    hermod_mime::signed_body(&body, &signature.signature, &signature.micalg)
                }
                ProtectionScheme::Smime => {
                    hermod_mime::smime_signed_body(&body, &signature.signature, &signature.micalg)
                }
            };
        }
        let Some(keys) = keys else {
            return Ok(vec![everyone(body)]);
        };
        let new_pins = keys.new_pins.clone();
        let copies = match &backend {
            SchemeBackend::OpenPgp(_) => {
                vec![everyone(self.encrypt_openpgp(&backend, &body, keys).await?)]
            }
            SchemeBackend::Smime(_) => self.encrypt_smime(&backend, draft, &body, keys).await?,
        };
        self.store
            .run(move |store| {
                new_pins.iter().try_for_each(|(address, key)| {
                    store.pin_key(protection.scheme, address, key.as_str())
                })
            })
            .await?;
        Ok(copies)
    }

    /// The sender's own key: signing needs it, encrypting uses it if there is one.
    async fn sender_key(
        &self,
        config: &AccountConfig,
        protection: Protection,
    ) -> Result<Option<Fingerprint>, Error> {
        if protection.sign {
            let key = self.own_key(config, protection.scheme).await?;
            Ok(Some(Fingerprint::parse(&key.fingerprint)?))
        } else {
            self.own_key_if_any(config, protection.scheme).await
        }
    }

    /// One `OpenPGP` message for everyone; Bcc recipients without key IDs.
    async fn encrypt_openpgp(
        &self,
        backend: &SchemeBackend,
        body: &[u8],
        keys: EncryptionKeys,
    ) -> Result<Vec<u8>, Error> {
        let request = EncryptRequest {
            recipients: keys.visible,
            hidden_recipients: keys.hidden.into_iter().map(|(_, key)| key).collect(),
            encrypt_to_self: keys.own,
            // Signed above (RFC 3156, section 6.1: the signed multipart is encrypted).
            signer: None,
            prompt: PassphrasePrompt::Allow,
        };
        let ciphertext = match backend {
            SchemeBackend::OpenPgp(gpg) if !keys.autocrypt.is_empty() => {
                gpg.encrypt_with_keys(body, &request, &keys.autocrypt)
                    .await?
            }
            _ => backend.encrypt(body, &request).await?,
        };
        Ok(hermod_mime::encrypted_body(&ciphertext))
    }

    /// One S/MIME copy for To and Cc (kept in Sent) and one per Bcc recipient; with Bcc
    /// recipients only, the first Bcc copy is the one kept in Sent.
    async fn encrypt_smime(
        &self,
        backend: &SchemeBackend,
        draft: &Draft,
        body: &[u8],
        keys: EncryptionKeys,
    ) -> Result<Vec<ProtectedCopy>, Error> {
        let own_key = keys.own;
        let encrypt = |recipients: Vec<Fingerprint>| {
            let request = EncryptRequest {
                recipients,
                hidden_recipients: Vec::new(),
                encrypt_to_self: own_key.clone(),
                signer: None,
                prompt: PassphrasePrompt::Allow,
            };
            async move {
                let enveloped = backend.encrypt(body, &request).await?;
                Ok::<_, Error>(hermod_mime::smime_enveloped_body(&enveloped))
            }
        };
        let mut copies = Vec::new();
        if !keys.visible.is_empty() {
            let hidden: Vec<&str> = keys
                .hidden
                .iter()
                .map(|(address, _)| address.as_str())
                .collect();
            copies.push(ProtectedCopy {
                body: encrypt(keys.visible).await?,
                recipients: Some(visible_recipients(draft, &hidden)),
                sent_copy: true,
            });
        }
        for (address, key) in keys.hidden {
            let sent_copy = copies.is_empty();
            copies.push(ProtectedCopy {
                body: encrypt(vec![key]).await?,
                recipients: Some(vec![address]),
                sent_copy,
            });
        }
        Ok(copies)
    }

    /// One key per recipient, or an error naming every address whose key needs the user.
    async fn encryption_keys(
        &self,
        backend: &SchemeBackend,
        draft: &Draft,
        own_key: Option<Fingerprint>,
        config: &AccountConfig,
    ) -> Result<EncryptionKeys, Error> {
        let visible: Vec<String> = draft
            .to
            .iter()
            .chain(&draft.cc)
            .map(|mailbox| mailbox.email.clone())
            .collect();
        let hidden: Vec<String> = draft
            .bcc
            .iter()
            .map(|mailbox| mailbox.email.clone())
            .filter(|bcc| !visible.iter().any(|shown| shown.eq_ignore_ascii_case(bcc)))
            .collect();
        let all: Vec<String> = visible.iter().chain(&hidden).cloned().collect();
        let requests = self.recipient_requests(backend.scheme(), &all).await?;
        let resolved = self
            .resolve_keys(backend, &requests, config.openpgp.autocrypt.enabled())
            .await?;
        let mut keys = EncryptionKeys {
            own: own_key,
            visible: Vec::new(),
            hidden: Vec::new(),
            new_pins: Vec::new(),
            autocrypt: Vec::new(),
        };
        let mut problems = Vec::new();
        for (request, resolution) in requests.iter().zip(resolved) {
            let Resolution::Resolved(key) = resolution.resolution else {
                problems.push(problem_text(&request.address, &resolution.resolution));
                continue;
            };
            keys.autocrypt.extend(resolution.keydata);
            if request.pinned.is_none() {
                keys.new_pins
                    .push((request.address.clone(), key.fingerprint.clone()));
            }
            let is_hidden = hidden
                .iter()
                .any(|bcc| bcc.trim().eq_ignore_ascii_case(&request.address));
            if is_hidden {
                keys.hidden.push((request.address.clone(), key.fingerprint));
            } else {
                keys.visible.push(key.fingerprint);
            }
        }
        if problems.is_empty() {
            Ok(keys)
        } else {
            Err(Error::RecipientKeys(problems.join("; ")))
        }
    }
}

fn everyone(body: Vec<u8>) -> ProtectedCopy {
    ProtectedCopy {
        body,
        recipients: None,
        sent_copy: true,
    }
}

/// To and Cc addresses of `draft`, each once, without the `hidden` (Bcc) ones.
fn visible_recipients(draft: &Draft, hidden: &[&str]) -> Vec<String> {
    let mut recipients: Vec<String> = Vec::new();
    for mailbox in draft.to.iter().chain(&draft.cc) {
        let email = mailbox.email.trim();
        let known = recipients
            .iter()
            .any(|known| known.eq_ignore_ascii_case(email));
        let is_hidden = hidden.iter().any(|bcc| bcc.eq_ignore_ascii_case(email));
        if !email.is_empty() && !known && !is_hidden {
            recipients.push(email.to_owned());
        }
    }
    recipients
}
