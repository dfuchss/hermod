//! Domain authentication of received mail: DKIM signatures checked over the exact stored
//! bytes and DMARC alignment of the From domain (`mail-auth`), plus the
//! `Authentication-Results` of the account's own receiving server.
//!
//! Rules: opening a message never waits for DNS (the reader shows "checking…" and asks for
//! [`Engine::verify_domain`]); a final result is stored per message bytes, a temporary DNS
//! failure is not; lookups go through a cache with the records' TTLs and a timeout; the check
//! is a per-account setting (on by default), as the lookups tell the resolver which domains
//! send mail here. `Authentication-Results` claimed by any other server are never shown.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hermod_core::{AccountId, MessageId};
use hermod_protocol::{
    DkimOutcome, DkimSignatureResult, DmarcOutcome, DmarcPolicy, DmarcSummary, DomainCheck,
    DomainVerification, MessageAuthentication, ServerAuthentication,
};
use mail_auth::dmarc::verify::DmarcParameters;
use mail_auth::hickory_resolver::config::{ResolverConfig, ResolverOpts};
use mail_auth::{
    AuthenticatedMessage, DkimOutput, DkimResult, DmarcResult, DnsCache, Mx, Negative, Parameters,
    RecordSet, ResolverCache, SpfOutput, TxtRecord,
};
use serde::{Deserialize, Serialize};

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::operations::MailboxRole;

/// How long one whole check (every lookup of it) may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
/// How long one DNS query may take.
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// Cached answers per record type; the cache starts over when it is full.
const CACHE_LIMIT: usize = 4096;
/// The longest an answer is kept, whatever its TTL.
const MAX_TTL: Duration = Duration::from_hours(6);
/// The longest an answer that a name does not exist is kept (its SOA minimum, but no longer):
/// a DKIM key or DMARC record missing for a moment must not stay missing for hours.
const MAX_NEGATIVE_TTL: Duration = Duration::from_mins(15);

/// The DKIM/DMARC checker: `mail-auth` with a DNS resolver and a cache.
pub struct MailAuthenticator {
    authenticator: mail_auth::MessageAuthenticator,
    cache: DnsCaches,
    /// The time one check may take ([`CHECK_TIMEOUT`]).
    check_timeout: Duration,
}

impl std::fmt::Debug for MailAuthenticator {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MailAuthenticator")
    }
}

impl MailAuthenticator {
    /// Uses the system's resolver (`/etc/resolv.conf`, the Windows registry).
    pub fn system() -> Result<Self, Error> {
        let (config, mut options) = mail_auth::hickory_resolver::system_conf::read_system_conf()
            .map_err(|error| Error::Authentication(error.to_string()))?;
        options.timeout = QUERY_TIMEOUT;
        options.attempts = 1;
        Self::with_resolver(config, options)
    }

    fn with_resolver(config: ResolverConfig, options: ResolverOpts) -> Result<Self, Error> {
        let authenticator = mail_auth::MessageAuthenticator::new(config, options)
            .map_err(|error| Error::Authentication(error.to_string()))?
            .with_max_negative_ttl(MAX_NEGATIVE_TTL);
        Ok(Self {
            authenticator,
            cache: DnsCaches::default(),
            check_timeout: CHECK_TIMEOUT,
        })
    }

    /// Checks the DKIM signatures of `raw` and DMARC for its From domain, all lookups together
    /// within [`CHECK_TIMEOUT`]; an error (why, for people) when a temporary failure (timeout, DNS
    /// unreachable) left the result open.
    async fn check(&self, raw: &[u8]) -> Result<StoredCheck, String> {
        tokio::time::timeout(self.check_timeout, self.check_now(raw))
            .await
            .map_err(|_| "the DNS lookups timed out".to_owned())?
    }

