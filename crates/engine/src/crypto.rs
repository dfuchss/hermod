//! Keys and certificates in the engine, for both protection schemes: the account's own key
//! (`OpenPGP`) or certificate (S/MIME), the recipients' with pinning, and which scheme a
//! message to some recipients uses. Outgoing mail is protected in [`crate::protect`], incoming
//! mail checked in [`crate::incoming`].
//!
//! Rule: a recipient key that changed or is ambiguous is never used before the user confirmed
//! or chose it; pins are kept per address and scheme.

use std::collections::HashSet;

use hermod_gpg::{
    CryptoBackend, Fingerprint, GpgsmBackend, Key, RecipientRequest, Resolution, usable_keys,
};
use hermod_protocol::{
    FoundKey, KeySource, ProtectionScheme, RecipientKey, RecipientKeyState, RecipientKeyStatus,
    SchemeChoice, SenderCrypto,
};

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::schemes::SchemeBackend;

/// How an outgoing message is protected: the scheme, and whether it is signed and encrypted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Protection {
    pub scheme: ProtectionScheme,
    pub sign: bool,
    pub encrypt: bool,
}

impl Protection {
    /// Signed or encrypted at all.
    pub fn is_protected(self) -> bool {
        self.sign || self.encrypt
    }
}

/// The account's settings for `scheme`: own key or certificate, sign and encrypt by default.
fn scheme_settings(config: &AccountConfig, scheme: ProtectionScheme) -> (Option<&str>, bool, bool) {
    match scheme {
        ProtectionScheme::OpenPgp => (
            config.openpgp.signing_key.as_deref(),
            config.openpgp.sign_by_default,
            config.openpgp.encrypt_by_default,
        ),
        ProtectionScheme::Smime => (
            config.smime.certificate.as_deref(),
            config.smime.sign_by_default,
            config.smime.encrypt_by_default,
        ),
    }
}

/// Whether the account encrypts mail of `scheme` by default: sending such mail unencrypted
/// takes the user's explicit choice ([`crate::SendOptions::unencrypted_chosen`]).
pub(crate) fn encrypts_by_default(config: &AccountConfig, scheme: ProtectionScheme) -> bool {
    scheme_settings(config, scheme).2
}

/// The account's scheme for new mail.
fn default_scheme(config: &AccountConfig) -> ProtectionScheme {
    if config.smime.preferred {
        ProtectionScheme::Smime
    } else {
        ProtectionScheme::OpenPgp
    }
}

impl<C: Connector> Engine<C> {
    /// The backend of `scheme`; for S/MIME with `config`'s revocation policy (offline without
    /// an account).
    pub(crate) fn scheme_backend(
        &self,
        scheme: ProtectionScheme,
        config: Option<&AccountConfig>,
    ) -> Result<SchemeBackend, Error> {
        match scheme {
            ProtectionScheme::OpenPgp => self
                .openpgp
                .clone()
                .map(SchemeBackend::OpenPgp)
                .ok_or(Error::NoCrypto(scheme)),
            ProtectionScheme::Smime => self
                .smime
                .as_ref()
                .map(|backend| SchemeBackend::Smime(smime_for(backend, config)))
                .ok_or(Error::NoCrypto(scheme)),
        }
    }

    /// How the account protects new mail unless the user says otherwise (no gpg involved).
    pub fn default_protection(
        &self,
        account: &hermod_core::AccountId,
    ) -> Result<Protection, Error> {
        self.default_protection_in(account, None)
    }

    /// How the account protects mail of `scheme` (None: its scheme for new mail) unless the
    /// user says otherwise (no gpg involved).
    pub fn default_protection_in(
        &self,
        account: &hermod_core::AccountId,
        scheme: Option<ProtectionScheme>,
    ) -> Result<Protection, Error> {
        let config = self.account(account)?;
        let scheme = scheme.unwrap_or_else(|| default_scheme(&config));
        let (_, sign, encrypt) = scheme_settings(&config, scheme);
        Ok(Protection {
            scheme,
            sign,
            encrypt,
        })
    }

