//! Autocrypt Level 1 in the engine: an `OpenPGP` key source beside the keyring, not a scheme.
//!
//! - Incoming: every stored message updates its sender's `last_seen` ([`record_arrival`]); the
//!   key in its `Autocrypt` header counts only once its domain is verified
//!   ([`Engine::learn_autocrypt`], from [`Engine::verify_domain`]), as anyone can write a
//!   `From` and a header. Gossip is taken only from decrypted mail whose signature holds and
//!   is bound to the sender.
//! - Keys: an address without a usable keyring key falls back to its Autocrypt key (else its
//!   gossiped one). That key goes through the same pinning as any other: a new Autocrypt key
//!   for a pinned address is a `KeyChanged` the user must confirm. It is never verified.
//! - Keys stay in the store, never in a keyring: gpg reads them with `--show-keys` and
//!   encrypts to them in a throwaway home ([`hermod_gpg::GpgBackend::encrypt_with_keys`]).
//! - Outgoing: the account's minimal key in an `Autocrypt` header, and a recommendation the
//!   compose window shows as a suggestion only.

use std::collections::HashMap;

use hermod_core::MessageId;
use hermod_gpg::{
    CryptoBackend, GpgBackend, Key, RecipientRequest, RecipientResolution, Resolution,
};
use hermod_mime::AutocryptSighting;
use hermod_protocol::{AutocryptAdvice, AutocryptRecommendation, KeySource, ProtectionScheme};
use hermod_store::{AutocryptKey, AutocryptPeer, Store};

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::schemes::SchemeBackend;

/// An Autocrypt key older than this, measured against the newest mail of its address, is
/// "discouraged" (Level 1: 35 days).
const STALE_AFTER_SECONDS: i64 = 35 * 24 * 60 * 60;

/// How many parsed keydata blobs are kept in memory.
const PARSED_CACHE_LIMIT: usize = 256;

/// A recipient's key and where it comes from.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedKey {
    pub(crate) resolution: Resolution,
    pub(crate) source: KeySource,
    /// The keydata of an Autocrypt or gossip key (not in any keyring).
    pub(crate) keydata: Option<Vec<u8>>,
}

/// Keydata gpg has already read (`--show-keys` costs a process per call).
#[derive(Debug, Default)]
pub(crate) struct ParsedKeys(HashMap<Vec<u8>, Vec<Key>>);

/// A stored message that arrived at `arrived` was seen from its sender: moves `last_seen`,
/// never the key (an unverified `Autocrypt` header counts as none, see [`record_sighting`]).
pub(crate) fn record_arrival(
    store: &Store,
    sighting: &AutocryptSighting,
    arrived: i64,
) -> Result<(), hermod_store::Error> {
    store.observe_autocrypt(&sighting.sender, sighting_date(sighting, arrived), None)
}

/// Updates the sender's peer state, key included, for a stored message that arrived at
/// `arrived` and whose domain is verified.
fn record_sighting(
    store: &Store,
    sighting: &AutocryptSighting,
    arrived: i64,
) -> Result<(), hermod_store::Error> {
    let key = sighting.header.as_ref().map(|header| AutocryptKey {
        keydata: &header.keydata,
        prefer_encrypt_mutual: header.mutual,
    });
    store.observe_autocrypt(&sighting.sender, sighting_date(sighting, arrived), key)
}

/// The effective date of a sighting: its `Date`, but never later than its arrival (nor now): a
/// `Date` in the future, by a skewed clock or on purpose, would otherwise make the message
/// newer than everything that arrives until then (Level 1 clamps to "now", which for mail
/// first synced long after it arrived is the sync time, and lets an old message replace a
/// newer key).
fn sighting_date(sighting: &AutocryptSighting, arrived: i64) -> i64 {
    let arrived = effective_date(arrived);
    sighting.date.map_or(arrived, |date| date.min(arrived))
}

/// A message's date for Autocrypt: never later than now.
pub(crate) fn effective_date(date: i64) -> i64 {
    date.min(hermod_protocol::unix_now())
}

/// The key Autocrypt offers for a peer: its own header's, else gossip.
fn offered_key(peer: &AutocryptPeer) -> Option<(&[u8], KeySource)> {
    peer.keydata
        .as_deref()
        .map(|keydata| (keydata, KeySource::Autocrypt))
        .or_else(|| {
            peer.gossip_keydata
                .as_deref()
                .map(|keydata| (keydata, KeySource::Gossip))
        })
}

