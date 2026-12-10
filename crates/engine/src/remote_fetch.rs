//! Fetching the remote images of a message for the reader, in the backend: the webview never
//! loads anything remote (its CSP allows `data:` images only, the mail iframe has an empty
//! `sandbox`), so whatever is shown went through these checks first.
//!
//! - `https` only, plain `http` only if the user allowed it; on every redirect too (at most
//!   [`MAX_REDIRECTS`]).
//! - No request to this machine or a private network (SSRF): the host's addresses are
//!   resolved first and only public ones are connected to ([`GuardedResolver`]; hyper then
//!   connects to exactly those, so a second DNS answer cannot point elsewhere), and an IP
//!   address in the URL is checked as it is.
//! - Nothing that identifies the user beyond the request itself: no cookies (hyper keeps
//!   none), no `Referer`, a generic `User-Agent`, a fresh client (no pooled connection) per
//!   message.
//! - Only PNG, JPEG, GIF and WebP by their bytes (never SVG), at most [`MAX_IMAGE_BYTES`]
//!   each and [`MAX_MESSAGE_BYTES`] for all images of a message, within
//!   [`IMAGE_TIMEOUT`] each and [`MESSAGE_TIMEOUT`] in all.
//! - Well-known open-tracking addresses are not fetched at all.

use http::header::{ACCEPT, LOCATION, USER_AGENT};
use http::{Request, StatusCode, Uri};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::Name;
use hyper_util::rt::TokioExecutor;
use rustls_platform_verifier::ConfigVerifierExt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_rustls::rustls::ClientConfig;
use tower_service::Service;
use url::{Host, Url};

/// The largest image fetched.
pub(crate) const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
/// The most image bytes fetched for one message.
pub(crate) const MAX_MESSAGE_BYTES: usize = 12 * 1024 * 1024;
/// Redirects followed per image.
const MAX_REDIRECTS: usize = 3;
/// The longest one image may take, redirects included.
const IMAGE_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest all images of a message may take; what is not there by then is left out.
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Images fetched at the same time.
const PARALLEL: usize = 4;
/// What every browser sends first; nothing about Hermod or the system.
const GENERIC_USER_AGENT: &str = "Mozilla/5.0";
const IMAGE_TYPES: &str = "image/png,image/jpeg,image/gif,image/webp";
/// Hosts (and the path their open-tracking pixels start with) never fetched: they show
/// nothing but report that the mail was opened.
const TRACKERS: &[(&str, &str)] = &[
    ("list-manage.com", "/track/open"),
    ("sendgrid.net", "/wf/open"),
    ("mandrillapp.com", "/track/open"),
    ("mailtrack.io", "/"),
    ("google-analytics.com", "/collect"),
];

/// Why an image was not fetched.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum FetchError {
    #[error("not an https address")]
    Scheme,
    #[error("plain http is not allowed")]
    PlainHttp,
    #[error("a known tracking address")]
    Tracker,
    #[error("{0} is not on the public internet")]
    NotPublic(String),
    #[error("too many redirects")]
    Redirects,
    #[error("the server answered {0}")]
    Status(u16),
    #[error("too large")]
    TooLarge,
    #[error("not a PNG, JPEG, GIF or WebP image")]
    NotAnImage,
    #[error("timed out")]
    Timeout,
    #[error("{0}")]
    Network(String),
}

/// A fetched image whose bytes are a raster image of `mime_type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Image {
    pub mime_type: &'static str,
    pub bytes: Vec<u8>,
}

/// What may be fetched.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Policy {
    allow_http: bool,
    /// Tests only: their server listens on this machine.
    allow_loopback: bool,
}

impl Policy {
    pub(crate) fn new(allow_http: bool) -> Self {
        Self {
            allow_http,
            allow_loopback: false,
        }
    }

    /// Also this machine (127.0.0.0/8, `::1`), for a test server; private networks stay
    /// refused.
    #[cfg(test)]
    pub(crate) fn for_loopback_tests(allow_http: bool) -> Self {
        Self {
            allow_http,
            allow_loopback: true,
        }
    }

    /// Whether `url` may be requested; checks the scheme, and the address if it is an IP.
    pub(crate) fn check(self, url: &Url) -> Result<(), FetchError> {
        match url.scheme() {
            "https" => {}
            "http" if self.allow_http => {}
            "http" => return Err(FetchError::PlainHttp),
            _ => return Err(FetchError::Scheme),
        }
        let ip = match url.host() {
            Some(Host::Ipv4(ip)) => IpAddr::V4(ip),
            Some(Host::Ipv6(ip)) => IpAddr::V6(ip),
            Some(Host::Domain(_)) => return Ok(()),
            None => return Err(FetchError::Scheme),
        };
        if self.allows(ip) {
            Ok(())
        } else {
            Err(FetchError::NotPublic(ip.to_string()))
        }
    }