    async fn check_now(&self, raw: &[u8]) -> Result<StoredCheck, String> {
        let Some(message) = AuthenticatedMessage::parse(raw) else {
            return Ok(StoredCheck::default());
        };
        let parameters = Parameters::new(&message).with_cache(&self.cache);
        // `parse` is strict: a signature with a body length (`l=`), which would let anyone
        // append unsigned text, is an error (neutral) and never counts for DMARC.
        let dkim = self.authenticator.verify_dkim(parameters).await;
        // A mail client does not know the IP address the mail came from, so SPF stays out:
        // DMARC can only pass through an aligned DKIM signature here.
        let spf = SpfOutput::new(String::new());
        let dmarc_parameters = Parameters::new(DmarcParameters::new(&message, &dkim, "", &spf))
            .with_cache(&self.cache);
        let dmarc = self.authenticator.verify_dmarc(dmarc_parameters).await;
        let from_domain = dmarc.domain().to_ascii_lowercase();
        let check = DomainCheck {
            signatures: dkim
                .iter()
                .map(|output| signature_result(output, &from_domain))
                .collect(),
            dmarc: (!from_domain.is_empty()).then(|| DmarcSummary {
                domain: from_domain.clone(),
                outcome: dmarc_outcome(&dmarc.result()),
                policy: match dmarc.policy() {
                    mail_auth::dmarc::Policy::Reject => DmarcPolicy::Reject,
                    mail_auth::dmarc::Policy::Quarantine => DmarcPolicy::Quarantine,
                    _ => DmarcPolicy::None,
                },
            }),
        };
        if let Some(reason) = temporary_failure(&check) {
            return Err(reason);
        }
        let autocrypt_signed = self.autocrypt_signed(raw, &message, &dkim, &spf).await;
        Ok(StoredCheck {
            check,
            autocrypt_signed,
        })
    }

    /// Whether a passing DKIM signature that DMARC aligns with the `From` domain (without a
    /// DMARC record: one by exactly that domain) signs every `Autocrypt` header of `raw`. A
    /// signature covers as many instances of a field as its `h=` names it (RFC 6376 5.4.2,
    /// from the bottom up), so a header added above a signed one is unsigned. Anyone can
    /// replay a fresh signed mail with an `Autocrypt` header of their own when the signature
    /// leaves it out, so only such a signature lets the key be learned; SPF never counts.
    async fn autocrypt_signed<'x>(
        &self,
        raw: &[u8],
        message: &'x AuthenticatedMessage<'x>,
        dkim: &[DkimOutput<'x>],
        spf: &'x SpfOutput,
    ) -> bool {
        let headers = autocrypt_headers(raw);
        if headers == 0 {
            return false;
        }
        let covering: Vec<DkimOutput<'x>> = dkim
            .iter()
            .filter(|output| {
                matches!(output.result(), DkimResult::Pass)
                    && output
                        .signature()
                        .is_some_and(|signature| signed_autocrypt(&signature.h) >= headers)
            })
            .cloned()
            .collect();
        if covering.is_empty() {
            return false;
        }
        let parameters = Parameters::new(DmarcParameters::new(message, &covering, "", spf))
            .with_cache(&self.cache);
        let dmarc = self.authenticator.verify_dmarc(parameters).await;
        match dmarc.dkim_result() {
            DmarcResult::Pass => true,
            // No DMARC record: only the From domain's own signature speaks for it.
            DmarcResult::None => {
                !dmarc.domain().is_empty()
                    && covering.iter().any(|output| {
                        output.signature().is_some_and(|signature| {
                            signature.d.eq_ignore_ascii_case(dmarc.domain())
                        })
                    })
            }
            _ => false,
        }
    }
}

/// What is kept of one check: the result the reader shows and whether the `Autocrypt`
/// header is signed for the `From` domain ([`MailAuthenticator::autocrypt_signed`]; absent in
/// results stored before it was checked, which then teach no key).
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct StoredCheck {
    #[serde(flatten)]
    check: DomainCheck,
    #[serde(default)]
    autocrypt_signed: bool,
}

/// How many `Autocrypt` fields the message header of `raw` has (a field name compared
/// case-insensitively, as DKIM does; `Autocrypt-Gossip` is another field).
fn autocrypt_headers(raw: &[u8]) -> usize {
    raw.split(|byte| *byte == b'\n')
        .take_while(|line| !line.is_empty() && *line != b"\r")
        .filter(|line| !line.starts_with(b" ") && !line.starts_with(b"\t"))
        .filter_map(|line| {
            line.iter()
                .position(|byte| *byte == b':')
                .map(|end| &line[..end])
        })
        .filter(|name| name.trim_ascii().eq_ignore_ascii_case(b"autocrypt"))
        .count()
}

