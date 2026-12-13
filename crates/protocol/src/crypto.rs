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
    /// What became of the check for revocation.
    pub revocation: RevocationStatus,
}

/// What became of the check of a signer's S/MIME certificate for revocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RevocationStatus {
    /// Checked against the CA's revocation list, and not revoked.
    Checked,
    /// Not checked: the checks are off (the default), or no CRL covers the certificate.
    Off,
    /// The checks are on but could not be made (dirmngr unavailable); `reason` says why.
    Unavailable { reason: String },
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
    /// The signature itself holds (the signed data is unchanged), whatever the trust in the
    /// key: what protected headers need to be shown as signed.
    #[serde(default)]
    pub valid: bool,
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
    /// Decrypted content without integrity protection (S/MIME `EnvelopedData`, not
    /// `AuthEnvelopedData`): anyone on the way may have changed it to leak the plaintext
    /// (EFAIL), so it is shown as text only, without HTML or remote content.
    #[serde(default)]
    pub without_integrity: bool,
}

/// Where a recipient's key comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeySource {
    /// The user's keyring (or certificate store).
    #[default]
    Keyring,
    /// The recipient's own `Autocrypt` header: opportunistic, never verified.
    Autocrypt,
    /// `Autocrypt-Gossip` about the recipient in someone's encrypted mail: opportunistic.
    Gossip,
}

/// A key that can encrypt to a recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientKey {
    pub fingerprint: String,
    /// The key is verified (gpg trusts that it belongs to the address); never for Autocrypt
    /// keys.
    pub verified: bool,
    /// Creation time, Unix seconds.
    pub created: Option<i64>,
    #[serde(default)]
    pub source: KeySource,
}

/// What Autocrypt (Level 1) recommends for a message to some recipients; the compose window
/// shows it as a suggestion and never switches encryption on by itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutocryptRecommendation {
    /// Some recipient has no key: encryption is not possible.
    #[default]
    Disable,
    /// Possible, but a key may be outdated or only gossiped: better not by default.
    Discourage,
    /// Every recipient has a current key.
    Available,
    /// Every recipient (and the account) prefers encryption: suggest it.
    Encrypt,
}

/// The Autocrypt recommendation and the recipients that hold it back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutocryptAdvice {
    pub recommendation: AutocryptRecommendation,
    /// Recipients without any key.
    pub without_key: Vec<String>,
    /// Recipients whose Autocrypt key is old or only gossiped.
    pub uncertain: Vec<String>,
}

/// Both `From` values of a message whose protected `From` differs from its outer one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FromMismatch {
    pub outer: String,
    pub protected: String,
}

/// Protected header fields (RFC 9788) the reader shows instead of the outer ones.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderProtectionSummary {
    /// The fields were encrypted (`hp="cipher"`): the outer ones were obscured.
    pub encrypted: bool,
    /// A valid signature covers them.
    pub signed: bool,
    /// The outer `From` differs from the protected one (RFC 9788, 4.4): the reader shows the
    /// outer one as the sender (the one the signature verdict and the server's checks are
    /// about) and warns with both.
    #[serde(default)]
    pub from_mismatch: Option<FromMismatch>,
    /// Other fields whose outer value differs (`Subject`, `To`, `Cc`), e.g. a list tag added
    /// in transit; not for an encrypted message's obscured subject.
    #[serde(default)]
    pub changed: Vec<String>,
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
    /// The problem is only that the account has no own key or certificate of the scheme at
    /// all: it cannot sign, but it can encrypt to the recipients (the sender cannot read that
    /// message, not even in Sent).
    #[serde(default)]
    pub no_own_key: bool,
}

/// Which scheme to use for a message to these recipients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum SchemeChoice {
    /// Use this scheme: `automatic` when the recipients' keys or the only usable scheme
    /// decided it, else the account's default (every recipient has both kinds, or none).
    /// `switchable`: both schemes are usable for this message (each has its backend, and an
    /// own key or a key of every recipient), so the user may switch; otherwise this scheme
    /// is used as it is.
    Use {
        scheme: ProtectionScheme,
        automatic: bool,
        #[serde(default)]
        switchable: bool,
    },
    /// Some recipients have only an `OpenPGP` key and others only an S/MIME certificate, and
    /// both schemes are usable: Hermod does not guess, the user chooses.
    Ask {
        openpgp_only: Vec<String>,
        smime_only: Vec<String>,
    },
}
