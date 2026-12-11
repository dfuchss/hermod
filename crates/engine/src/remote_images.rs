//! Remote images of the open message: blocked unless the user loads them once, or the
//! sender (or its domain) is on the list and genuine. The engine fetches them
//! ([`crate::remote_fetch`]) and puts them into the HTML as `data:` URLs; the webview never
//! loads anything remote.
//!
//! The list keys on the `From` address, which anyone can write. So a listed sender's mail
//! loads on its own only if its domain is verified ([`domain_verified`]: DMARC `pass`, or
//! without a DMARC record a passing DKIM signature of the `From` domain itself). A forged
//! sender cannot make Hermod fetch anything; within a verified domain, the address itself is
//! the domain's word (as everywhere in mail). Encrypted mail never loads on its own: that
//! would tell the sender it was decrypted. Decrypted mail never loads at all, not even once
//! on request: remote content in it could carry the plaintext out (EFAIL). Fetched images are cached in memory for the
//! session only, never on disk.

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::remote_fetch::{Fetcher, Image, Policy};
use base64::Engine as _;
use hermod_core::MessageId;
use hermod_protocol::{
    DisplayMessage, DkimOutcome, DmarcOutcome, DomainVerification, MessageAuthentication,
    RemoteImageLoad, RemoteImageRule, RemoteImageScope, RemoteImageSettings, RemoteImageState,
    RemoteImages,
};
use hermod_store::RemoteImageSender;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

/// Image bytes the session cache keeps at most (the oldest go first).
const CACHE_BYTES: usize = 48 * 1024 * 1024;
/// The most `data:` URL bytes put into one message's HTML (every reference counts): its
/// images' budget in base64, with room for the URLs' prefixes.
const MAX_SHOWN_BYTES: usize = crate::remote_fetch::MAX_MESSAGE_BYTES / 3 * 4 + 64 * 1024;

/// What the reader asks of the remote images while a message is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteRequest {
    /// Only say what there is and whether the sender is listed; load nothing.
    Status,
    Load(RemoteImageLoad),
}

/// What decides about a message's remote images besides its HTML.
pub(crate) struct RemoteContext<'a> {
    pub(crate) message: MessageId,
    /// The addresses of the (outer) `From` header.
    pub(crate) senders: &'a [String],
    /// The message is encrypted (decrypted or not).
    pub(crate) encrypted: bool,
    /// The message was decrypted for this view.
    pub(crate) decrypted: bool,
    /// The domain check shown with the message; brought up to date if a listed sender's
    /// images are to load.
    pub(crate) authentication: &'a mut MessageAuthentication,
}

/// Fetched images by URL, for this session only.
#[derive(Default)]
pub(crate) struct ImageCache(Mutex<CachedImages>);

#[derive(Default)]
struct CachedImages {
    /// `data:` URLs by image URL.
    urls: HashMap<String, Arc<str>>,
    order: VecDeque<String>,
    bytes: usize,
}

impl ImageCache {
    fn get(&self, url: &str) -> Option<Arc<str>> {
        self.lock().urls.get(url).cloned()
    }