    fn allows(self, ip: IpAddr) -> bool {
        is_public(ip) || (self.allow_loopback && ip.is_loopback())
    }
}

/// Whether `url` is a known open-tracking address.
pub(crate) fn is_tracker(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    TRACKERS.iter().any(|(domain, path)| {
        let on_domain = host == *domain
            || host
                .strip_suffix(domain)
                .is_some_and(|sub| sub.ends_with('.'));
        on_domain && url.path().starts_with(path)
    })
}

/// Whether `ip` is a public unicast address: not this machine, a private or shared network,
/// link-local, multicast, documentation or reserved space (and for IPv6 also not one of these
/// embedded in a mapped, NAT64 or 6to4 address).
pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || a == 0
        // Shared address space (carrier-grade NAT), 100.64.0.0/10.
        || (a == 100 && (64..128).contains(&b))
        // IETF protocol assignments, 192.0.0.0/24.
        || (a == 192 && b == 0 && c == 0)
        // Benchmarking, 198.18.0.0/15.
        || (a == 198 && (18..20).contains(&b))
        // Reserved, 240.0.0.0/4.
        || a >= 240)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let segments = ip.segments();
    // NAT64 (64:ff9b::/96) and 6to4 (2002::/16) reach an IPv4 address.
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        let [a, b] = segments[6].to_be_bytes();
        let [c, d] = segments[7].to_be_bytes();
        return is_public_v4(Ipv4Addr::new(a, b, c, d));
    }
    if segments[0] == 0x2002 {
        let [a, b] = segments[1].to_be_bytes();
        let [c, d] = segments[2].to_be_bytes();
        return is_public_v4(Ipv4Addr::new(a, b, c, d));
    }
    // Global unicast is 2000::/3; within it documentation (2001:db8::/32) and the
    // Teredo and benchmarking blocks of 2001::/23 are not reachable hosts.
    (segments[0] & 0xe000) == 0x2000
        && !(segments[0] == 0x2001 && (segments[1] == 0x0db8 || segments[1] < 0x0200))
}

/// The client for one message's images.
pub(crate) struct Fetcher {
    client: Client<HttpsConnector<HttpConnector<GuardedResolver>>, Empty<Bytes>>,
    policy: Policy,
}

impl Fetcher {
    pub(crate) fn new(policy: Policy) -> Result<Self, FetchError> {
        let tls = ClientConfig::with_platform_verifier()
            .map_err(|error| FetchError::Network(error.to_string()))?;
        let mut http = HttpConnector::new_with_resolver(GuardedResolver { policy });
        http.enforce_http(false);
        http.set_connect_timeout(Some(CONNECT_TIMEOUT));
        let connector = HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_or_http()
            .enable_http1()
            .wrap_connector(http);
        let client = Client::builder(TokioExecutor::new())
            // A new connection for every image: nothing ties two requests together.
            .pool_max_idle_per_host(0)
            .build(connector);
        Ok(Self { client, policy })
    }

    /// Fetches every one of `urls`, at most [`PARALLEL`] at once, within the message's budget
    /// and time; one result per URL, in order.
    pub(crate) async fn fetch_all(self, urls: Vec<String>) -> Vec<Result<Image, FetchError>> {
        let fetcher = Arc::new(self);
        let budget = Arc::new(AtomicUsize::new(MAX_MESSAGE_BYTES));
        let deadline = tokio::time::Instant::now() + MESSAGE_TIMEOUT;
        let mut results: Vec<Result<Image, FetchError>> =
            urls.iter().map(|_| Err(FetchError::Timeout)).collect();
        let mut waiting = urls.into_iter().enumerate();
        let mut running = JoinSet::new();
        loop {
            while running.len() < PARALLEL {
                let Some((index, url)) = waiting.next() else {
                    break;
                };
                let fetcher = Arc::clone(&fetcher);
                let budget = Arc::clone(&budget);
                running.spawn(async move { (index, fetcher.fetch(&url, &budget).await) });
            }
            match tokio::time::timeout_at(deadline, running.join_next()).await {
                Ok(Some(Ok((index, result)))) => results[index] = result,
                // A panicked fetch stays a failure.
                Ok(Some(Err(_))) => {}
                Ok(None) => break,
                Err(_) => {
                    running.abort_all();
                    break;
                }
            }
        }
        results
    }