/// What Level 1 recommends for one peer ("preliminary recommendation").
fn preliminary(peer: Option<&AutocryptPeer>, keyring_key: bool) -> AutocryptRecommendation {
    if keyring_key {
        return AutocryptRecommendation::Available;
    }
    match peer {
        Some(peer) if peer.keydata.is_some() => {
            let stale = peer
                .autocrypt_timestamp
                .is_some_and(|timestamp| timestamp < peer.last_seen - STALE_AFTER_SECONDS);
            if stale {
                AutocryptRecommendation::Discourage
            } else {
                AutocryptRecommendation::Available
            }
        }
        Some(peer) if peer.gossip_keydata.is_some() => AutocryptRecommendation::Discourage,
        _ => AutocryptRecommendation::Disable,
    }
}

/// Combines the recommendations for each recipient (Level 1, "final recommendation"): any
/// recipient without a key disables, any uncertain one discourages; encryption is suggested
/// only if everyone, the account included, prefers it.
pub(crate) fn combined(
    each: &[(String, AutocryptRecommendation, bool)],
    own_mutual: bool,
) -> AutocryptAdvice {
    let addresses = |wanted: AutocryptRecommendation| -> Vec<String> {
        each.iter()
            .filter(|(_, recommendation, _)| *recommendation == wanted)
            .map(|(address, _, _)| address.clone())
            .collect()
    };
    let without_key = addresses(AutocryptRecommendation::Disable);
    let uncertain = addresses(AutocryptRecommendation::Discourage);
    let recommendation = if each.is_empty() || !without_key.is_empty() {
        AutocryptRecommendation::Disable
    } else if !uncertain.is_empty() {
        AutocryptRecommendation::Discourage
    } else if own_mutual && each.iter().all(|(_, _, mutual)| *mutual) {
        AutocryptRecommendation::Encrypt
    } else {
        AutocryptRecommendation::Available
    };
    AutocryptAdvice {
        recommendation,
        without_key,
        uncertain,
    }
}

impl<C: Connector> Engine<C> {
    /// Takes the `Autocrypt` header of a stored message whose domain is verified into its
    /// sender's peer state (nothing for mail in Junk or without a header). Repeating it
    /// changes nothing: only a newer header replaces a key, and a pinned key still changes
    /// only through the `KeyChanged` prompt.
    pub(crate) async fn learn_autocrypt(
        &self,
        message: MessageId,
        raw: &[u8],
    ) -> Result<(), Error> {
        let Some(sighting) =
            hermod_mime::autocrypt_sighting(raw).filter(|sighting| sighting.header.is_some())
        else {
            return Ok(());
        };
        self.store
            .run(move |store| match store.autocrypt_arrival(message)? {
                Some(arrived) => record_sighting(store, &sighting, arrived),
                None => Ok(()),
            })
            .await
    }

    /// The keys for `requests` in `backend`'s scheme; for `OpenPGP` and with `autocrypt` (the
    /// sending account takes part in Autocrypt), an address without a usable keyring key gets
    /// its Autocrypt (or gossiped) key, checked against its pin like any other and never
    /// verified.
    pub(crate) async fn resolve_keys(
        &self,
        backend: &SchemeBackend,
        requests: &[RecipientRequest],
        autocrypt: bool,
    ) -> Result<Vec<ResolvedKey>, Error> {
        let resolutions = backend.resolve_recipients(requests).await?;
        let mut resolved = Vec::with_capacity(resolutions.len());
        for (request, RecipientResolution { resolution, .. }) in requests.iter().zip(resolutions) {
            let from_keyring = ResolvedKey {
                resolution,
                source: KeySource::Keyring,
                keydata: None,
            };
            let SchemeBackend::OpenPgp(gpg) = backend else {
                resolved.push(from_keyring);
                continue;
            };
            if !autocrypt || from_keyring.resolution != Resolution::NoKey {
                resolved.push(from_keyring);
                continue;
            }
            let fallback = self.autocrypt_key(gpg, request).await?;
            resolved.push(fallback.unwrap_or(from_keyring));
        }
        Ok(resolved)
    }