    /// The sender's key or certificate for `scheme` and the account's defaults for the compose
    /// window; `problem` says why the account cannot sign or encrypt with it.
    pub async fn sender_crypto(
        &self,
        account: &hermod_core::AccountId,
        scheme: ProtectionScheme,
    ) -> Result<SenderCrypto, Error> {
        let config = self.account(account)?;
        let (_, sign_by_default, encrypt_by_default) = scheme_settings(&config, scheme);
        let mut crypto = SenderCrypto {
            scheme,
            sign_by_default,
            encrypt_by_default,
            ..SenderCrypto::default()
        };
        match self.own_key(&config, scheme).await {
            Ok(key) => {
                let sender = config.sender.as_ref().map(|sender| sender.email.as_str());
                crypto.user_id = sender
                    .and_then(|email| key.best_user_id_for(email))
                    .or_else(|| key.user_ids.first())
                    .map(|user_id| user_id.text.clone());
                crypto.key = Some(key.fingerprint);
            }
            Err(error) => {
                crypto.no_own_key = matches!(error, Error::NoOwnKey(_));
                crypto.problem = Some(error.to_string());
            }
        }
        Ok(crypto)
    }

    /// The own secret key (or certificate) of the account for `scheme`: the configured one,
    /// else the only usable one with the sender address.
    pub(crate) async fn own_key(
        &self,
        config: &AccountConfig,
        scheme: ProtectionScheme,
    ) -> Result<Key, Error> {
        let backend = self.scheme_backend(scheme, Some(config))?;
        let sender = config
            .sender
            .as_ref()
            .ok_or_else(|| Error::NotSendingAccount(config.id.to_string()))?;
        let secret_keys = backend.list_keys(true).await?;
        let (configured, _, _) = scheme_settings(config, scheme);
        if let Some(configured) = configured {
            return configured_key(secret_keys, configured, config, scheme);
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
            0 => Err(Error::NoOwnKey(own_key_problem(scheme, &sender.email, 0))),
            1 => Ok(candidates.remove(0)),
            count => Err(Error::OwnKey(own_key_problem(scheme, &sender.email, count))),
        }
    }

    /// The account's own key of `scheme` to encrypt to as well, so the sender can read the
    /// message too; `None` if the account has none at all ([`Error::NoOwnKey`]): then only the
    /// recipients can. Any other problem with the own key is an error.
    pub(crate) async fn own_key_if_any(
        &self,
        config: &AccountConfig,
        scheme: ProtectionScheme,
    ) -> Result<Option<Fingerprint>, Error> {
        match self.own_key(config, scheme).await {
            Ok(key) => Ok(Some(Fingerprint::parse(&key.fingerprint)?)),
            Err(Error::NoOwnKey(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The encryption key situation of each address (each once, in the given order) for
    /// `scheme` in a message from `account` (whose Autocrypt setting decides whether
    /// Autocrypt keys count).
    pub async fn recipient_keys(
        &self,
        account: &hermod_core::AccountId,
        scheme: ProtectionScheme,
        addresses: &[String],
    ) -> Result<Vec<RecipientKeyStatus>, Error> {
        let autocrypt = self.account(account)?.openpgp.autocrypt.enabled();
        let backend = self.scheme_backend(scheme, None)?;
        let requests = self.recipient_requests(scheme, addresses).await?;
        let resolved = self.resolve_keys(&backend, &requests, autocrypt).await?;
        Ok(requests
            .into_iter()
            .zip(resolved)
            .map(|(request, key)| RecipientKeyStatus {
                address: request.address,
                state: key_state(key.resolution, key.source),
            })
            .collect())
    }

    pub(crate) async fn recipient_requests(
        &self,
        scheme: ProtectionScheme,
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
                            .pinned_key(scheme, &address)?
                            .and_then(|pinned| Fingerprint::parse(&pinned).ok());
                        Ok(RecipientRequest { address, pinned })
                    })
                    .collect::<Result<Vec<_>, hermod_store::Error>>()
            })
            .await
    }

