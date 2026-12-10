//! The backend of each protection scheme behind one type: `OpenPGP` through gpg, S/MIME
//! through gpgsm. The engine's signing, encryption, key and verdict code is written once
//! against [`CryptoBackend`] and dispatches here.

use hermod_gpg::{
    CryptoBackend, Decrypted, DetachedSignature, EncryptRequest, ExternalKey, Fingerprint,
    GpgBackend, GpgError, GpgsmBackend, ImportSummary, Key, PassphrasePrompt, RecipientRequest,
    RecipientResolution, SignatureVerdict,
};
use hermod_protocol::ProtectionScheme;

/// gpg or gpgsm, ready for one scheme (for S/MIME with the account's revocation policy).
#[derive(Debug, Clone)]
pub(crate) enum SchemeBackend {
    OpenPgp(GpgBackend),
    Smime(GpgsmBackend),
}

impl SchemeBackend {
    pub(crate) fn scheme(&self) -> ProtectionScheme {
        match self {
            Self::OpenPgp(_) => ProtectionScheme::OpenPgp,
            Self::Smime(_) => ProtectionScheme::Smime,
        }
    }
}

impl CryptoBackend for SchemeBackend {
    async fn sign_detached(
        &self,
        data: &[u8],
        signer: &Fingerprint,
        prompt: PassphrasePrompt,
    ) -> Result<DetachedSignature, GpgError> {
        match self {
            Self::OpenPgp(backend) => backend.sign_detached(data, signer, prompt).await,
            Self::Smime(backend) => backend.sign_detached(data, signer, prompt).await,
        }
    }

    async fn encrypt(&self, data: &[u8], request: &EncryptRequest) -> Result<Vec<u8>, GpgError> {
        match self {
            Self::OpenPgp(backend) => backend.encrypt(data, request).await,
            Self::Smime(backend) => backend.encrypt(data, request).await,
        }
    }

    async fn decrypt(&self, data: &[u8], prompt: PassphrasePrompt) -> Result<Decrypted, GpgError> {
        match self {
            Self::OpenPgp(backend) => backend.decrypt(data, prompt).await,
            Self::Smime(backend) => backend.decrypt(data, prompt).await,
        }
    }

    async fn verify_detached(
        &self,
        data: &[u8],
        signature: &[u8],
    ) -> Result<Vec<SignatureVerdict>, GpgError> {
        match self {
            Self::OpenPgp(backend) => backend.verify_detached(data, signature).await,
            Self::Smime(backend) => backend.verify_detached(data, signature).await,
        }
    }

    async fn resolve_recipients(
        &self,
        requests: &[RecipientRequest],
    ) -> Result<Vec<RecipientResolution>, GpgError> {
        match self {
            Self::OpenPgp(backend) => backend.resolve_recipients(requests).await,
            Self::Smime(backend) => backend.resolve_recipients(requests).await,
        }
    }

    async fn locate_external(&self, email: &str) -> Result<Vec<ExternalKey>, GpgError> {
        match self {
            Self::OpenPgp(backend) => backend.locate_external(email).await,
            Self::Smime(backend) => backend.locate_external(email).await,
        }
    }

    async fn import(&self, keys: &[u8]) -> Result<ImportSummary, GpgError> {
        match self {
            Self::OpenPgp(backend) => backend.import(keys).await,
            Self::Smime(backend) => backend.import(keys).await,
        }
    }

    async fn list_keys(&self, secret: bool) -> Result<Vec<Key>, GpgError> {
        match self {
            Self::OpenPgp(backend) => backend.list_keys(secret).await,
            Self::Smime(backend) => backend.list_keys(secret).await,
        }
    }
}
