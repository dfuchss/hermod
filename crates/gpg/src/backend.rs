//! The crypto backend interface the engine uses (`OpenPGP` via gpg, S/MIME via gpgsm).

use std::future::Future;

use serde::{Deserialize, Serialize};

use crate::GpgError;
use crate::keys::{Fingerprint, Key};
use crate::resolution::{RecipientRequest, RecipientResolution};
use crate::verdict::SignatureVerdict;

/// Whether gpg may ask for a passphrase (pinentry). Background work uses [`Self::Never`]: gpg
/// then fails at once with [`GpgError::PassphraseNeeded`] unless the agent has it cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PassphrasePrompt {
    Allow,
    Never,
}

/// A detached signature: ASCII armor (`OpenPGP`) or DER (S/MIME, CMS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachedSignature {
    pub signature: Vec<u8>,
    /// The `micalg` parameter: `pgp-sha256` (RFC 3156) or `sha-256` (RFC 8551).
    pub micalg: String,
}

/// What to encrypt to (and optionally sign with). Recipients are fingerprints the caller
/// resolved with [`CryptoBackend::resolve_recipients`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptRequest {
    pub recipients: Vec<Fingerprint>,
    /// Recipients whose key IDs are left out of the message (`--hidden-recipient`, key ID 0),
    /// for Bcc: other recipients cannot see who they are, only that someone else can read it.
    pub hidden_recipients: Vec<Fingerprint>,
    /// The sender's own key, so the sent copy stays readable; `None` without one (the sent
    /// copy is then readable by the recipients only).
    pub encrypt_to_self: Option<Fingerprint>,
    /// Also sign with this key (sign+encrypt).
    pub signer: Option<Fingerprint>,
    pub prompt: PassphrasePrompt,
}

impl EncryptRequest {
    /// The recipients named in the message, the sender's own key (if any) last; each key once
    /// (a draft is encrypted to the sender only).
    pub(crate) fn visible_recipients(&self) -> Vec<&Fingerprint> {
        let mut keys: Vec<&Fingerprint> = Vec::new();
        for key in self.recipients.iter().chain(&self.encrypt_to_self) {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    }
}

/// A decrypted message. Only returned when decryption verifiably succeeded; `OpenPGP` data
/// also needs integrity protection (MDC or AEAD), S/MIME `EnvelopedData` has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decrypted {
    pub plaintext: Vec<u8>,
    /// The ciphertext was integrity protected (`OpenPGP` MDC or AEAD, S/MIME
    /// `AuthEnvelopedData`). Without it, anyone on the way may have changed the plaintext
    /// blindly (CBC gadgets, EFAIL): such content must not be rendered as HTML nor load
    /// anything.
    pub integrity_protected: bool,
    /// Signatures inside the encrypted data (sign+encrypt); empty if it was not signed.
    pub signatures: Vec<SignatureVerdict>,
    /// Key IDs the message was encrypted to.
    pub encrypted_to: Vec<String>,
}

/// A key found outside the keyring (WKD, keyserver); not imported yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalKey {
    pub key: Key,
    /// The key, ASCII-armored, ready for [`CryptoBackend::import`].
    pub armored: Vec<u8>,
}

/// What an import changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSummary {
    /// Fingerprints of the keys imported or updated.
    pub fingerprints: Vec<String>,
    pub considered: u64,
    pub imported: u64,
    pub unchanged: u64,
}

/// Signing, encryption and key handling for mail.
pub trait CryptoBackend: Send + Sync {
    fn sign_detached(
        &self,
        data: &[u8],
        signer: &Fingerprint,
        prompt: PassphrasePrompt,
    ) -> impl Future<Output = Result<DetachedSignature, GpgError>> + Send;

    /// Encrypts to the recipients and the sender's own key (if the request names one); returns
    /// ASCII armor.
    fn encrypt(
        &self,
        data: &[u8],
        request: &EncryptRequest,
    ) -> impl Future<Output = Result<Vec<u8>, GpgError>> + Send;

    fn decrypt(
        &self,
        data: &[u8],
        prompt: PassphrasePrompt,
    ) -> impl Future<Output = Result<Decrypted, GpgError>> + Send;

    /// Checks a detached signature over `data`; at least one verdict or an error.
    fn verify_detached(
        &self,
        data: &[u8],
        signature: &[u8],
    ) -> impl Future<Output = Result<Vec<SignatureVerdict>, GpgError>> + Send;

    /// One key per address from the keyring, checked against the pinned fingerprints.
    fn resolve_recipients(
        &self,
        requests: &[RecipientRequest],
    ) -> impl Future<Output = Result<Vec<RecipientResolution>, GpgError>> + Send;

    /// Looks up keys for `email` on the network without touching the keyring.
    fn locate_external(
        &self,
        email: &str,
    ) -> impl Future<Output = Result<Vec<ExternalKey>, GpgError>> + Send;

    /// Imports ASCII-armored or binary keys into the keyring.
    fn import(&self, keys: &[u8]) -> impl Future<Output = Result<ImportSummary, GpgError>> + Send;

    /// Public keys (or, with `secret`, those with a secret key) that have an email address.
    fn list_keys(&self, secret: bool) -> impl Future<Output = Result<Vec<Key>, GpgError>> + Send;
}