/// How many times the signed field list `h=` names `Autocrypt`.
fn signed_autocrypt(signed: &[String]) -> usize {
    signed
        .iter()
        .filter(|name| name.trim().eq_ignore_ascii_case("autocrypt"))
        .count()
}

/// Whether the signing domain `domain` is the From domain or below it (relaxed alignment
/// without the public suffix list: a signature by a parent domain is not counted as aligned
/// here, DMARC decides that). For the reader only: whether a sender counts as verified is
/// decided by DMARC, which honours `adkim=s` ([`crate::remote_images::domain_verified`]).
fn aligned(domain: &str, from_domain: &str) -> bool {
    !from_domain.is_empty()
        && (domain == from_domain
            || domain
                .strip_suffix(from_domain)
                .is_some_and(|prefix| prefix.ends_with('.')))
}

/// Whether `error` is mail-auth's "signature expired": the expiry (`x=`) lay before the time
/// of the check, so nothing else of the signature was evaluated.
fn is_expiry(error: &mail_auth::Error) -> bool {
    matches!(
        error,
        mail_auth::Error::Dkim(mail_auth::dkim::DkimError::SignatureExpired)
    )
}

fn signature_result(output: &DkimOutput<'_>, from_domain: &str) -> DkimSignatureResult {
    let expired = matches!(output.result(), DkimResult::Neutral(error) if is_expiry(error));
    let (outcome, reason) = match output.result() {
        DkimResult::Pass => (DkimOutcome::Pass, None),
        // A changed signed body is as broken as a failing signature, for the reader.
        DkimResult::Fail(error)
        | DkimResult::Neutral(
            error @ mail_auth::Error::Dkim(mail_auth::dkim::DkimError::BodyHashMismatch),
        ) => (DkimOutcome::Fail, Some(error)),
        DkimResult::Neutral(error) => (DkimOutcome::Neutral, Some(error)),
        DkimResult::TempError(error) => (DkimOutcome::TempError, Some(error)),
        DkimResult::PermError(error) => (DkimOutcome::PermError, Some(error)),
        DkimResult::None => (DkimOutcome::PermError, None),
    };
    let domain = output
        .signature()
        .map_or_else(String::new, |signature| signature.d.to_ascii_lowercase());
    let now = u64::try_from(hermod_protocol::unix_now()).unwrap_or_default();
    let expired_on = output
        .signature()
        .filter(|_| expired)
        .and_then(|signature| expiry_date(signature.x, signature.t, now));
    DkimSignatureResult {
        aligned: aligned(&domain, from_domain),
        domain,
        outcome,
        reason: reason.map(ToString::to_string),
        expired,
        expired_on,
    }
}

/// The date an expired signature with expiry `x` and signing time `t` (`0`: absent) expired,
/// if it makes sense at `now`: mail-auth also calls a signature expired whose `x` is not after
/// its `t`, so a forged one may carry any `x`. Only an `x` in the past (and after `t`) is a
/// date to show.
fn expiry_date(x: u64, t: u64, now: u64) -> Option<i64> {
    (x > 0 && x < now && (t == 0 || x > t))
        .then(|| i64::try_from(x).ok())
        .flatten()
}

/// Marks the expired signatures of a result stored before [`DkimSignatureResult::expired`]
/// was kept, by the reason mail-auth gave (their expiry date is not known). Only the
/// explanation changes, never the outcome.
fn mark_expired(check: &mut DomainCheck) {
    let expired = mail_auth::Error::Dkim(mail_auth::dkim::DkimError::SignatureExpired).to_string();
    for signature in &mut check.signatures {
        if signature.outcome == DkimOutcome::Neutral
            && signature.reason.as_deref() == Some(expired.as_str())
        {
            signature.expired = true;
        }
    }
}

fn dmarc_outcome(result: &DmarcResult) -> DmarcOutcome {
    match result {
        DmarcResult::Pass => DmarcOutcome::Pass,
        DmarcResult::Fail(_) => DmarcOutcome::Fail,
        DmarcResult::TempError(_) => DmarcOutcome::TempError,
        DmarcResult::PermError(_) => DmarcOutcome::PermError,
        DmarcResult::None => DmarcOutcome::None,
    }
}

