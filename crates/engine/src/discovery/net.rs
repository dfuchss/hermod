//! The network side of discovery: DNS (the system's resolver through hickory, as for DKIM, or
//! planted answers in tests), connections to public addresses only, HTTPS GETs with size,
//! time and redirect limits, and TLS with the platform's certificate check.
//!
//! Like the remote image fetcher (`remote_fetch`), discovery never connects to this machine
//! or a private network: every address a name resolves to is checked with
//! [`crate::remote_fetch::is_public`] and only the allowed ones are connected to (planted test
//! answers may also point at loopback). Unlike it, discovery only ever speaks `https`, and a
//! redirect to anything else is refused.

use super::srv::SrvRecord;
use crate::remote_fetch::is_public;
use http::header::{ACCEPT, HOST, LOCATION, USER_AGENT};
use http::{Request, StatusCode, Uri};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::Name as HostName;
use hyper_util::rt::TokioIo;
use mail_auth::hickory_resolver::TokioResolver;
use mail_auth::hickory_resolver::net::runtime::TokioRuntimeProvider;
use mail_auth::hickory_resolver::net::{DnsError, NetError};
use mail_auth::hickory_resolver::proto::rr::{Name, RData};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;
use tower_service::Service;
use url::{Host, Position, Url};

/// The largest autoconfig file read.
pub(crate) const MAX_BODY: usize = 1024 * 1024;
/// Redirects followed per request.
pub(crate) const MAX_REDIRECTS: usize = 3;
/// What every browser sends first; nothing about Hermod or the system.
const GENERIC_USER_AGENT: &str = "Mozilla/5.0";

/// The time limits of a search.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// One HTTPS request, redirects included, or one DNS query.
    pub request: Duration,
    /// The domain's files, DNS and the provider database together; after it, only the guess
    /// is left.
    pub lookup: Duration,
    /// The probes of the guess, all at once.
    pub probe: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            request: Duration::from_secs(5),
            lookup: Duration::from_secs(15),
            probe: Duration::from_secs(5),
        }
    }
}

/// Why a request or connection failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Failure {
    #[error("{0} is not on the public internet")]
    NotPublic(String),
    #[error("{0} was not found")]
    NoAddress(String),
    #[error("a redirect to a non-https address was refused")]
    InsecureRedirect,
    #[error("too many redirects")]
    Redirects,
    #[error("the server answered {0}")]
    Status(u16),
    #[error("the answer is larger than 1 MiB")]
    TooLarge,
    #[error("timed out")]
    Timeout,
    #[error("TLS: {0}")]
    Tls(String),
    #[error("{0}")]
    Network(String),
}

/// What an HTTPS GET found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Fetched {
    Body(Vec<u8>),
    /// 404 or 410: nothing there.
    Missing,
}

/// Where names are looked up.
pub(crate) enum Dns {
    System(Box<TokioResolver>),
    #[cfg(any(test, feature = "test-dns"))]
    Planted(Arc<super::planted::PlantedDns>),
}

