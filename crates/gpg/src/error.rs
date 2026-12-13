//! Errors of the gpg layer.

use serde::{Deserialize, Serialize};

/// A recipient or signer gpg refused (`INV_RECP` / `INV_SGNR`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidKey {
    /// gpg's reason code (1 = not found, 4 = revoked, 5 = expired, ...).
    pub reason: u32,
    /// The key specification gpg was given.
    pub spec: String,
}

impl InvalidKey {
    pub fn reason_text(&self) -> &'static str {
        match self.reason {
            1 => "not found",
            2 => "ambiguous specification",
            3 => "wrong key usage",
            4 => "key revoked",
            5 => "key expired",
            9 => "not a secret key",
            10 => "key not trusted",
            13 => "key disabled",
            _ => "unusable key",
        }
    }
}

fn describe(keys: &[InvalidKey]) -> String {
    keys.iter()
        .map(|key| format!("{} ({})", key.spec, key.reason_text()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Everything that can go wrong when Hermod calls gpg.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GpgError {
    #[error("GnuPG (gpg) was not found")]
    NotFound,
    #[error("GnuPG's gpgsm (for S/MIME) was not found")]
    GpgsmNotFound,
    /// A configured program built for MSYS or Cygwin ([`crate::is_posix_runtime_build`]).
    #[error(
        "{} is built for MSYS or Cygwin (such as the GnuPG of Git for Windows) and does not use your GnuPG home; choose the gpg of Gpg4win",
        .0.display()
    )]
    PosixRuntimeBuild(std::path::PathBuf),
    /// A configured Chocolatey launcher ([`crate::is_chocolatey_shim`]).
    #[error(
        "{} is a Chocolatey launcher, which starts GnuPG as another process; choose the program itself, in the bin directory of GnuPG (Gpg4win)",
        .0.display()
    )]
    ChocolateyShim(std::path::PathBuf),
    #[error("GnuPG {required} or newer is required, found {found}")]
    TooOld {
        required: &'static str,
        found: String,
    },
    /// S/MIME (CMS) names every recipient's certificate in the message; Bcc recipients get a
    /// copy of their own instead.
    #[error("S/MIME cannot hide recipients")]
    CannotHideRecipients,
    #[error("could not run gpg: {0}")]
    Launch(String),
    #[error("gpg did not finish in time and was stopped")]
    TimedOut,
    #[error("gpg produced more output than allowed and was stopped")]
    OutputTooLarge,
    /// The secret key needs a passphrase, but asking for it was not allowed (or it was cancelled).
    #[error("a passphrase is needed")]
    PassphraseNeeded,
    #[error("not a valid fingerprint: {0}")]
    InvalidFingerprint(String),
    #[error("not a valid email address: {0}")]
    InvalidEmail(String),
    #[error("not a valid name for a key: {0}")]
    InvalidUserId(String),
    #[error("no recipients given")]
    NoRecipients,
    #[error("invalid recipients: {}", describe(.0))]
    InvalidRecipients(Vec<InvalidKey>),
    #[error("invalid signing key: {}", describe(.0))]
    InvalidSigner(Vec<InvalidKey>),
    /// The certificate's chain does not lead to a root in the trustlist (or it expired or was
    /// revoked); trusting a root is the user's explicit step, never a side effect.
    #[error("the certificate {0} is not issued by a CA you trust")]
    UntrustedCertificate(String),
    #[error("no secret key to decrypt (encrypted to {})", .0.join(", "))]
    NoSecretKey(Vec<String>),
    #[error("the message is not integrity protected or was modified; it was not decrypted")]
    IntegrityCheckFailed,
    #[error("the data is not encrypted")]
    NotEncrypted,
    #[error("no signature found")]
    NoSignature,
    #[error("decryption failed: {0}")]
    DecryptionFailed(String),
    #[error("gpg failed: {0}")]
    Failed(String),
}
