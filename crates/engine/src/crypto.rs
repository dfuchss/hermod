//! `OpenPGP` in the engine: signing and encrypting outgoing mail (PGP/MIME, built by
//! hermod-mime, the crypto done by gpg through hermod-gpg), recipient keys with pinning, and the
//! verdict of incoming mail.
//!
//! Rules: only a message that is encrypted as a whole is decrypted (EFAIL); the plaintext is
//! never written to the store, the blob store or the search index; a recipient key that changed
//! or is ambiguous is never used before the user confirmed or chose it.

use std::collections::HashSet;

use hermod_gpg::{
    CryptoBackend, EncryptRequest, Fingerprint, GpgBackend, GpgError, Key, PassphrasePrompt,
    RecipientRequest, Resolution, SignatureVerdict, usable_keys,
};
use hermod_mime::{Draft, SignedData};
use hermod_protocol::{
    EncryptionSummary, FoundKey, MessageSecurity, RecipientKey, RecipientKeyState,
    RecipientKeyStatus, SenderCrypto, SignatureSummary,
};

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::security::{failed_check, locked_reason, signature_summary};

/// How an outgoing message is protected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Protection {
    pub sign: bool,
    pub encrypt: bool,
}

/// The keys one message is encrypted to.
struct EncryptionKeys {
    /// To and Cc.
    visible: Vec<Fingerprint>,
    /// Bcc: their key IDs are not written into the message.
    hidden: Vec<Fingerprint>,
    /// Addresses used without a pin so far, pinned once the message is encrypted.
    new_pins: Vec<(String, Fingerprint)>,
}

impl<C: Connector> Engine<C> {
    fn backend(&self) -> Result<&GpgBackend, Error> {
        self.crypto.as_ref().ok_or(Error::NoCrypto)
    }

    /// How the account protects new mail unless the user says otherwise (no gpg involved).
    pub fn default_protection(
        &self,
        account: &hermod_core::AccountId,
    ) -> Result<Protection, Error> {
        let openpgp = self.account(account)?.openpgp;
        Ok(Protection {
            sign: openpgp.sign_by_default,
            encrypt: openpgp.encrypt_by_default,
        })
    }

    /// The sender's key and defaults for the compose window; `problem` says why the account
    /// cannot sign or encrypt.
    pub async fn sender_crypto(
        &self,
        account: &hermod_core::AccountId,
    ) -> Result<SenderCrypto, Error> {
        let config = self.account(account)?;
        let mut crypto = SenderCrypto {
            sign_by_default: config.openpgp.sign_by_default,
            encrypt_by_default: config.openpgp.encrypt_by_default,
            ..SenderCrypto::default()
        };
        match self.own_key(&config).await {
            Ok(key) => {
                let sender = config.sender.as_ref().map(|sender| sender.email.as_str());
                crypto.user_id = sender
                    .and_then(|email| key.best_user_id_for(email))
                    .or_else(|| key.user_ids.first())
                    .map(|user_id| user_id.text.clone());
                crypto.key = Some(key.fingerprint);
            }
            Err(error) => crypto.problem = Some(error.to_string()),
        }
        Ok(crypto)
    }

    /// The own secret key of the account: the configured one, else the only usable secret key
    /// with a user ID for the sender address.
    async fn own_key(&self, config: &AccountConfig) -> Result<Key, Error> {
        let backend = self.backend()?;
        let sender = config
            .sender
            .as_ref()
            .ok_or_else(|| Error::NotSendingAccount(config.id.to_string()))?;
        let secret_keys = backend.list_keys(true).await?;
        if let Some(configured) = &config.openpgp.signing_key {
            let fingerprint = Fingerprint::parse(configured.trim())?;
            return secret_keys
                .into_iter()
                .find(|key| key.fingerprint.eq_ignore_ascii_case(fingerprint.as_str()))
                .ok_or_else(|| {
                    Error::OwnKey(format!(
                        "the signing key {fingerprint} of account {} is not a secret key in \
                         your keyring",
                        config.id
                    ))
                });
        }
        let mut candidates: Vec<Key> = secret_keys
            .into_iter()
            .filter(|key| {
                !key.validity.is_unusable()
                    && key.can_sign
                    && key.best_user_id_for(&sender.email).is_some()
            })
            .collect();
        match candidates.len() {
            1 => Ok(candidates.remove(0)),
            0 => Err(Error::OwnKey(format!(
                "no secret key with a user ID for {}; create one or set signing_key under \
                 [account.openpgp] in accounts.toml",
                sender.email
            ))),
            _ => Err(Error::OwnKey(format!(
                "several secret keys for {}; choose one with signing_key under \
                 [account.openpgp] in accounts.toml",
                sender.email
            ))),
        }
    }

    /// The encryption key situation of each address (each once, in the given order).
    pub async fn recipient_keys(
        &self,
        addresses: &[String],
    ) -> Result<Vec<RecipientKeyStatus>, Error> {
        let backend = self.backend()?;
        let requests = self.recipient_requests(addresses).await?;
        let resolutions = backend.resolve_recipients(&requests).await?;
        Ok(resolutions
            .into_iter()
            .map(|resolution| RecipientKeyStatus {
                address: resolution.address,
                state: key_state(resolution.resolution),
            })
            .collect())
    }

