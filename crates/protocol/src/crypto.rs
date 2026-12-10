//! Signing and encryption state for the UI, for both protection schemes (`OpenPGP` and
//! S/MIME): the security verdict of a message, the sender's own key or certificate and the
//! encryption key or certificate of each recipient.

use serde::{Deserialize, Serialize};

/// How mail is signed and encrypted. Key sources (keyring, Autocrypt, certificates from signed
/// mail) belong to a scheme; they are not schemes of their own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProtectionScheme {
    /// PGP/MIME (RFC 3156) through gpg.
    #[default]
    #[serde(rename = "openpgp")]
    OpenPgp,
    /// S/MIME (RFC 8551) through gpgsm.
    #[serde(rename = "smime")]
    Smime,
}

impl ProtectionScheme {
    /// The scheme's name for people.
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenPgp => "OpenPGP",
            Self::Smime => "S/MIME",
        }
    }

    /// The scheme's identifier in files and the store: `openpgp` or `smime`.
    pub fn id(self) -> &'static str {
        match self {
            Self::OpenPgp => "openpgp",
            Self::Smime => "smime",
        }
    }
}

/// Where the signer's S/MIME certificate stands: gpgsm's chain validation against the trustlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CertificateChain {
    /// The chain leads to a root in the trustlist.
    Trusted,
    /// The chain does not lead to a trusted root (unknown CA, missing issuer).
    Untrusted,
    Expired,
    Revoked,
    /// Not checked: the signature itself is broken or could not be checked.
    Unchecked,
}

/// What the reader shows about the signer's S/MIME certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateStatus {
    pub chain: CertificateChain,
    /// The certificate's issuer (distinguished name).
    pub issuer: Option<String>,
    /// The certificate was checked for revocation (CRL); false with revocation checks off,
    /// which is the default.
    pub revocation_checked: bool,
}

/// How far a signature can be trusted; the reader colours it green, yellow or red.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignatureLevel {
    /// Good signature over the whole message by a verified key whose user ID is the sender.
    Verified,
    /// Good, but something is missing: unverified or unknown key, sender mismatch, only part
    /// of the message signed, expired key.
    Warning,
    /// Bad signature (the message was changed), revoked key, or the check failed.
    Invalid,
}

/// The signature of a message as the reader shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureSummary {
    #[serde(default)]
    pub scheme: ProtectionScheme,
    pub level: SignatureLevel,
    /// Why it has this level, in one sentence for people.
    pub reason: String,
    /// The signer's user ID, e.g. `Ann <ann@example.org>`.
    pub signer: Option<String>,
    /// The message's only `From` address, if the signer's key has a user ID for it: what the
    /// verdict vouches for. The reader shows this address, not one it parsed itself.
    #[serde(default)]
    pub sender: Option<String>,
    /// Fingerprint of the signer's primary key (or the key ID if the key is unknown).
    pub fingerprint: Option<String>,
    /// When the signature was made, Unix seconds.
    pub created: Option<i64>,
    /// S/MIME only: the signer's certificate chain and revocation state.
    #[serde(default)]
    pub certificate: Option<CertificateStatus>,
}

/// Whether and how a message was encrypted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum EncryptionSummary {
    /// Not encrypted.
    #[default]
    None,
    /// Decrypted for this view only; the plaintext is never stored.
    Decrypted,
    /// Encrypted, but not decrypted (no secret key, passphrase cancelled, not integrity
    /// protected, ...); `reason` says why.
    Locked {
        reason: String,
        /// Only the passphrase of the key is missing: the reader offers to decrypt, which
        /// lets gpg ask for it. Merely selecting a message never asks.
        #[serde(default)]
        needs_passphrase: bool,
    },
    /// Contains encrypted content Hermod does not decrypt automatically: an encrypted part
    /// inside other content, or inline PGP (EFAIL protection).
    NotAutomatic,
}

/// The security verdict of a message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSecurity {
    /// The scheme of the encryption, if the message is encrypted as a whole (the signature
    /// carries its own scheme).
    #[serde(default)]
    pub encryption_scheme: Option<ProtectionScheme>,
    /// `None` if the message is not signed.
    pub signature: Option<SignatureSummary>,
    pub encryption: EncryptionSummary,
}

/// A key that can encrypt to a recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientKey {
    pub fingerprint: String,
    /// The key is verified (gpg trusts that it belongs to the address).
    pub verified: bool,
    /// Creation time, Unix seconds.
    pub created: Option<i64>,
}

/// The encryption key situation of one recipient address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum RecipientKeyState {
    /// This key is used.
    Ready { key: RecipientKey },
    /// The key differs from the one used before: sending waits until the user confirms it.
    Changed {
        pinned: String,
        pinned_still_usable: bool,
        candidate: RecipientKey,
    },
    /// Several keys and none stands out: the user must choose.
    Ambiguous { candidates: Vec<RecipientKey> },
    /// No key in the keyring; it can be looked up on the network.
    Missing,
}

/// The key situation of a recipient address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientKeyStatus {
    pub address: String,
    pub state: RecipientKeyState,
}

/// A key found on the network (WKD or keyserver), not imported yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundKey {
    pub fingerprint: String,
    pub user_ids: Vec<String>,
    pub created: Option<i64>,
    pub expires: Option<i64>,
}

/// What the compose window needs to sign and encrypt for an account with one scheme.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderCrypto {
    #[serde(default)]
    pub scheme: ProtectionScheme,
    /// The sender's own key or certificate (signs, and encrypted copies stay readable with it).
    pub key: Option<String>,
    /// Its user ID for the sender address.
    pub user_id: Option<String>,
    pub sign_by_default: bool,
    pub encrypt_by_default: bool,
    /// Why signing and encrypting are not possible (no gpg, no key, ...).
    pub problem: Option<String>,
}

/// Which scheme to use for a message to these recipients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum SchemeChoice {
    /// Use this scheme: `automatic` when the recipients' keys decided it, else the account's
    /// default (every recipient has both kinds, or none).
    Use {
        scheme: ProtectionScheme,
        automatic: bool,
    },
    /// Some recipients have only an `OpenPGP` key and others only an S/MIME certificate:
    /// Hermod does not guess, the user chooses.
    Ask {
        openpgp_only: Vec<String>,
        smime_only: Vec<String>,
    },
}
