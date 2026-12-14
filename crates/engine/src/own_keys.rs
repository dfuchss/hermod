//! Setting up the account's own `OpenPGP` key: the usable secret keys for its addresses,
//! making a key (gpg-agent asks for the passphrase through the user's pinentry; Hermod never
//! sees it), importing one from a file, choosing it, the backup export and the expiry warning.
//! Also the S/MIME certificate import from a PKCS#12 file.
//!
//! Rule: a key counts for an address only through a valid user ID that names exactly that
//! address the way gpg reads it (see [`hermod_gpg::email_of_user_id`]).

use hermod_core::AccountId;
use hermod_gpg::{
    CryptoBackend, Fingerprint, GpgBackend, GpgsmBackend, Key, NewKey, PassphrasePrompt,
    effective_expiry, expires_within, matching_user_ids, own_key_candidates,
};
use hermod_protocol::{
    EXPIRY_WARNING_DAYS, ImportedCertificate, KeyExpiryWarning, NewOwnKey, OwnKey, OwnKeyChoice,
    OwnKeys, ProtectionScheme,
};

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_protocol::unix_now;

const DAY: i64 = 86_400;

/// The window before an own key's expiry in which it is warned about, in seconds.
const WARNING_WINDOW: i64 = EXPIRY_WARNING_DAYS * DAY;