/// Why `check` is not final (a lookup failed for now), for people; `None` if it is final.
fn temporary_failure(check: &DomainCheck) -> Option<String> {
    let dkim = check
        .signatures
        .iter()
        .find(|signature| signature.outcome == DkimOutcome::TempError)
        .map(|signature| {
            format!(
                "the DKIM key of {} could not be looked up ({})",
                signature.domain,
                signature.reason.as_deref().unwrap_or("no reason given")
            )
        });
    dkim.or_else(|| {
        check
            .dmarc
            .as_ref()
            .filter(|dmarc| dmarc.outcome == DmarcOutcome::TempError)
            .map(|dmarc| {
                format!(
                    "the DMARC policy of {} could not be looked up",
                    dmarc.domain
                )
            })
    })
}

/// Whether `authserv_id` names the account's own receiving server: only the id configured
/// for the account counts. Without one, no `Authentication-Results` are trusted: a server that
/// adds none of its own lets the sender's forged field through at the top, and any name
/// derived from the incoming host (itself, or a host in its parent domain) is guessable.
pub(crate) fn is_own_server(config: &AccountConfig, authserv_id: &str) -> bool {
    let normalize = |id: &str| id.trim().trim_end_matches('.').to_ascii_lowercase();
    config
        .authentication
        .authserv_id
        .as_deref()
        .map(normalize)
        .is_some_and(|configured| !configured.is_empty() && configured == normalize(authserv_id))
}

/// The results the account's own server added: the topmost `Authentication-Results` field, if
/// it has the server's authserv-id. Never a field further down, even with that id: it was
/// there before the last server saw the mail (a server removes fields claiming its own id
/// only, RFC 8601 5), so when the own server added none, or one under another id, a lower
/// field may be the sender's forgery.
pub(crate) fn server_results(raw: &[u8], config: &AccountConfig) -> Option<ServerAuthentication> {
    let own = hermod_mime::topmost_authentication_results(raw)
        .filter(|results| is_own_server(config, &results.authserv_id))?;
    let result = |method: &str| own.result(method).map(str::to_owned);
    Some(ServerAuthentication {
        spf: result("spf"),
        dkim: result("dkim"),
        dmarc: result("dmarc"),
        authserv_id: own.authserv_id,
    })
}

impl<C: Connector> Engine<C> {
    /// What the reader shows at once: the stored DKIM/DMARC result (or that it is pending or
    /// off) and the own server's results. Never does DNS. Mail in Sent or Drafts is not
    /// checked ([`Self::in_own_mailbox`]); mail from the user's own address elsewhere is,
    /// since it may be forged ([`MessageAuthentication::own_sender`]).
    pub(crate) async fn known_authentication(
        &self,
        message: MessageId,
        raw: &[u8],
        config: Option<&AccountConfig>,
    ) -> Result<MessageAuthentication, Error> {
        let server = config.and_then(|config| server_results(raw, config));
        let enabled = match config {
            Some(config) if self.authenticator.is_some() && config.authentication.check_dkim => {
                !self.in_own_mailbox(message, &config.id).await?
            }
            _ => false,
        };
        let verification = if enabled {
            match self.stored_check(message).await? {
                Some(check) => DomainVerification::Checked { check },
                None => DomainVerification::Pending,
            }
        } else {
            DomainVerification::Off
        };
        Ok(MessageAuthentication {
            verification,
            server,
            own_sender: self.is_own_sender(raw),
        })
    }

    /// Whether each `From` address of `raw` is one of the user's own (an identity or login of
    /// any account).
    fn is_own_sender(&self, raw: &[u8]) -> bool {
        let from = hermod_mime::sender_addresses(raw);
        let own = self.own_identity_addresses();
        !from.is_empty()
            && from
                .iter()
                .all(|address| own.contains(&address.trim().to_ascii_lowercase()))
    }