impl Dns {
    /// The system's resolver configuration, one try of `timeout` per query.
    pub(crate) fn system(timeout: Duration) -> Result<Self, String> {
        let (config, mut options) = mail_auth::hickory_resolver::system_conf::read_system_conf()
            .map_err(|error| error.to_string())?;
        options.timeout = timeout;
        options.attempts = 1;
        let resolver = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
            .with_options(options)
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self::System(Box::new(resolver)))
    }

    /// The SRV records of `name`; empty if there are none.
    pub(crate) async fn srv(&self, name: &str) -> Result<Vec<SrvRecord>, String> {
        match self {
            Self::System(resolver) => {
                let name = Name::from_str_relaxed(name).map_err(|error| error.to_string())?;
                let answers = no_records_is_empty(resolver.srv_lookup(name).await)?;
                Ok(answers
                    .iter()
                    .filter_map(|data| match data {
                        RData::SRV(srv) => Some(SrvRecord {
                            priority: srv.priority,
                            weight: srv.weight,
                            port: srv.port,
                            target: srv.target.to_ascii(),
                        }),
                        _ => None,
                    })
                    .collect())
            }
            #[cfg(any(test, feature = "test-dns"))]
            Self::Planted(planted) => Ok(planted.srv_records(name)),
        }
    }

    /// The mail exchangers of `domain`, most preferred first.
    pub(crate) async fn mx(&self, domain: &str) -> Result<Vec<String>, String> {
        let mut exchangers: Vec<(u16, String)> = match self {
            Self::System(resolver) => {
                let name = Name::from_str_relaxed(domain).map_err(|error| error.to_string())?;
                let answers = no_records_is_empty(resolver.mx_lookup(name).await)?;
                answers
                    .iter()
                    .filter_map(|data| match data {
                        RData::MX(mx) => Some((mx.preference, mx.exchange.to_ascii())),
                        _ => None,
                    })
                    .collect()
            }
            #[cfg(any(test, feature = "test-dns"))]
            Self::Planted(planted) => planted.mx_records(domain),
        };
        exchangers.sort_by_key(|(preference, _)| *preference);
        Ok(exchangers
            .into_iter()
            .map(|(_, host)| host.trim_end_matches('.').to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect())
    }

    /// The addresses of `host` with `port`.
    async fn socket_addresses(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, Failure> {
        match self {
            Self::System(_) => Ok(tokio::net::lookup_host((host, port))
                .await
                .map_err(|_| Failure::NoAddress(host.to_owned()))?
                .collect()),
            #[cfg(any(test, feature = "test-dns"))]
            Self::Planted(planted) => Ok(planted.addresses(host, port)),
        }
    }
}

/// The record data of an answer; "no records" (also NXDOMAIN) is an empty answer.
fn no_records_is_empty(
    lookup: Result<mail_auth::hickory_resolver::lookup::Lookup, NetError>,
) -> Result<Vec<RData>, String> {
    match lookup {
        Ok(lookup) => Ok(lookup
            .answers()
            .iter()
            .map(|record| record.data.clone())
            .collect()),
        Err(NetError::Dns(DnsError::NoRecordsFound(_))) => Ok(Vec::new()),
        Err(error) => Err(error.to_string()),
    }
}

/// DNS, the TLS configuration and the limits of one search.
pub(crate) struct Network {
    pub dns: Dns,
    tls: Arc<ClientConfig>,
    /// Test servers on this machine (planted DNS only); private networks stay refused.
    allow_loopback: bool,
    pub limits: Limits,
}

impl Network {
    pub(crate) fn new(dns: Dns, allow_loopback: bool, limits: Limits) -> Result<Self, String> {
        Ok(Self {
            dns,
            tls: Arc::new(tls_config()?),
            allow_loopback,
            limits,
        })
    }

    fn allows(&self, ip: IpAddr) -> bool {
        is_public(ip) || (self.allow_loopback && ip.is_loopback())
    }

    /// A TCP connection to `host` on `port`, at an allowed address: those of the first
    /// address family in turn, the other family joining in after a short wait.
    pub(crate) async fn connect(&self, host: &Host<&str>, port: u16) -> Result<TcpStream, Failure> {
        let candidates = match host {
            Host::Domain(name) => self.dns.socket_addresses(name, port).await?,
            Host::Ipv4(ip) => vec![SocketAddr::new(IpAddr::V4(*ip), port)],
            Host::Ipv6(ip) => vec![SocketAddr::new(IpAddr::V6(*ip), port)],
        };
        if candidates.is_empty() {
            return Err(Failure::NoAddress(host.to_string()));
        }
        let allowed: Vec<SocketAddr> = candidates
            .into_iter()
            .filter(|address| self.allows(address.ip()))
            .collect();
        if allowed.is_empty() {
            return Err(Failure::NotPublic(host.to_string()));
        }
        // Happy Eyeballs (RFC 8305) through hyper's connector: a network that has IPv6
        // addresses but no IPv6 route would otherwise hang on the first address beyond every
        // time limit. It connects to exactly the checked addresses with their ports (the URI's
        // host is never resolved and its missing port changes none of them).
        let mut connector = HttpConnector::new_with_resolver(Checked(allowed));
        connector.set_connect_timeout(Some(self.limits.request));
        connector
            .call(Uri::from_static("http://checked.invalid/"))
            .await
            .map(TokioIo::into_inner)
            .map_err(|error| match std::error::Error::source(&error) {
                Some(cause) => Failure::Network(format!("{error}: {cause}")),
                None => Failure::Network(error.to_string()),
            })
    }

    /// TLS over `stream` to `host`, with the certificate checked.
    pub(crate) async fn tls(
        &self,
        host: &str,
        stream: TcpStream,
    ) -> Result<TlsStream<TcpStream>, Failure> {
        let name = ServerName::try_from(host.to_owned())
            .map_err(|error| Failure::Tls(error.to_string()))?;
        TlsConnector::from(Arc::clone(&self.tls))
            .connect(name, stream)
            .await
            .map_err(|error| Failure::Tls(error.to_string()))
    }

    /// GETs `url` (`https` only), following at most [`MAX_REDIRECTS`] redirects to `https`
    /// addresses, within the request limit; the body is at most [`MAX_BODY`].
    pub(crate) async fn fetch(&self, url: Url) -> Result<Fetched, Failure> {
        tokio::time::timeout(self.limits.request, self.follow(url))
            .await
            .map_err(|_| Failure::Timeout)?
    }

    async fn follow(&self, mut url: Url) -> Result<Fetched, Failure> {
        for _ in 0..=MAX_REDIRECTS {
            if url.scheme() != "https" {
                return Err(Failure::InsecureRedirect);
            }
            match self.get(&url).await? {
                Answer::Redirect(location) => {
                    url = url
                        .join(&location)
                        .map_err(|_| Failure::Network("a broken redirect".to_owned()))?;
                }
                Answer::Done(fetched) => return Ok(fetched),
            }
        }
        Err(Failure::Redirects)
    }

    /// One request on a connection of its own.
    async fn get(&self, url: &Url) -> Result<Answer, Failure> {
        let host = url
            .host()
            .ok_or_else(|| Failure::Network("an address without a host".to_owned()))?;
        let port = url.port_or_known_default().unwrap_or(443);
        let tcp = self.connect(&host, port).await?;
        let stream = self.tls(&host.to_string(), tcp).await?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| Failure::Network(error.to_string()))?;
        let _driver = Driver(tokio::spawn(connection));
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        let request = Request::get(&url[Position::BeforePath..Position::AfterQuery])
            .header(HOST, authority)
            .header(USER_AGENT, GENERIC_USER_AGENT)
            .header(ACCEPT, "application/xml, text/xml")
            .body(Empty::<Bytes>::new())
            .map_err(|error| Failure::Network(error.to_string()))?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|error| Failure::Network(error.to_string()))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(Failure::Status(status.as_u16()))?;
            return Ok(Answer::Redirect(location.to_owned()));
        }
        if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
            return Ok(Answer::Done(Fetched::Missing));
        }
        if !status.is_success() {
            return Err(Failure::Status(status.as_u16()));
        }
        let declared = response
            .headers()
            .get(http::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok()?.parse::<usize>().ok());
        if declared.is_some_and(|length| length > MAX_BODY) {
            return Err(Failure::TooLarge);
        }
        let body = read_body(response.into_body()).await?;
        Ok(Answer::Done(Fetched::Body(body)))
    }
}