impl<C: Connector> Engine<C> {
    /// The account's sending addresses: the sender's and its identities', each once.
    pub(crate) fn sending_addresses(&self, config: &AccountConfig) -> Vec<String> {
        let mut addresses: Vec<String> = Vec::new();
        let sender = config.sender.iter().map(|sender| sender.email.clone());
        for address in sender.chain(self.identity_addresses(config)) {
            let address = address.trim().to_owned();
            let known = addresses
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&address));
            if !address.is_empty() && !known {
                addresses.push(address);
            }
        }
        addresses
    }

    fn openpgp_backend(&self) -> Result<GpgBackend, Error> {
        self.openpgp
            .clone()
            .ok_or(Error::NoCrypto(ProtectionScheme::OpenPgp))
    }

    fn smime_backend(&self) -> Result<GpgsmBackend, Error> {
        self.smime
            .clone()
            .ok_or(Error::NoCrypto(ProtectionScheme::Smime))
    }

    /// The account's own key situation: its addresses and the usable secret keys for them.
    pub async fn own_keys(&self, account: &AccountId) -> Result<OwnKeys, Error> {
        let config = self.account(account)?;
        let addresses = self.sending_addresses(&config);
        let mut own = OwnKeys {
            available: self.openpgp.is_some(),
            name: config
                .sender
                .as_ref()
                .and_then(|sender| sender.name.clone())
                .unwrap_or_default(),
            configured: config.openpgp.signing_key.clone(),
            sign_by_default: config.openpgp.sign_by_default,
            encrypt_by_default: config.openpgp.encrypt_by_default,
            ..OwnKeys::default()
        };
        if let Some(backend) = &self.openpgp {
            let now = unix_now();
            own.keys = own_key_candidates(backend.list_keys(true).await?, &addresses, now)
                .iter()
                .map(|key| own_key(key, &addresses, now))
                .collect();
        }
        own.addresses = addresses;
        Ok(own)
    }

    /// The key `request` asks for, checked: its address must be one of the account's.
    pub fn new_own_key(&self, account: &AccountId, request: NewOwnKey) -> Result<NewKey, Error> {
        let config = self.account(account)?;
        let email = request.email.trim();
        let addresses = self.sending_addresses(&config);
        if !addresses
            .iter()
            .any(|address| address.eq_ignore_ascii_case(email))
        {
            return Err(Error::OwnKey(format!(
                "{email} is not an address of account {account}"
            )));
        }
        let new_key = NewKey {
            name: request.name,
            email: email.to_owned(),
            expires_in_days: request.expires_in_days,
        };
        new_key.user_id()?;
        Ok(new_key)
    }

    /// Makes a new key for one of the account's addresses; gpg-agent asks for its passphrase
    /// through the user's pinentry. Does not choose it yet ([`Self::use_own_key`]).
    pub async fn create_own_key(
        &self,
        account: &AccountId,
        request: NewOwnKey,
    ) -> Result<OwnKey, Error> {
        let new_key = self.new_own_key(account, request)?;
        let fingerprint = self.openpgp_backend()?.generate_key(&new_key).await?;
        self.own_key_of(account, fingerprint.as_str()).await
    }

    /// The usable own key `fingerprint` of the account.
    pub async fn own_key_of(
        &self,
        account: &AccountId,
        fingerprint: &str,
    ) -> Result<OwnKey, Error> {
        let fingerprint = Fingerprint::parse(fingerprint.trim())?;
        self.own_keys(account)
            .await?
            .keys
            .into_iter()
            .find(|key| key.fingerprint.eq_ignore_ascii_case(fingerprint.as_str()))
            .ok_or_else(|| {
                Error::OwnKey(format!(
                    "{fingerprint} is no usable secret key for the addresses of account {account}"
                ))
            })
    }

    /// Imports the user's own key from a key file, checked first: it must hold a secret key
    /// for one of the account's addresses, else nothing is imported. Returns the usable own
    /// keys it brought (none if they are expired, say).
    pub async fn import_own_key(
        &self,
        account: &AccountId,
        data: &[u8],
    ) -> Result<Vec<OwnKey>, Error> {
        let config = self.account(account)?;
        let addresses = self.sending_addresses(&config);
        let backend = self.openpgp_backend()?;
        let shown = backend.inspect_key_file(data).await?;
        let fits = |key: &Key| key.is_secret && !matching_user_ids(key, &addresses).is_empty();
        let fitting: Vec<String> = shown
            .iter()
            .filter(|key| fits(key))
            .map(|key| key.fingerprint.clone())
            .collect();
        // Nothing else rides along into the keyring: no other key, and (see
        // `import_secret_key`) no user ID for another address.
        if !fitting.is_empty() && fitting.len() != shown.len() {
            return Err(Error::OwnKey(format!(
                "this file holds other keys besides yours; export only your own key for {}",
                addresses.join(", ")
            )));
        }
        if fitting.is_empty() {
            let reason = if shown.iter().any(|key| key.is_secret) {
                format!(
                    "the key in this file is for none of the addresses of account {account} \
                     ({})",
                    addresses.join(", ")
                )
            } else {
                "this file holds no secret key; import your own key with its secret part".to_owned()
            };
            return Err(Error::OwnKey(reason));
        }
        backend.import_secret_key(data, &addresses).await?;
        Ok(self
            .own_keys(account)
            .await?
            .keys
            .into_iter()
            .filter(|key| fitting.contains(&key.fingerprint))
            .collect())
    }

    /// Makes `choice` the account's own key, with how new `OpenPGP` mail starts.
    pub async fn use_own_key(
        &self,
        account: &AccountId,
        choice: OwnKeyChoice,
    ) -> Result<(), Error> {
        let key = self.own_key_of(account, &choice.fingerprint).await?;
        let mut config = self.account(account)?;
        config.openpgp.signing_key = Some(key.fingerprint);
        config.openpgp.sign_by_default = choice.sign_by_default;
        config.openpgp.encrypt_by_default = choice.encrypt_by_default;
        self.update_account(config).await
    }

    /// The account's own key `fingerprint` for a backup, ASCII-armored: the public key, or
    /// with `secret` the secret key (gpg-agent asks for its passphrase).
    pub async fn export_own_key(
        &self,
        account: &AccountId,
        fingerprint: &str,
        secret: bool,
    ) -> Result<Vec<u8>, Error> {
        let key = self.own_key_of(account, fingerprint).await?;
        let fingerprint = Fingerprint::parse(&key.fingerprint)?;
        let backend = self.openpgp_backend()?;
        let exported = if secret {
            backend.export_secret_key(&fingerprint).await?
        } else {
            backend.export_key(&fingerprint, None).await?
        };
        Ok(exported)
    }

    /// The own keys of the sending accounts that expire within [`EXPIRY_WARNING_DAYS`].
    pub async fn own_key_warnings(&self) -> Result<Vec<KeyExpiryWarning>, Error> {
        if self.openpgp.is_none() {
            return Ok(Vec::new());
        }
        let now = unix_now();
        let mut warnings = Vec::new();
        for config in self.account_configs() {
            if config.sender.is_none() {
                continue;
            }
            // An account without a (single) own key has nothing to warn about.
            let Ok(key) = self.own_key(&config, ProtectionScheme::OpenPgp).await else {
                continue;
            };
            if let Some(expires) =
                effective_expiry(&key, now).filter(|_| expires_within(&key, now, WARNING_WINDOW))
            {
                warnings.push(KeyExpiryWarning {
                    account: config.id.to_string(),
                    fingerprint: key.fingerprint,
                    expires,
                });
            }
        }
        Ok(warnings)
    }

    /// Imports a PKCS#12 file (certificate and secret key) into gpgsm; gpg-agent asks for its
    /// passphrase. Returns the certificate with the secret key.
    pub async fn import_smime_certificate(
        &self,
        data: &[u8],
    ) -> Result<ImportedCertificate, Error> {
        let backend = self.smime_backend()?;
        let summary = backend.import_pkcs12(data, PassphrasePrompt::Allow).await?;
        let mut own = backend
            .list_certificates(true, &summary.fingerprints)
            .await?;
        if own.is_empty() {
            own = backend
                .list_certificates(false, &summary.fingerprints)
                .await?;
        }
        let certificate = own
            .into_iter()
            .next()
            .ok_or_else(|| Error::OwnKey("the file holds no certificate with an address".into()))?;
        let fingerprint = Fingerprint::parse(&certificate.fingerprint)?;
        let subject = backend
            .certificate_subject(&fingerprint)
            .await?
            .unwrap_or_else(|| {
                certificate
                    .user_ids
                    .iter()
                    .map(|user_id| user_id.email.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            });
        Ok(ImportedCertificate {
            fingerprint: certificate.fingerprint,
            subject,
            issuer: certificate.issuer,
            expires: certificate.expires,
        })
    }
}

/// `key` as the UI shows it, with its user IDs for `addresses`.
fn own_key(key: &Key, addresses: &[String], now: i64) -> OwnKey {
    OwnKey {
        fingerprint: key.fingerprint.clone(),
        user_ids: matching_user_ids(key, addresses)
            .into_iter()
            .map(|user_id| user_id.text.clone())
            .collect(),
        created: key.created,
        // When it stops signing or encrypting, which may be before the key itself expires.
        expires: effective_expiry(key, now),
        expiring_soon: expires_within(key, now, WARNING_WINDOW),
    }
}