    async fn recipient_requests(
        &self,
        addresses: &[String],
    ) -> Result<Vec<RecipientRequest>, Error> {
        let mut seen = HashSet::new();
        let unique: Vec<String> = addresses
            .iter()
            .map(|address| address.trim().to_owned())
            .filter(|address| !address.is_empty() && seen.insert(address.to_lowercase()))
            .collect();
        self.store
            .run(move |store| {
                unique
                    .into_iter()
                    .map(|address| {
                        let pinned = store
                            .pinned_key(&address)?
                            .and_then(|pinned| Fingerprint::parse(&pinned).ok());
                        Ok(RecipientRequest { address, pinned })
                    })
                    .collect::<Result<Vec<_>, hermod_store::Error>>()
            })
            .await
    }

    /// Uses `fingerprint` for `address` from now on (the user confirmed a changed key or chose
    /// one of several); it must be a usable key with a user ID for the address.
    pub async fn pin_recipient_key(&self, address: &str, fingerprint: &str) -> Result<(), Error> {
        let backend = self.backend()?;
        let fingerprint = Fingerprint::parse(fingerprint.trim())?;
        let keys = backend.list_keys(false).await?;
        if !usable_keys(&keys, address)
            .iter()
            .any(|key| key.fingerprint == fingerprint)
        {
            return Err(Error::UnusableKey {
                address: address.to_owned(),
                fingerprint: fingerprint.to_string(),
            });
        }
        let address = address.to_owned();
        self.store
            .run(move |store| store.pin_key(&address, fingerprint.as_str()))
            .await
    }

    /// Looks up keys for `address` on the network (WKD, then the keyserver) without importing
    /// them; [`Self::import_recipient_key`] imports one the user confirmed. Only keys usable
    /// for the address are offered.
    pub async fn locate_recipient_key(&self, address: &str) -> Result<Vec<FoundKey>, Error> {
        let found = self.backend()?.locate_external(address).await?;
        let mut located = self
            .located_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(found
            .into_iter()
            .filter_map(|external| located.remember(address, external))
            .collect())
    }

    /// Imports a key [`Self::locate_recipient_key`] found for this very address (only those,
    /// never key material from elsewhere or a key found for someone else) and pins it for
    /// `address`: the user has just confirmed it.
    pub async fn import_recipient_key(
        &self,
        address: &str,
        fingerprint: &str,
    ) -> Result<(), Error> {
        let armored = self
            .located_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take(address, fingerprint)
            .ok_or_else(|| Error::UnknownFoundKey(address.to_owned()))?;
        self.backend()?.import(&armored).await?;
        self.pin_recipient_key(address, fingerprint).await
    }

    /// The signed and/or encrypted body of `draft` (a complete MIME entity). gpg may ask for
    /// the passphrase: the user is sending right now.
    pub(crate) async fn protected_body(
        &self,
        config: &AccountConfig,
        draft: &Draft,
        protection: Protection,
    ) -> Result<Vec<u8>, Error> {
        let backend = self.backend()?;
        let own_key = Fingerprint::parse(&self.own_key(config).await?.fingerprint)?;
        let keys = if protection.encrypt {
            Some(self.encryption_keys(draft).await?)
        } else {
            None
        };
        let mut body = hermod_mime::signable_body(draft);
        if protection.sign {
            let signature = backend
                .sign_detached(&body, &own_key, PassphrasePrompt::Allow)
                .await?;
            body = hermod_mime::signed_body(&body, &signature.signature, &signature.micalg);
        }
        let Some(keys) = keys else {
            return Ok(body);
        };
        let request = EncryptRequest {
            recipients: keys.visible,
            hidden_recipients: keys.hidden,
            encrypt_to_self: own_key,
            // Signed above (RFC 3156, section 6.1: the signed multipart is encrypted).
            signer: None,
            prompt: PassphrasePrompt::Allow,
        };
        let ciphertext = backend.encrypt(&body, &request).await?;
        let new_pins = keys.new_pins;
        self.store
            .run(move |store| {
                new_pins
                    .iter()
                    .try_for_each(|(address, key)| store.pin_key(address, key.as_str()))
            })
            .await?;
        Ok(hermod_mime::encrypted_body(&ciphertext))
    }