    /// One image, following redirects.
    async fn fetch(&self, url: &str, budget: &AtomicUsize) -> Result<Image, FetchError> {
        let mut url = Url::parse(url).map_err(|_| FetchError::Scheme)?;
        tokio::time::timeout(IMAGE_TIMEOUT, async {
            for _ in 0..=MAX_REDIRECTS {
                if is_tracker(&url) {
                    return Err(FetchError::Tracker);
                }
                self.policy.check(&url)?;
                match self.get(&url, budget).await? {
                    Answer::Image(image) => return Ok(image),
                    Answer::Redirect(location) => {
                        url = url.join(&location).map_err(|_| FetchError::Scheme)?;
                    }
                }
            }
            Err(FetchError::Redirects)
        })
        .await
        .map_err(|_| FetchError::Timeout)?
    }

    async fn get(&self, url: &Url, budget: &AtomicUsize) -> Result<Answer, FetchError> {
        let uri: Uri = url.as_str().parse().map_err(|_| FetchError::Scheme)?;
        let request = Request::get(uri)
            .header(USER_AGENT, GENERIC_USER_AGENT)
            .header(ACCEPT, IMAGE_TYPES)
            .body(Empty::new())
            .map_err(|error| FetchError::Network(error.to_string()))?;
        let response = self
            .client
            .request(request)
            .await
            .map_err(|error| network_error(&error))?;
        let status = response.status();
        if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(FetchError::Status(status.as_u16()))?;
            return Ok(Answer::Redirect(location.to_owned()));
        }
        if !status.is_success() {
            return Err(FetchError::Status(status.as_u16()));
        }
        let declared = response
            .headers()
            .get(http::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok()?.parse::<usize>().ok());
        if declared.is_some_and(|length| length > MAX_IMAGE_BYTES) {
            return Err(FetchError::TooLarge);
        }
        let bytes = read_body(response.into_body(), budget).await?;
        let mime_type = hermod_mime::raster_type(&bytes).ok_or(FetchError::NotAnImage)?;
        Ok(Answer::Image(Image { mime_type, bytes }))
    }
}

enum Answer {
    Image(Image),
    Redirect(String),
}

/// The body, at most [`MAX_IMAGE_BYTES`] and what is left of the message's `budget`.
async fn read_body(
    mut body: hyper::body::Incoming,
    budget: &AtomicUsize,
) -> Result<Vec<u8>, FetchError> {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| FetchError::Network(error.to_string()))?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        if bytes.len() + data.len() > MAX_IMAGE_BYTES {
            return Err(FetchError::TooLarge);
        }
        budget
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(data.len())
            })
            .map_err(|_| FetchError::TooLarge)?;
        bytes.extend_from_slice(&data);
    }
    Ok(bytes)
}

/// The failure of a request, telling a refused address apart from other network errors.
fn network_error(error: &(dyn std::error::Error + 'static)) -> FetchError {
    let mut source = Some(error);
    while let Some(current) = source {
        if let Some(refused) = current
            .downcast_ref::<std::io::Error>()
            .and_then(|io| io.get_ref())
            .and_then(|inner| inner.downcast_ref::<Refused>())
        {
            return FetchError::NotPublic(refused.0.clone());
        }
        source = current.source();
    }
    FetchError::Network(error.to_string())
}

/// A host whose addresses are all refused.
#[derive(Debug, thiserror::Error)]
#[error("{0} is not on the public internet")]
struct Refused(String);

/// Resolves a host name and keeps only the addresses the policy allows, so the connector
/// never connects anywhere else (DNS is not asked again between the check and the
/// connection).
#[derive(Clone)]
struct GuardedResolver {
    policy: Policy,
}

type Resolving =
    Pin<Box<dyn Future<Output = Result<std::vec::IntoIter<SocketAddr>, std::io::Error>> + Send>>;

impl Service<Name> for GuardedResolver {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = std::io::Error;
    type Future = Resolving;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, name: Name) -> Self::Future {
        let policy = self.policy;
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let allowed: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|address| policy.allows(address.ip()))
                .collect();
            if allowed.is_empty() {
                return Err(std::io::Error::other(Refused(host)));
            }
            Ok(allowed.into_iter())
        })
    }
}

#[cfg(test)]
mod tests;