    /// Whether `message` lies in the account's Sent or Drafts mailbox (found by special use,
    /// else by name, like everywhere): the user's own mail, which Hermod does not check for
    /// DKIM and DMARC. Mail waiting in the outbox is no stored message at all.
    async fn in_own_mailbox(&self, message: MessageId, account: &AccountId) -> Result<bool, Error> {
        let account = account.clone();
        self.store
            .try_run(move |store| {
                let mailbox = store.message_location(message)?.mailbox;
                for role in [MailboxRole::Sent, MailboxRole::Drafts] {
                    if role
                        .find(store, &account)?
                        .is_some_and(|found| found.id == mailbox)
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .await
    }

    async fn stored_check(&self, message: MessageId) -> Result<Option<DomainCheck>, Error> {
        Ok(self
            .stored_authentication(message)
            .await?
            .map(|stored| stored.check))
    }

    async fn stored_authentication(
        &self,
        message: MessageId,
    ) -> Result<Option<StoredCheck>, Error> {
        let stored = self
            .store
            .read(move |store| store.message_authentication(message))
            .await?;
        Ok(stored
            .and_then(|json| serde_json::from_str::<StoredCheck>(&json).ok())
            .map(|mut stored| {
                mark_expired(&mut stored.check);
                stored
            }))
    }

    /// Checks DKIM and DMARC of a stored message with DNS (unless done before or turned off
    /// for its account) and keeps a final result. Takes up to a few seconds: the reader calls
    /// it after showing the message. A verified message's `Autocrypt` header is taken then
    /// ([`Engine::learn_autocrypt`]).
    /// A message not downloaded yet (too large to download by itself) is not checked: its
    /// body is not here.
    pub async fn verify_domain(&self, message: MessageId) -> Result<MessageAuthentication, Error> {
        let raw = match self.raw_message(message).await {
            Err(Error::NotDownloaded(_)) => {
                let reason = "the message is not downloaded yet";
                return self.unchecked_authentication(message, reason).await;
            }
            Err(Error::TooLargeToOpen(_)) => {
                let reason = "the message is too large to check";
                return self.unchecked_authentication(message, reason).await;
            }
            raw => raw?,
        };
        let authentication = self.verify_raw_domain(message, &raw).await?;
        // Only Hermod's own check counts here, never the server's verdict: a DMARC pass may
        // rest on SPF or on a signature that leaves the `Autocrypt` header out.
        if matches!(
            authentication.verification,
            DomainVerification::Checked { .. }
        ) && self
            .stored_authentication(message)
            .await?
            .is_some_and(|stored| stored.autocrypt_signed)
        {
            self.learn_autocrypt(message, &raw).await?;
        }
        Ok(authentication)
    }

    /// The server's results for a message whose body is not here or too large to read into
    /// memory (from its stand-in or start), and no check of Hermod's own (`reason`).
    async fn unchecked_authentication(
        &self,
        message: MessageId,
        reason: &str,
    ) -> Result<MessageAuthentication, Error> {
        let stand_in = self.readable_raw(message).await?;
        let account = self
            .store
            .run(move |store| store.message_location(message))
            .await?
            .account;
        let config = self.account(&account).ok();
        let known = self
            .known_authentication(message, &stand_in, config.as_ref())
            .await?;
        let verification = match known.verification {
            DomainVerification::Pending => DomainVerification::Failed {
                reason: reason.to_owned(),
            },
            other => other,
        };
        Ok(MessageAuthentication {
            verification,
            ..known
        })
    }

    async fn verify_raw_domain(
        &self,
        message: MessageId,
        raw: &[u8],
    ) -> Result<MessageAuthentication, Error> {
        let account = self
            .store
            .run(move |store| store.message_location(message))
            .await?
            .account;
        let config = self.account(&account).ok();
        let known = self
            .known_authentication(message, raw, config.as_ref())
            .await?;
        let (DomainVerification::Pending, Some(authenticator)) =
            (&known.verification, &self.authenticator)
        else {
            return Ok(known);
        };
        let verification = match authenticator.check(raw).await {
            Ok(stored) => {
                let json = serde_json::to_string(&stored)
                    .map_err(|error| Error::Authentication(error.to_string()))?;
                self.store
                    .run(move |store| store.set_message_authentication(message, &json))
                    .await?;
                DomainVerification::Checked {
                    check: stored.check,
                }
            }
            Err(reason) => DomainVerification::Failed { reason },
        };
        Ok(MessageAuthentication {
            verification,
            ..known
        })
    }
}

/// One record type's cache: answers until their TTL (at most [`MAX_TTL`]) passes.
struct MapCache<K, V>(Mutex<HashMap<K, (V, Instant)>>);

impl<K, V> Default for MapCache<K, V> {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

impl<K: Hash + Eq, V: Clone> ResolverCache<K, V> for MapCache<K, V> {
    fn get<Q>(&self, name: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let map = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (value, expires) = map.get(name)?;
        (*expires > Instant::now()).then(|| value.clone())
    }

    fn remove<Q>(&self, name: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(name)
            .map(|(value, _)| value)
    }

    fn insert(&self, key: K, value: V, valid_until: Instant) {
        let mut map = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.len() >= CACHE_LIMIT {
            map.clear();
        }
        let valid_until = valid_until.min(Instant::now() + MAX_TTL);
        map.insert(key, (value, valid_until));
    }
}

type Answer<T> = Result<RecordSet<T>, Negative>;

/// The caches of the lookups DKIM and DMARC make (TXT, and A for DMARC's `np` check).
#[derive(Default)]
struct DnsCaches {
    txt: MapCache<Box<str>, TxtRecord>,
    ipv4: MapCache<Box<str>, Answer<Ipv4Addr>>,
}

impl DnsCache for DnsCaches {
    type Txt = MapCache<Box<str>, TxtRecord>;
    type Mx = MapCache<Box<str>, Answer<Mx>>;
    type Ipv4 = MapCache<Box<str>, Answer<Ipv4Addr>>;
    type Ipv6 = MapCache<Box<str>, Answer<Ipv6Addr>>;
    type Ptr = MapCache<IpAddr, Answer<Box<str>>>;

    fn txt(&self) -> Option<&Self::Txt> {
        Some(&self.txt)
    }

    fn mx(&self) -> Option<&Self::Mx> {
        None
    }

    fn ipv4(&self) -> Option<&Self::Ipv4> {
        Some(&self.ipv4)
    }

    fn ipv6(&self) -> Option<&Self::Ipv6> {
        None
    }

    fn ptr(&self) -> Option<&Self::Ptr> {
        None
    }
}

/// Planted DNS answers for tests (feature `test-dns`): an authenticator that trusts them could
/// be told any DKIM key, so they never reach the app or the CLI (scripts/check.sh).
#[cfg(any(test, feature = "test-dns"))]
mod planted {
    use super::{Duration, Error, Instant, MailAuthenticator, ResolverConfig, ResolverOpts};
    use mail_auth::dns::TxtRecordParser;
    use mail_auth::hickory_resolver::proto::op::ResponseCode;
    use mail_auth::{DnsError, ResolverCache, TxtRecord};

    impl MailAuthenticator {
        /// Without any name server: only what the cache holds is known (tests put records there
        /// with [`Self::with_txt_record`]), every other lookup fails at once. Never touches the
        /// network.
        pub fn offline() -> Result<Self, Error> {
            Self::with_resolver(
                ResolverConfig::from_parts(None, Vec::new(), Vec::new()),
                ResolverOpts::default(),
            )
        }

        /// Puts the TXT record `value` (a DKIM key `v=DKIM1; ...` or a DMARC policy
        /// `v=DMARC1; ...`) for `name` into the cache, or with `None` the answer that `name` does
        /// not exist; it stays for an hour.
        pub fn with_txt_record(self, name: &str, value: Option<&str>) -> Result<Self, Error> {
            let record = match value {
                None => TxtRecord::Error(mail_auth::Error::Dns(DnsError::RecordNotFound(
                    ResponseCode::NXDomain,
                ))),
                Some(value) if value.trim_start().starts_with("v=DMARC1") => {
                    mail_auth::dmarc::DmarcRecord::parse(value.as_bytes())
                        .map(TxtRecord::from)
                        .map_err(|error| Error::Authentication(error.to_string()))?
                }
                Some(value) => mail_auth::dkim::DomainKey::parse(value.as_bytes())
                    .map(TxtRecord::from)
                    .map_err(|error| Error::Authentication(error.to_string()))?,
            };
            let key = fqdn(name);
            self.cache.txt.insert(
                key.into_boxed_str(),
                record,
                Instant::now() + Duration::from_hours(1),
            );
            Ok(self)
        }
    }

    fn fqdn(name: &str) -> String {
        let mut name = name.trim().to_ascii_lowercase();
        if !name.ends_with('.') {
            name.push('.');
        }
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_auth::hickory_resolver::config::{ConnectionConfig, NameServerConfig};
    use mail_auth::hickory_resolver::proto::op::ResponseCode;
    use mail_auth::hickory_resolver::proto::op::{Message, OpCode};
    use mail_auth::hickory_resolver::proto::rr::rdata::SOA;
    use mail_auth::hickory_resolver::proto::rr::{Name, RData, Record};

    fn signed_message() -> String {
        let key = mail_auth::crypto::Ed25519Key::generate_pkcs8()
            .and_then(|pkcs8| mail_auth::crypto::Ed25519Key::from_pkcs8_der(&pkcs8))
            .expect("key");
        let message = "From: <a@example.com>\r\nSubject: x\r\n\r\nx\r\n";
        let signature = mail_auth::dkim::DkimSigner::from_key(key)
            .domain("example.com")
            .selector("ed")
            .headers(["From", "Subject"])
            .sign(message.as_bytes())
            .expect("sign");
        format!(
            "{}{message}",
            mail_auth::headers::HeaderWriter::to_header(&signature)
        )
    }

    fn resolver_at(socket: &std::net::UdpSocket, timeout: Duration) -> MailAuthenticator {
        let mut connection = ConnectionConfig::udp();
        connection.port = socket.local_addr().expect("address").port();
        let server = NameServerConfig::new(IpAddr::V4(Ipv4Addr::LOCALHOST), true, vec![connection]);
        let mut options = ResolverOpts::default();
        options.timeout = timeout;
        options.attempts = 1;
        MailAuthenticator::with_resolver(
            ResolverConfig::from_parts(None, Vec::new(), vec![server]),
            options,
        )
        .expect("authenticator")
    }

    /// A local name server that answers every query with NXDOMAIN and an SOA whose TTL and
    /// minimum are a day.
    fn nxdomain_server(socket: &std::net::UdpSocket) {
        let mut buffer = [0_u8; 512];
        while let Ok((length, peer)) = socket.recv_from(&mut buffer) {
            let Ok(query) = Message::from_vec(&buffer[..length]) else {
                continue;
            };
            let mut answer = Message::response(query.metadata.id, OpCode::Query);
            answer.metadata.recursion_desired = query.metadata.recursion_desired;
            answer.metadata.recursion_available = true;
            answer.metadata.response_code = ResponseCode::NXDomain;
            for question in query.queries {
                answer.add_query(question);
            }
            let zone = Name::from_ascii("example.com.").expect("name");
            let soa = SOA::new(zone.clone(), zone.clone(), 1, 3600, 600, 86400, 86400);
            answer.add_authority(Record::from_rdata(zone, 86400, RData::SOA(soa)));
            let _ = socket.send_to(&answer.to_vec().expect("encode"), peer);
        }
    }

    /// A name that does not exist is believed for at most [`MAX_NEGATIVE_TTL`], however long
    /// its zone's SOA says.
    #[tokio::test]
    async fn a_missing_name_is_cached_briefly() {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        let authenticator = resolver_at(&socket, Duration::from_secs(2));
        std::thread::spawn(move || nxdomain_server(&socket));
        let started = Instant::now();
        let check = authenticator
            .check(signed_message().as_bytes())
            .await
            .expect("final");
        assert_eq!(check.check.signatures[0].outcome, DkimOutcome::PermError);
        let cache = authenticator
            .cache
            .txt
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_, expires) = cache.get("ed._domainkey.example.com.").expect("cached");
        assert!(*expires <= started + MAX_NEGATIVE_TTL + Duration::from_secs(5));
    }

    /// The DKIM and the DMARC lookups share one time limit: each alone fits into it, both
    /// together do not.
    #[tokio::test]
    async fn the_whole_check_has_one_time_limit() {
        // A local name server that never answers (no network).
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        let mut authenticator = resolver_at(&silent, Duration::from_millis(300));
        authenticator.check_timeout = Duration::from_millis(900);
        let raw = signed_message();
        let started = Instant::now();
        let result = authenticator.check(raw.as_bytes()).await;
        // Only the whole check's limit gives this error; the bound leaves slow CI machines room.
        assert_eq!(result, Err("the DNS lookups timed out".to_owned()));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn every_autocrypt_field_of_the_header_is_counted() {
        let raw = b"autocrypt: addr=a@example.com; keydata=AA\r\n\tBB\r\nAutocrypt-Gossip: x\r\n\
                    Subject: Autocrypt: no\r\nAUTOCRYPT : addr=b@example.com\r\n\r\n\
                    Autocrypt: in the body\r\n";
        assert_eq!(autocrypt_headers(raw), 2);
        assert_eq!(autocrypt_headers(b"Autocrypt: x\n\nAutocrypt: y\n"), 1);
        assert_eq!(autocrypt_headers(b"From: a@example.com\r\n\r\n"), 0);
    }

    #[test]
    fn a_signature_covers_as_many_autocrypt_fields_as_it_names() {
        let signed = |names: &[&str]| {
            signed_autocrypt(
                &names
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(signed(&["From", "Subject"]), 0);
        assert_eq!(signed(&["From", "autocrypt", "Autocrypt-Gossip"]), 1);
        assert_eq!(signed(&["Autocrypt", "From", "AUTOCRYPT"]), 2);
    }

    /// Only a past expiry after the signing time is a date: a forged signature may carry any.
    #[test]
    fn only_a_past_expiry_after_the_signing_time_is_shown() {
        let now = 1_800_000_000;
        assert_eq!(
            expiry_date(1_600_000_000, 1_500_000_000, now),
            Some(1_600_000_000)
        );
        assert_eq!(expiry_date(1_600_000_000, 0, now), Some(1_600_000_000));
        // In the future (reported as expired because `x <= t`).
        assert_eq!(expiry_date(1_900_000_000, 1_900_000_000, now), None);
        // `x` not after `t`.
        assert_eq!(expiry_date(1_500_000_000, 1_600_000_000, now), None);
        assert_eq!(expiry_date(1_500_000_000, 1_500_000_000, now), None);
        // Beyond any calendar, or beyond an i64.
        assert_eq!(expiry_date(u64::MAX, u64::MAX, now), None);
        assert_eq!(expiry_date(u64::MAX, 0, u64::MAX), None);
        assert_eq!(expiry_date(0, 0, now), None);
    }

    /// Results stored before the expiry was kept: only a neutral "signature expired" is
    /// marked, with its outcome unchanged; the stored JSON keeps its shape.
    #[test]
    fn old_expired_results_are_marked_when_read() {
        let json = r#"{"signatures":[
            {"domain":"example.com","aligned":true,"outcome":"neutral","reason":"Signature expired"},
            {"domain":"example.com","aligned":true,"outcome":"neutral","reason":"Body length tag"},
            {"domain":"other.net","aligned":false,"outcome":"fail","reason":"Signature expired"}],
            "dmarc":{"domain":"example.com","outcome":"fail","policy":"reject"}}"#;
        let mut stored: StoredCheck = serde_json::from_str(json).expect("stored result");
        mark_expired(&mut stored.check);
        let marked: Vec<(bool, DkimOutcome)> = stored
            .check
            .signatures
            .iter()
            .map(|signature| (signature.expired, signature.outcome))
            .collect();
        assert_eq!(
            marked,
            [
                (true, DkimOutcome::Neutral),
                (false, DkimOutcome::Neutral),
                (false, DkimOutcome::Fail)
            ]
        );
        assert!(
            stored
                .check
                .signatures
                .iter()
                .all(|it| it.expired_on.is_none())
        );
        // The aligned `l=` signature was evaluated, so the failure is not only expiry.
        assert!(!stored.check.dmarc_fails_on_expiry());
        stored.check.signatures.remove(1);
        assert!(stored.check.dmarc_fails_on_expiry());
        let written = serde_json::to_string(&stored.check.signatures[1]).expect("json");
        assert!(written.contains("\"fail\""), "{written}");
        assert!(!written.contains("\"expired"), "{written}");
    }
}
