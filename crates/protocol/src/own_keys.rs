//! The account's own `OpenPGP` key: which secret keys fit its addresses, making or importing
//! one, and the S/MIME certificate import.

use serde::{Deserialize, Serialize};

/// A secret key in the keyring that can be the account's own key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnKey {
    pub fingerprint: String,
    /// Its user IDs for the account's addresses, e.g. `Ada <ada@example.org>`.
    pub user_ids: Vec<String>,
    /// Unix seconds.
    pub created: Option<i64>,
    /// Unix seconds; `None`: never.
    pub expires: Option<i64>,
    /// Expires within [`EXPIRY_WARNING_DAYS`].
    pub expiring_soon: bool,
}

/// Days before its expiry from which an own key is warned about.
pub const EXPIRY_WARNING_DAYS: i64 = 30;

/// The account's own key situation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnKeys {
    /// Whether gpg is installed; without it there are no keys to set up.
    pub available: bool,
    /// The account's sending addresses (the sender's and its identities').
    pub addresses: Vec<String>,
    /// The sender's name, for the user ID of a new key.
    pub name: String,
    /// The usable secret keys for one of the addresses.
    pub keys: Vec<OwnKey>,
    /// The configured key (`signing_key`); `None`: automatic.
    pub configured: Option<String>,
    /// How new `OpenPGP` mail of the account starts now.
    pub sign_by_default: bool,
    pub encrypt_by_default: bool,
}

/// A key to make for the account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewOwnKey {
    pub name: String,
    /// One of the account's addresses.
    pub email: String,
    /// `None`: never expires.
    pub expires_in_days: Option<u32>,
}

/// The key the account uses from now on, and how new `OpenPGP` mail starts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnKeyChoice {
    pub fingerprint: String,
    pub sign_by_default: bool,
    pub encrypt_by_default: bool,
}

/// An own key that expires soon (or has just been seen expiring), for a one-time notice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyExpiryWarning {
    pub account: String,
    pub fingerprint: String,
    /// Unix seconds.
    pub expires: i64,
}

/// A certificate imported from a PKCS#12 file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedCertificate {
    pub fingerprint: String,
    /// The certificate's subject (its addresses, if gpgsm does not name it).
    pub subject: String,
    pub issuer: Option<String>,
    /// Unix seconds.
    pub expires: Option<i64>,
}