    fn insert(&self, url: String, data_url: Arc<str>) {
        let mut cache = self.lock();
        if cache.urls.contains_key(&url) || data_url.len() > CACHE_BYTES {
            return;
        }
        cache.bytes += data_url.len();
        cache.order.push_back(url.clone());
        cache.urls.insert(url, data_url);
        while cache.bytes > CACHE_BYTES {
            let Some(oldest) = cache.order.pop_front() else {
                break;
            };
            if let Some(removed) = cache.urls.remove(&oldest) {
                cache.bytes -= removed.len();
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CachedImages> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<C: Connector> Engine<C> {
    /// The message again, with its remote images loaded as `load` asks: [`RemoteImageLoad::Once`]
    /// whatever the sender (the user clicked), [`RemoteImageLoad::Listed`] only for a listed,
    /// verified sender of mail that is not encrypted. See the module docs.
    pub async fn load_remote_images(
        &self,
        message: MessageId,
        load: RemoteImageLoad,
    ) -> Result<DisplayMessage, Error> {
        let prompt = match load {
            RemoteImageLoad::Once => hermod_gpg::PassphrasePrompt::Allow,
            RemoteImageLoad::Listed => hermod_gpg::PassphrasePrompt::Never,
        };
        self.open_message_with(message, prompt, RemoteRequest::Load(load))
            .await
    }

    /// The senders and domains whose mail loads remote images on its own.
    pub async fn remote_image_rules(&self) -> Result<Vec<RemoteImageRule>, Error> {
        let senders = self
            .store
            .read(hermod_store::Store::remote_image_senders)
            .await?;
        Ok(senders
            .into_iter()
            .map(|sender| match sender {
                RemoteImageSender::Address(value) => RemoteImageRule {
                    scope: RemoteImageScope::Sender,
                    value,
                },
                RemoteImageSender::Domain(value) => RemoteImageRule {
                    scope: RemoteImageScope::Domain,
                    value,
                },
            })
            .collect())
    }

    /// Puts mail from `sender` (an address), or from its whole domain, on the list.
    pub async fn allow_remote_images(
        &self,
        sender: &str,
        scope: RemoteImageScope,
    ) -> Result<(), Error> {
        let (_, domain) =
            split_address(sender).ok_or_else(|| Error::InvalidAddress(sender.to_owned()))?;
        let rule = RemoteImageRule {
            value: match scope {
                RemoteImageScope::Sender => sender.trim().to_owned(),
                RemoteImageScope::Domain => domain.to_owned(),
            },
            scope,
        };
        self.set_remote_image_rule(&rule, true).await
    }

    /// Adds `rule` to the list (`allow`) or takes it off.
    pub async fn set_remote_image_rule(
        &self,
        rule: &RemoteImageRule,
        allow: bool,
    ) -> Result<(), Error> {
        let value = rule.value.trim();
        let valid = match rule.scope {
            RemoteImageScope::Sender => split_address(value).is_some(),
            RemoteImageScope::Domain => is_domain(value.trim_start_matches('@')),
        };
        if !valid {
            return Err(Error::InvalidAddress(rule.value.clone()));
        }
        let sender = match rule.scope {
            RemoteImageScope::Sender => RemoteImageSender::Address(value.to_owned()),
            RemoteImageScope::Domain => RemoteImageSender::Domain(value.to_owned()),
        };
        self.store
            .run(move |store| store.set_remote_image_sender(&sender, allow))
            .await
    }

    pub async fn remote_image_settings(&self) -> Result<RemoteImageSettings, Error> {
        let allow_http = self
            .store
            .read(hermod_store::Store::remote_images_over_http)
            .await?;
        Ok(RemoteImageSettings { allow_http })
    }

    pub async fn set_remote_image_settings(
        &self,
        settings: RemoteImageSettings,
    ) -> Result<(), Error> {
        self.store
            .run(move |store| store.set_remote_images_over_http(settings.allow_http))
            .await
    }

    /// Fills or drops the remote image placeholders of `shown` as `request` asks; what the
    /// reader is told about them.
    pub(crate) async fn resolve_remote_images(
        &self,
        shown: &mut hermod_mime::DisplayMessage,
        mut context: RemoteContext<'_>,
        request: RemoteRequest,
    ) -> Result<RemoteImages, Error> {
        let urls = std::mem::take(&mut shown.remote_images);
        if urls.is_empty() || shown.sanitized_html.is_none() {
            shown.sanitized_html = shown.sanitized_html.take().map(|html| strip(&html));
            return Ok(RemoteImages::default());
        }
        let count = u32::try_from(urls.len()).unwrap_or(u32::MAX);
        let state = self.remote_state(&mut context, request).await?;
        let images = if state == RemoteImageState::Loaded {
            self.fetch_remote_images(&urls).await?
        } else {
            Vec::new()
        };
        let (html, shown_count) =
            fill(shown.sanitized_html.as_deref().unwrap_or_default(), &images);
        shown.sanitized_html = Some(html);
        Ok(RemoteImages {
            count,
            shown: shown_count,
            state,
        })
    }

    /// Whether the images load ([`RemoteImageState::Loaded`]) or why not.
    async fn remote_state(
        &self,
        context: &mut RemoteContext<'_>,
        request: RemoteRequest,
    ) -> Result<RemoteImageState, Error> {
        if context.decrypted {
            return Ok(RemoteImageState::Decrypted);
        }
        if request == RemoteRequest::Load(RemoteImageLoad::Once) {
            return Ok(RemoteImageState::Loaded);
        }
        // One sender, as signatures and DMARC need too.
        let [sender] = context.senders else {
            return Ok(RemoteImageState::Blocked);
        };
        let sender = sender.clone();
        let listed = self
            .store
            .read(move |store| store.remote_images_allowed(&sender))
            .await?;
        Ok(match (listed, context.encrypted, request) {
            (false, _, _) => RemoteImageState::Blocked,
            (true, true, _) => RemoteImageState::Encrypted,
            (true, false, RemoteRequest::Status) => RemoteImageState::Listed,
            (true, false, RemoteRequest::Load(_)) if self.sender_verified(context).await? => {
                RemoteImageState::Loaded
            }
            (true, false, RemoteRequest::Load(_)) => RemoteImageState::Unverified,
        })
    }

    /// The `data:` URL of each of `urls` that could be fetched (from the session cache if it
    /// was before); None for the others.
    async fn fetch_remote_images(&self, urls: &[String]) -> Result<Vec<Option<Arc<str>>>, Error> {
        let policy = Policy::new(self.remote_image_settings().await?.allow_http);
        let allowed = |url: &str| url::Url::parse(url).is_ok_and(|url| policy.check(&url).is_ok());
        let mut images: Vec<Option<Arc<str>>> = urls
            .iter()
            .map(|url| self.remote_cache.get(url).filter(|_| allowed(url)))
            .collect();
        let missing: Vec<(usize, String)> = urls
            .iter()
            .enumerate()
            .filter(|(index, _)| images[*index].is_none())
            .map(|(index, url)| (index, url.clone()))
            .collect();
        if missing.is_empty() {
            return Ok(images);
        }
        let Ok(client) = Fetcher::new(policy) else {
            return Ok(images);
        };
        let fetched = client
            .fetch_all(missing.iter().map(|(_, url)| url.clone()).collect())
            .await;
        for ((index, url), result) in missing.into_iter().zip(fetched) {
            if let Ok(image) = result {
                let data_url = data_url(&image);
                self.remote_cache.insert(url, Arc::clone(&data_url));
                images[index] = Some(data_url);
            }
        }
        Ok(images)
    }
}

impl<C: Connector> Engine<C> {
    /// Brings `context`'s domain check up to date (with DNS if it was never made) and says
    /// whether the `From` domain is verified.
    pub(crate) async fn sender_verified(
        &self,
        context: &mut RemoteContext<'_>,
    ) -> Result<bool, Error> {
        if matches!(
            context.authentication.verification,
            DomainVerification::Pending
        ) {
            *context.authentication = self.verify_domain(context.message).await?;
        }
        Ok(domain_verified(context.authentication))
    }
}

/// Whether the `From` domain is verified: by Hermod's own check, DMARC `pass` where the domain
/// publishes a DMARC record (which alone knows whether a subdomain's signature aligns, `adkim`),
/// else a passing DKIM signature by exactly the `From` domain; or DMARC `pass` as the user's
/// own server found it.
pub(crate) fn domain_verified(authentication: &MessageAuthentication) -> bool {
    let checked = match &authentication.verification {
        DomainVerification::Checked { check } => {
            check
                .dmarc
                .as_ref()
                .is_some_and(|dmarc| match dmarc.outcome {
                    DmarcOutcome::None => check.signatures.iter().any(|signature| {
                        signature.outcome == DkimOutcome::Pass && signature.domain == dmarc.domain
                    }),
                    outcome => outcome == DmarcOutcome::Pass,
                })
        }
        _ => false,
    };
    let server = authentication
        .server
        .as_ref()
        .and_then(|server| server.dmarc.as_deref())
        .is_some_and(|dmarc| dmarc.eq_ignore_ascii_case("pass"));
    checked || server
}

fn data_url(image: &Image) -> Arc<str> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(&image.bytes);
    Arc::from(format!("data:{};base64,{encoded}", image.mime_type))
}

/// `html` with the fetched `images` put in (each reference counting against the budget) and
/// every other placeholder dropped; how many distinct images it shows.
fn fill(html: &str, images: &[Option<Arc<str>>]) -> (String, u32) {
    let mut budget = MAX_SHOWN_BYTES;
    let mut shown = HashSet::new();
    let html = hermod_mime::fill_remote_images(html, |index| {
        let url = images.get(index)?.as_deref()?;
        budget = budget.checked_sub(url.len())?;
        shown.insert(index);
        Some(url.to_owned())
    });
    (html, u32::try_from(shown.len()).unwrap_or(u32::MAX))
}

/// `html` without any remote image placeholder.
fn strip(html: &str) -> String {
    hermod_mime::fill_remote_images(html, |_| None)
}

/// The local part and the domain of an address with both.
fn split_address(address: &str) -> Option<(&str, &str)> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    (!local.is_empty() && is_domain(domain)).then_some((local, domain))
}

fn is_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '.' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_protocol::{DkimSignatureResult, DmarcSummary, DomainCheck, ServerAuthentication};

    fn checked(
        signatures: Vec<DkimSignatureResult>,
        dmarc: Option<DmarcOutcome>,
    ) -> MessageAuthentication {
        MessageAuthentication {
            verification: DomainVerification::Checked {
                check: DomainCheck {
                    signatures,
                    dmarc: dmarc.map(|outcome| DmarcSummary {
                        domain: "shop.example".to_owned(),
                        outcome,
                        policy: hermod_protocol::DmarcPolicy::None,
                    }),
                },
            },
            server: None,
        }
    }

    fn signature(domain: &str, outcome: DkimOutcome) -> DkimSignatureResult {
        DkimSignatureResult {
            domain: domain.to_owned(),
            aligned: domain.ends_with("shop.example"),
            outcome,
            reason: None,
        }
    }

    #[test]
    fn only_dmarc_or_the_from_domains_own_signature_verifies_the_sender() {
        assert!(domain_verified(&checked(
            vec![signature("shop.example", DkimOutcome::Pass)],
            Some(DmarcOutcome::None)
        )));
        assert!(domain_verified(&checked(
            Vec::new(),
            Some(DmarcOutcome::Pass)
        )));
        for unverified in [
            checked(
                vec![signature("other.example", DkimOutcome::Pass)],
                Some(DmarcOutcome::None),
            ),
            // Without a DMARC record only the From domain itself speaks for it.
            checked(
                vec![signature("mail.shop.example", DkimOutcome::Pass)],
                Some(DmarcOutcome::None),
            ),
            // With one, DMARC decides: `adkim=s` fails a subdomain's (or any) signature.
            checked(
                vec![signature("mail.shop.example", DkimOutcome::Pass)],
                Some(DmarcOutcome::Fail),
            ),
            checked(
                vec![signature("shop.example", DkimOutcome::Pass)],
                Some(DmarcOutcome::Fail),
            ),
            checked(
                vec![signature("shop.example", DkimOutcome::Pass)],
                Some(DmarcOutcome::PermError),
            ),
            checked(vec![signature("shop.example", DkimOutcome::Pass)], None),
            checked(
                vec![signature("shop.example", DkimOutcome::Fail)],
                Some(DmarcOutcome::None),
            ),
            checked(Vec::new(), None),
            MessageAuthentication::default(),
            MessageAuthentication {
                verification: DomainVerification::Pending,
                server: None,
            },
        ] {
            assert!(!domain_verified(&unverified), "{unverified:?}");
        }
        let own_server = MessageAuthentication {
            verification: DomainVerification::Off,
            server: Some(ServerAuthentication {
                authserv_id: "mx.example.org".to_owned(),
                spf: None,
                dkim: Some("pass".to_owned()),
                dmarc: Some("pass".to_owned()),
            }),
        };
        assert!(domain_verified(&own_server));
    }

    #[test]
    fn every_reference_counts_against_the_shown_budget() {
        let big: Arc<str> = Arc::from(format!(
            "data:image/png;base64,{}",
            "A".repeat(4 * 1024 * 1024)
        ));
        let html = r#"<img src="hermod-remote:0">"#.repeat(10);
        let (filled, shown) = fill(&html, &[Some(big)]);
        assert_eq!(shown, 1);
        assert_eq!(
            filled.matches("data:").count(),
            MAX_SHOWN_BYTES / (4 * 1024 * 1024)
        );
        assert!(!filled.contains("hermod-remote"));
    }

    #[test]
    fn the_cache_keeps_the_newest_within_its_size() {
        let cache = ImageCache::default();
        let image =
            |fill: char| -> Arc<str> { Arc::from(fill.to_string().repeat(CACHE_BYTES / 2)) };
        cache.insert("a".to_owned(), image('a'));
        cache.insert("b".to_owned(), image('b'));
        assert!(cache.get("a").is_some());
        cache.insert("c".to_owned(), image('c'));
        assert!(cache.get("a").is_none(), "the oldest went");
        assert!(cache.get("b").is_some() && cache.get("c").is_some());
    }

    #[test]
    fn rules_need_an_address_or_a_domain() {
        assert_eq!(
            split_address(" news@shop.example "),
            Some(("news", "shop.example"))
        );
        for invalid in ["", "news", "@shop.example", "news@", "a@b c", "a@b/c"] {
            assert_eq!(split_address(invalid), None, "{invalid}");
        }
        assert!(is_domain("shop.example"));
        assert!(!is_domain("shop example"));
    }
}