    /// Uses `fingerprint` for `address` in `scheme` from now on (the user confirmed a changed
    /// key or chose one of several); it must be a usable key or certificate for the address.
    pub async fn pin_recipient_key(
        &self,
        scheme: ProtectionScheme,
        address: &str,
        fingerprint: &str,
    ) -> Result<(), Error> {
        let backend = self.scheme_backend(scheme, None)?;
        let fingerprint = Fingerprint::parse(fingerprint.trim())?;
        let mut keys = backend.list_keys(false).await?;
        if scheme == ProtectionScheme::Smime {
            // Only certificates whose chain gpgsm validates can be recipients.
            keys.retain(|key| key.validity.is_verified());
        }
        let in_keyring = usable_keys(&keys, address)
            .iter()
            .any(|key| key.fingerprint == fingerprint);
        let from_autocrypt = !in_keyring
            && scheme == ProtectionScheme::OpenPgp
            && self.is_autocrypt_key(address, &fingerprint).await?;
        if !in_keyring && !from_autocrypt {
            return Err(Error::UnusableKey {
                address: address.to_owned(),
                fingerprint: fingerprint.to_string(),
            });
        }
        let address = address.to_owned();
        self.store
            .run(move |store| store.pin_key(scheme, &address, fingerprint.as_str()))
            .await
    }

    /// Which scheme a message from `account` to `addresses` uses: the only usable one (see
    /// [`SchemeChoice::Use`]), else the only one some recipients have a key or certificate
    /// for, else the account's default; if some have only an `OpenPGP` key and others only an
    /// S/MIME certificate, the user is asked.
    pub async fn scheme_choice(
        &self,
        account: &hermod_core::AccountId,
        addresses: &[String],
    ) -> Result<SchemeChoice, Error> {
        let config = self.account(account)?;
        let openpgp = self
            .scheme_offer(&config, ProtectionScheme::OpenPgp, addresses)
            .await?;
        let smime = self
            .scheme_offer(&config, ProtectionScheme::Smime, addresses)
            .await?;
        Ok(choose_scheme(default_scheme(&config), &openpgp, &smime))
    }

    /// What `scheme` offers for a message from `config`'s account to `addresses`.
    async fn scheme_offer(
        &self,
        config: &AccountConfig,
        scheme: ProtectionScheme,
        addresses: &[String],
    ) -> Result<SchemeOffer, Error> {
        let autocrypt = config.openpgp.autocrypt.enabled();
        let with_key = self
            .addresses_with_key(scheme, addresses, autocrypt)
            .await?;
        let wanted: HashSet<String> = addresses
            .iter()
            .map(|address| address.trim().to_lowercase())
            .filter(|address| !address.is_empty())
            .collect();
        let everyone_has_one = !wanted.is_empty() && wanted.is_subset(&with_key);
        // A key with a problem (several, or a configured one missing) is still set up: the
        // compose window says what to fix.
        let own_key = matches!(
            self.own_key(config, scheme).await,
            Ok(_) | Err(Error::OwnKey(_))
        );
        Ok(SchemeOffer {
            with_key,
            usable: own_key || everyone_has_one,
        })
    }

    /// The addresses (lowercase) that have a usable key or certificate in `scheme` (Autocrypt
    /// keys only with `autocrypt`); none without the scheme's backend.
    async fn addresses_with_key(
        &self,
        scheme: ProtectionScheme,
        addresses: &[String],
        autocrypt: bool,
    ) -> Result<HashSet<String>, Error> {
        let Ok(backend) = self.scheme_backend(scheme, None) else {
            return Ok(HashSet::new());
        };
        let requests = self.recipient_requests(scheme, addresses).await?;
        let resolved = self.resolve_keys(&backend, &requests, autocrypt).await?;
        Ok(requests
            .into_iter()
            .zip(resolved)
            .filter(|(_, key)| key.resolution != Resolution::NoKey)
            .map(|(request, _)| request.address.to_lowercase())
            .collect())
    }

