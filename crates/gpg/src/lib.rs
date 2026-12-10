//! `OpenPGP` for Hermod by calling the user's gpg binary (so the user's keyring, gpg-agent and
//! pinentry are used).
//!
//! The [`CryptoBackend`] trait lives here for now: it is the only crypto interface and its types
//! are gpg-shaped; S/MIME (gpgsm) will reuse [`ProcessRunner`] behind the same trait.

mod backend;
mod discovery;
mod error;
mod evaluation;
mod gpg;
mod keys;
mod resolution;
mod runner;
mod status;
mod verdict;

pub use backend::{
    CryptoBackend, Decrypted, DetachedSignature, EncryptRequest, ExternalKey, ImportSummary,
    PassphrasePrompt,
};
pub use discovery::{DiscoveryEnvironment, Platform, SystemEnvironment, candidate_paths, find_gpg};
pub use error::{GpgError, InvalidKey};
pub use gpg::{DEFAULT_TIMEOUT, GpgBackend, PROMPT_TIMEOUT};
pub use keys::{Fingerprint, Key, Subkey, UserId, Validity, email_of_user_id, parse_key_listing};
pub use resolution::{
    RecipientKey, RecipientRequest, RecipientResolution, Resolution, resolve, usable_keys,
};
pub use runner::{ProcessRunner, RunOutput};
pub use status::{StatusEvent, TrustLevel, parse_status, parse_status_line};
pub use verdict::{SignatureStatus, SignatureVerdict, signature_verdicts};
