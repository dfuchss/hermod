//! `OpenPGP` and S/MIME for Hermod by calling the user's gpg and gpgsm binaries (so the user's
//! keyring and keybox, trustlist, gpg-agent and pinentry are used).
//!
//! The [`CryptoBackend`] trait lives here: [`GpgBackend`] (`OpenPGP`) and [`GpgsmBackend`]
//! (S/MIME) implement it on the same [`ProcessRunner`] and status parser. `GnuPG` 2.4 or newer
//! is required.

mod autocrypt;
mod backend;
mod discovery;
mod error;
mod evaluation;
mod gpg;
mod gpgsm;
#[cfg(windows)]
mod input_pipe;
mod keys;
mod own_keys;
mod resolution;
mod runner;
mod status;
pub mod testing;
mod verdict;
mod version;

pub use backend::{
    CryptoBackend, Decrypted, DetachedSignature, EncryptRequest, ExternalKey, ImportSummary,
    PassphrasePrompt,
};
pub use discovery::{
    DiscoveryEnvironment, Platform, SystemEnvironment, candidate_paths, find_gpg, find_gpgsm,
    is_chocolatey_shim, is_posix_runtime_build,
};
pub use error::{GpgError, InvalidKey};
pub use gpg::{DEFAULT_TIMEOUT, GpgBackend, PROMPT_TIMEOUT};
pub use gpgsm::{GpgsmBackend, RevocationChecks};
pub use keys::{
    Fingerprint, Key, Subkey, Usage, UserId, Validity, email_of_user_id, parse_certificate_listing,
    parse_key_listing,
};
pub use own_keys::{
    NewKey, effective_expiry, expires_within, is_usable_own_key, matching_user_ids,
    own_key_candidates,
};
pub use resolution::{
    RecipientKey, RecipientRequest, RecipientResolution, Resolution, resolve, usable_keys,
};
#[cfg(windows)]
pub use runner::CREATE_NO_WINDOW;
pub use runner::{ProcessRunner, RunOutput};
pub use status::{StatusEvent, TrustLevel, parse_status, parse_status_line};
pub use verdict::{RevocationCheck, SignatureStatus, SignatureVerdict, signature_verdicts};