    /// Looks up `OpenPGP` keys for `address` on the network (WKD, then the keyserver) without
    /// importing them; [`Self::import_recipient_key`] imports one the user confirmed. Only keys
    /// usable for the address are offered.
    pub async fn locate_recipient_key(&self, address: &str) -> Result<Vec<FoundKey>, Error> {
        let backend = self.scheme_backend(ProtectionScheme::OpenPgp, None)?;
        let found = backend.locate_external(address).await?;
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
        let backend = self.scheme_backend(ProtectionScheme::OpenPgp, None)?;
        backend.import(&armored).await?;
        self.pin_recipient_key(ProtectionScheme::OpenPgp, address, fingerprint)
            .await
    }
}

/// gpgsm with the account's revocation policy.
fn smime_for(backend: &GpgsmBackend, config: Option<&AccountConfig>) -> GpgsmBackend {
    backend.with_revocation_checks(
        config.map_or_else(Default::default, |config| config.smime.revocation),
    )
}

fn configured_key(
    secret_keys: Vec<Key>,
    configured: &str,
    config: &AccountConfig,
    scheme: ProtectionScheme,
) -> Result<Key, Error> {
    let fingerprint = Fingerprint::parse(configured.trim())?;
    secret_keys
        .into_iter()
        .find(|key| key.fingerprint.eq_ignore_ascii_case(fingerprint.as_str()))
        .ok_or_else(|| {
            Error::OwnKey(format!(
                "the {} {fingerprint} of account {} has no secret key here",
                own_key_noun(scheme),
                config.id
            ))
        })
}

/// What one scheme offers for a message.
struct SchemeOffer {
    /// The recipients (lowercase) with a usable key or certificate of the scheme.
    with_key: HashSet<String>,
    /// The scheme can protect the message: its backend is there, and an own key (to sign) or
    /// a key of every recipient (to encrypt).
    usable: bool,
}

/// The scheme for a message, from what each scheme offers (see [`Engine::scheme_choice`]).
fn choose_scheme(
    default: ProtectionScheme,
    openpgp: &SchemeOffer,
    smime: &SchemeOffer,
) -> SchemeChoice {
    let only = |scheme| SchemeChoice::Use {
        scheme,
        automatic: true,
        switchable: false,
    };
    match (openpgp.usable, smime.usable) {
        (true, false) => return only(ProtectionScheme::OpenPgp),
        (false, true) => return only(ProtectionScheme::Smime),
        _ => {}
    }
    let switchable = openpgp.usable && smime.usable;
    let only_in = |have: &HashSet<String>, other: &HashSet<String>| -> Vec<String> {
        let mut only: Vec<String> = have.difference(other).cloned().collect();
        only.sort();
        only
    };
    let openpgp_only = only_in(&openpgp.with_key, &smime.with_key);
    let smime_only = only_in(&smime.with_key, &openpgp.with_key);
    let (scheme, automatic) = match (openpgp_only.is_empty(), smime_only.is_empty()) {
        (false, false) if switchable => {
            return SchemeChoice::Ask {
                openpgp_only,
                smime_only,
            };
        }
        (false, true) => (ProtectionScheme::OpenPgp, true),
        (true, false) => (ProtectionScheme::Smime, true),
        _ => (default, false),
    };
    SchemeChoice::Use {
        scheme,
        automatic,
        switchable,
    }
}

fn own_key_noun(scheme: ProtectionScheme) -> &'static str {
    match scheme {
        ProtectionScheme::OpenPgp => "OpenPGP key",
        ProtectionScheme::Smime => "S/MIME certificate",
    }
}