    /// The Autocrypt key of `request.address`, resolved against its pin; `None` if there is no
    /// usable one.
    async fn autocrypt_key(
        &self,
        gpg: &GpgBackend,
        request: &RecipientRequest,
    ) -> Result<Option<ResolvedKey>, Error> {
        let Some(address) = hermod_mime::canonical_address(&request.address) else {
            return Ok(None);
        };
        let Some(peer) = self
            .store
            .run(move |store| store.autocrypt_peer(&address))
            .await?
        else {
            return Ok(None);
        };
        let Some((keydata, source)) = offered_key(&peer) else {
            return Ok(None);
        };
        let keys = self.parsed_keys(gpg, keydata).await?;
        let resolution = match hermod_gpg::resolve(&keys, request) {
            Resolution::NoKey => return Ok(None),
            resolution => opportunistic(resolution),
        };
        Ok(Some(ResolvedKey {
            resolution,
            source,
            keydata: Some(keydata.to_vec()),
        }))
    }

    /// The keys in `keydata` as gpg lists them, from memory when it was read before.
    async fn parsed_keys(&self, gpg: &GpgBackend, keydata: &[u8]) -> Result<Vec<Key>, Error> {
        let cached = self
            .parsed_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0
            .get(keydata)
            .cloned();
        if let Some(keys) = cached {
            return Ok(keys);
        }
        let keys = gpg.show_keys(keydata).await?;
        let mut parsed = self
            .parsed_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if parsed.0.len() >= PARSED_CACHE_LIMIT {
            parsed.0.clear();
        }
        parsed.0.insert(keydata.to_vec(), keys.clone());
        Ok(keys)
    }

    /// Whether `fingerprint` is the usable Autocrypt (or gossip) key of `address`, so the user
    /// may pin it.
    pub(crate) async fn is_autocrypt_key(
        &self,
        address: &str,
        fingerprint: &hermod_gpg::Fingerprint,
    ) -> Result<bool, Error> {
        let Ok(SchemeBackend::OpenPgp(gpg)) = self.scheme_backend(ProtectionScheme::OpenPgp, None)
        else {
            return Ok(false);
        };
        let request = RecipientRequest {
            address: address.to_owned(),
            pinned: Some(fingerprint.clone()),
        };
        Ok(matches!(
            self.autocrypt_key(&gpg, &request).await?,
            Some(ResolvedKey { resolution: Resolution::Resolved(found), .. })
                if found.fingerprint == *fingerprint
        ))
    }

    /// What Autocrypt recommends for a message from `account` to `addresses` (a suggestion for
    /// the compose window; it never switches encryption on by itself).
    pub async fn autocrypt_advice(
        &self,
        account: &hermod_core::AccountId,
        addresses: &[String],
    ) -> Result<AutocryptAdvice, Error> {
        let config = self.account(account)?;
        let Ok(backend) = self.scheme_backend(ProtectionScheme::OpenPgp, Some(&config)) else {
            return Ok(AutocryptAdvice::default());
        };
        // An account that does not take part in Autocrypt gets no suggestions.
        if !config.openpgp.autocrypt.enabled() {
            return Ok(AutocryptAdvice::default());
        }
        let requests = self
            .recipient_requests(ProtectionScheme::OpenPgp, addresses)
            .await?;
        let resolved = self.resolve_keys(&backend, &requests, true).await?;
        let mut each = Vec::with_capacity(requests.len());
        for (request, key) in requests.into_iter().zip(resolved) {
            let peer = match hermod_mime::canonical_address(&request.address) {
                Some(address) => {
                    self.store
                        .run(move |store| store.autocrypt_peer(&address))
                        .await?
                }
                None => None,
            };
            let recommendation = if key.resolution == Resolution::NoKey {
                AutocryptRecommendation::Disable
            } else {
                preliminary(peer.as_ref(), key.source == KeySource::Keyring)
            };
            let mutual = peer.is_some_and(|peer| peer.prefer_encrypt_mutual);
            each.push((request.address, recommendation, mutual));
        }
        Ok(combined(&each, config.openpgp.autocrypt.mutual()))
    }