    /// One key per recipient, or an error naming every address whose key needs the user.
    async fn encryption_keys(&self, draft: &Draft) -> Result<EncryptionKeys, Error> {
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
        let requests = self.recipient_requests(&all).await?;
        let resolutions = self.backend()?.resolve_recipients(&requests).await?;
        let mut keys = EncryptionKeys {
            visible: Vec::new(),
            hidden: Vec::new(),
            new_pins: Vec::new(),
        };
        let mut problems = Vec::new();
        for (request, resolution) in requests.iter().zip(resolutions) {
            let Resolution::Resolved(key) = resolution.resolution else {
                problems.push(problem_text(&request.address, &resolution.resolution));
                continue;
            };
            if request.pinned.is_none() {
                keys.new_pins
                    .push((request.address.clone(), key.fingerprint.clone()));
            }
            let is_hidden = hidden
                .iter()
                .any(|bcc| bcc.trim().eq_ignore_ascii_case(&request.address));
            if is_hidden {
                keys.hidden.push(key.fingerprint);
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

    /// The verdict of `raw` and, for a message encrypted as a whole that could be decrypted,
    /// its decrypted content prepared for the reader.
    pub(crate) async fn message_security(
        &self,
        raw: &[u8],
        prompt: PassphrasePrompt,
    ) -> Result<(MessageSecurity, Option<hermod_mime::DisplayMessage>), Error> {
        let structure = hermod_mime::pgp_structure(raw);
        let senders = hermod_mime::sender_addresses(raw);
        if let Some(ciphertext) = structure.encrypted {
            return self.decrypt_for_reader(&ciphertext, &senders, prompt).await;
        }
        let signature = match structure.signed {
            Some(signed) => Some(self.check_signature(&signed, &senders).await),
            None => None,
        };
        let encryption = if structure.encrypted_elsewhere {
            EncryptionSummary::NotAutomatic
        } else {
            EncryptionSummary::None
        };
        Ok((
            MessageSecurity {
                signature,
                encryption,
            },
            None,
        ))
    }

    async fn check_signature(&self, signed: &SignedData, senders: &[String]) -> SignatureSummary {
        let Some(backend) = &self.crypto else {
            return failed_check(&GpgError::NotFound);
        };
        match backend
            .verify_detached(&signed.signed, &signed.signature)
            .await
        {
            Ok(verdicts) => signature_summary(&verdicts, senders, signed.covers_whole_message),
            Err(error) => failed_check(&error),
        }
    }

    async fn decrypt_for_reader(
        &self,
        ciphertext: &[u8],
        senders: &[String],
        prompt: PassphrasePrompt,
    ) -> Result<(MessageSecurity, Option<hermod_mime::DisplayMessage>), Error> {
        let locked = |reason: String, needs_passphrase: bool| MessageSecurity {
            signature: None,
            encryption: EncryptionSummary::Locked {
                reason,
                needs_passphrase,
            },
        };
        let Some(backend) = &self.crypto else {
            return Ok((locked(Error::NoCrypto.to_string(), false), None));
        };
        let decrypted = match backend.decrypt(ciphertext, prompt).await {
            Ok(decrypted) => decrypted,
            Err(error) => {
                let needs_passphrase = error == GpgError::PassphraseNeeded;
                return Ok((locked(locked_reason(&error), needs_passphrase), None));
            }
        };
        let inner = hermod_mime::pgp_structure(&decrypted.plaintext);
        let signature = self
            .inner_signature(inner.signed, &decrypted.signatures, senders)
            .await;
        let plaintext = decrypted.plaintext;
        let shown = tokio::task::spawn_blocking(move || hermod_mime::display(&plaintext))
            .await
            .map_err(|error| Error::StoreTask(error.to_string()))?;
        let security = MessageSecurity {
            signature,
            encryption: EncryptionSummary::Decrypted,
        };
        Ok((security, Some(shown)))
    }

    /// The signature of decrypted content: a `multipart/signed` inside (RFC 3156, 6.1) or a
    /// signature in the encrypted data itself (6.2).
    async fn inner_signature(
        &self,
        signed: Option<SignedData>,
        combined: &[SignatureVerdict],
        senders: &[String],
    ) -> Option<SignatureSummary> {
        match signed {
            Some(signed) => Some(self.check_signature(&signed, senders).await),
            None if !combined.is_empty() => Some(signature_summary(combined, senders, true)),
            None => None,
        }
    }
}

fn recipient_key(key: &hermod_gpg::RecipientKey) -> RecipientKey {
    RecipientKey {
        fingerprint: key.fingerprint.to_string(),
        verified: key.verified,
        created: key.created,
    }
}

fn key_state(resolution: Resolution) -> RecipientKeyState {
    match resolution {
        Resolution::Resolved(key) => RecipientKeyState::Ready {
            key: recipient_key(&key),
        },
        Resolution::KeyChanged {
            pinned,
            pinned_still_usable,
            candidate,
        } => RecipientKeyState::Changed {
            pinned: pinned.to_string(),
            pinned_still_usable,
            candidate: recipient_key(&candidate),
        },
        Resolution::Ambiguous { candidates } => RecipientKeyState::Ambiguous {
            candidates: candidates.iter().map(recipient_key).collect(),
        },
        Resolution::NoKey => RecipientKeyState::Missing,
    }
}

fn problem_text(address: &str, resolution: &Resolution) -> String {
    match resolution {
        Resolution::KeyChanged { .. } => format!("the key of {address} changed; confirm it"),
        Resolution::Ambiguous { .. } => format!("{address} has several keys; choose one"),
        Resolution::NoKey | Resolution::Resolved(_) => format!("no key for {address}"),
    }
}