fn own_key_problem(scheme: ProtectionScheme, email: &str, count: usize) -> String {
    let (setting, section) = match scheme {
        ProtectionScheme::OpenPgp => ("signing_key", "[account.openpgp]"),
        ProtectionScheme::Smime => ("certificate", "[account.smime]"),
    };
    let noun = own_key_noun(scheme);
    if count == 0 {
        let source = match scheme {
            ProtectionScheme::OpenPgp => "create one",
            ProtectionScheme::Smime => "import one with `hermod-cli smime import`",
        };
        format!(
            "no {noun} with a secret key for {email}; {source} or set {setting} under {section} \
             in accounts.toml"
        )
    } else {
        format!(
            "several {noun}s for {email}; choose one with {setting} under {section} in \
             accounts.toml"
        )
    }
}

fn recipient_key(key: &hermod_gpg::RecipientKey, source: KeySource) -> RecipientKey {
    RecipientKey {
        fingerprint: key.fingerprint.to_string(),
        verified: key.verified && source == KeySource::Keyring,
        created: key.created,
        source,
    }
}

fn key_state(resolution: Resolution, source: KeySource) -> RecipientKeyState {
    let recipient_key = |key: &hermod_gpg::RecipientKey| recipient_key(key, source);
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

pub(crate) fn problem_text(address: &str, resolution: &Resolution) -> String {
    match resolution {
        Resolution::KeyChanged { .. } => format!("the key of {address} changed; confirm it"),
        Resolution::Ambiguous { .. } => format!("{address} has several keys; choose one"),
        Resolution::NoKey | Resolution::Resolved(_) => format!("no key for {address}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(with_key: &[&str], usable: bool) -> SchemeOffer {
        SchemeOffer {
            with_key: with_key.iter().map(|&address| address.to_owned()).collect(),
            usable,
        }
    }

    const PGP: ProtectionScheme = ProtectionScheme::OpenPgp;
    const SMIME: ProtectionScheme = ProtectionScheme::Smime;

    #[test]
    fn the_only_usable_scheme_is_used_without_a_switch() {
        let only = |scheme| SchemeChoice::Use {
            scheme,
            automatic: true,
            switchable: false,
        };
        // Mixed recipients, but S/MIME cannot be used: no question.
        let openpgp = offer(&["bob@example.org"], true);
        let smime = offer(&["alice@example.org"], false);
        assert_eq!(choose_scheme(SMIME, &openpgp, &smime), only(PGP));
        assert_eq!(
            choose_scheme(PGP, &offer(&[], false), &offer(&[], true)),
            only(SMIME)
        );
    }

    #[test]
    fn both_usable_schemes_keep_the_switch_and_the_question() {
        let both = choose_scheme(SMIME, &offer(&["bob"], true), &offer(&["alice"], true));
        assert_eq!(
            both,
            SchemeChoice::Ask {
                openpgp_only: vec!["bob".to_owned()],
                smime_only: vec!["alice".to_owned()],
            }
        );
        assert_eq!(
            choose_scheme(SMIME, &offer(&["bob"], true), &offer(&[], true)),
            SchemeChoice::Use {
                scheme: PGP,
                automatic: true,
                switchable: true,
            }
        );
    }

    #[test]
    fn without_a_usable_scheme_there_is_no_switch_nor_question() {
        assert_eq!(
            choose_scheme(SMIME, &offer(&["bob"], false), &offer(&["alice"], false)),
            SchemeChoice::Use {
                scheme: SMIME,
                automatic: false,
                switchable: false,
            }
        );
        assert_eq!(
            choose_scheme(SMIME, &offer(&["bob"], false), &offer(&[], false)),
            SchemeChoice::Use {
                scheme: PGP,
                automatic: true,
                switchable: false,
            }
        );
    }
}