    /// The value of the account's `Autocrypt` header: its `OpenPGP` key, minimal, if the
    /// account has one and Autocrypt is on. Never stops a message from being sent.
    pub(crate) async fn own_autocrypt_header(&self, config: &AccountConfig) -> Option<String> {
        if !config.openpgp.autocrypt.enabled() {
            return None;
        }
        let sender = config.sender.as_ref()?;
        let Ok(SchemeBackend::OpenPgp(gpg)) =
            self.scheme_backend(ProtectionScheme::OpenPgp, Some(config))
        else {
            return None;
        };
        let key = self.own_key(config, ProtectionScheme::OpenPgp).await.ok()?;
        let fingerprint = hermod_gpg::Fingerprint::parse(&key.fingerprint).ok()?;
        let keydata = gpg
            .export_autocrypt_key(&fingerprint, &sender.email)
            .await
            .ok()?;
        Some(hermod_mime::autocrypt_header_value(
            &sender.email,
            config.openpgp.autocrypt.mutual(),
            &keydata,
        ))
    }

    /// Takes the `Autocrypt-Gossip` of a decrypted message's payload, sent on `date` to
    /// `recipients`. The caller checked that the message was encrypted and its signature holds
    /// and belongs to the sender. A gossip entry that cannot be stored is dropped.
    pub(crate) async fn record_gossip(&self, payload: &[u8], recipients: &[String], date: i64) {
        let gossip = hermod_mime::autocrypt_gossip(payload, recipients);
        if gossip.is_empty() {
            return;
        }
        let date = effective_date(date);
        let _ = self
            .store
            .run(move |store| {
                gossip.iter().try_for_each(|header| {
                    store.observe_gossip(&header.address, date, &header.keydata)
                })
            })
            .await;
    }
}

/// An Autocrypt resolution with every key unverified: opportunistic encryption never counts
/// as a verified key.
fn opportunistic(resolution: Resolution) -> Resolution {
    let unverified = |mut key: hermod_gpg::RecipientKey| {
        key.verified = false;
        key
    };
    match resolution {
        Resolution::Resolved(key) => Resolution::Resolved(unverified(key)),
        Resolution::KeyChanged {
            pinned,
            pinned_still_usable,
            candidate,
        } => Resolution::KeyChanged {
            pinned,
            pinned_still_usable,
            candidate: unverified(candidate),
        },
        Resolution::Ambiguous { candidates } => Resolution::Ambiguous {
            candidates: candidates.into_iter().map(unverified).collect(),
        },
        Resolution::NoKey => Resolution::NoKey,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AutocryptRecommendation::{Available, Disable, Discourage, Encrypt};

    fn peer(last_seen: i64, timestamp: Option<i64>, gossip: bool) -> AutocryptPeer {
        AutocryptPeer {
            address: "bob@example.org".to_owned(),
            last_seen,
            autocrypt_timestamp: timestamp,
            keydata: timestamp.map(|_| b"key".to_vec()),
            prefer_encrypt_mutual: true,
            gossip_timestamp: gossip.then_some(1),
            gossip_keydata: gossip.then(|| b"gossip".to_vec()),
        }
    }

    #[test]
    fn preliminary_recommendations_follow_level_1() {
        assert_eq!(preliminary(None, false), Disable);
        assert_eq!(preliminary(None, true), Available);
        assert_eq!(
            preliminary(Some(&peer(100, Some(100), false)), false),
            Available
        );
        let stale = peer(100 + STALE_AFTER_SECONDS + 1, Some(100), false);
        assert_eq!(preliminary(Some(&stale), false), Discourage);
        assert_eq!(preliminary(Some(&peer(100, None, true)), false), Discourage);
    }

    #[test]
    fn encryption_is_suggested_only_when_everyone_prefers_it() {
        let each = |entries: &[(AutocryptRecommendation, bool)]| -> Vec<_> {
            entries
                .iter()
                .enumerate()
                .map(|(index, (recommendation, mutual))| {
                    (format!("p{index}@example.org"), *recommendation, *mutual)
                })
                .collect()
        };
        let all_mutual = each(&[(Available, true), (Available, true)]);
        assert_eq!(combined(&all_mutual, true).recommendation, Encrypt);
        assert_eq!(combined(&all_mutual, false).recommendation, Available);
        let one_not = each(&[(Available, true), (Available, false)]);
        assert_eq!(combined(&one_not, true).recommendation, Available);
        let uncertain = each(&[(Available, true), (Discourage, true)]);
        let advice = combined(&uncertain, true);
        assert_eq!(advice.recommendation, Discourage);
        assert_eq!(advice.uncertain, ["p1@example.org"]);
        let missing = each(&[(Disable, true), (Discourage, true)]);
        assert_eq!(combined(&missing, true).recommendation, Disable);
        assert_eq!(combined(&[], true).recommendation, Disable);
    }
}