/// The addresses [`Network::connect`] checked, as the connector's resolver.
#[derive(Clone)]
struct Checked(Vec<SocketAddr>);

impl Service<HostName> for Checked {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = std::io::Error;
    type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: HostName) -> Self::Future {
        std::future::ready(Ok(self.0.clone().into_iter()))
    }
}

enum Answer {
    Done(Fetched),
    Redirect(String),
}

/// The task that drives an HTTP connection; stopped when the request is done or given up.
struct Driver<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Driver<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn read_body(mut body: hyper::body::Incoming) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| Failure::Network(error.to_string()))?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        if bytes.len() + data.len() > MAX_BODY {
            return Err(Failure::TooLarge);
        }
        bytes.extend_from_slice(&data);
    }
    Ok(bytes)
}

/// The platform verifier's configuration; with the test-only feature `test-roots`, it also
/// trusts the roots of `hermod_core::test_roots`.
#[cfg(not(feature = "test-roots"))]
fn tls_config() -> Result<ClientConfig, String> {
    use rustls_platform_verifier::ConfigVerifierExt;
    ClientConfig::with_platform_verifier().map_err(|error| error.to_string())
}

#[cfg(feature = "test-roots")]
fn tls_config() -> Result<ClientConfig, String> {
    hermod_core::test_roots::client_config().map_err(|error| error.to_string())
}
