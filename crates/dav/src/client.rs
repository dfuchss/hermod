//! The HTTP client under `libdav`: hyper with rustls and the operating system's certificate
//! verifier (as the IMAP, POP3 and SMTP crates), plus HTTP Basic authentication.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hermod_core::collections::BackendError;
use http::header::{AUTHORIZATION, HeaderValue};
use http::{Request, Response, Uri};
use http_body_util::Limited;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use rustls_platform_verifier::ConfigVerifierExt;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio_rustls::rustls::ClientConfig;
use tower_service::Service;

/// How long connecting to the server may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Idle time before the first TCP keepalive probe.
const KEEPALIVE: Duration = Duration::from_mins(1);
/// The largest answer read from the server: `libdav` keeps a whole answer in memory, so a
/// hostile or broken server must not be able to send an endless one. Generous for 100
/// vCards with photos per `addressbook-multiget`.
pub(crate) const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// How the server is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// HTTPS only, the certificate checked by the operating system's verifier.
    Tls,
    /// Also plain HTTP, but only to this machine (`localhost`, `127.0.0.1`, `::1`): for tests
    /// against an in-process server. The certificate check of HTTPS stays on.
    PlainLoopback,
}

/// The user name and password of the account (for Nextcloud an app password).
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Credentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Put in a request's extensions to send it without the login (the well-known lookup, which
/// needs none and may be answered by a redirect).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Anonymous;

/// The client `libdav` sends its requests with.
pub(crate) type DavHttpClient = BasicAuth<BodyLimit<Client<HttpsConnector<HttpConnector>, String>>>;

/// Whether `text` starts with a URL scheme and `://` (`https://`, `http://`), so that a bare
/// host name, even with a port or a URL in its query, does not.
pub(crate) fn has_scheme(text: &str) -> bool {
    let Some((scheme, _)) = text.split_once("://") else {
        return false;
    };
    scheme.starts_with(|first: char| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// The address a user entered, as the account stores it: trimmed, with `https://` in front of
/// a bare host name (`cloud.example.org`, `cloud.example.org:8443/nextcloud`). Whether the
/// address may be used is for [`DavBackend::new`](crate::DavBackend::new) to say; an explicit
/// `http://` stays as it is (and is refused there unless it is on this computer).
#[must_use]
pub fn normalized_url(input: &str) -> String {
    let input = input.trim();
    match input.split_once("://") {
        Some((scheme, rest)) if has_scheme(input) => {
            format!("{}://{rest}", scheme.to_ascii_lowercase())
        }
        _ => format!("https://{input}"),
    }
}

/// Whether `url`, once normalised, is an `https` URL (by its parsed scheme).
#[must_use]
pub fn is_https(url: &str) -> bool {
    normalized_url(url)
        .parse::<Uri>()
        .is_ok_and(|uri| uri.scheme_str() == Some("https"))
}

/// Checks that `url` (a bare host name counts as `https://`) may be used with `transport`:
/// HTTPS, or plain HTTP to this machine only with [`Transport::PlainLoopback`].
pub(crate) fn checked_url(url: &str, transport: Transport) -> Result<Uri, BackendError> {
    let url = normalized_url(url);
    let uri: Uri = url
        .parse()
        .map_err(|_| BackendError::Configuration(format!("{url:?} is not a valid URL")))?;
    let host = uri
        .host()
        .ok_or_else(|| BackendError::Configuration(format!("{url:?} names no server")))?;
    match (uri.scheme_str(), transport) {
        (Some("https"), _) => Ok(uri),
        (Some("http"), Transport::PlainLoopback) if is_loopback(host) => Ok(uri),
        _ => Err(BackendError::Configuration(format!(
            "{url:?} is not an https:// URL; contacts and calendars are only synced over TLS"
        ))),
    }
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

/// A hyper client for `transport` that logs in with `credentials`.
pub(crate) fn http_client(
    credentials: &Credentials,
    transport: Transport,
) -> Result<DavHttpClient, BackendError> {
    let tls = ClientConfig::with_platform_verifier()
        .map_err(|error| BackendError::Tls(error.to_string()))?;
    let mut http = HttpConnector::new();
    http.enforce_http(false);
    http.set_connect_timeout(Some(CONNECT_TIMEOUT));
    http.set_keepalive(Some(KEEPALIVE));
    let builder = HttpsConnectorBuilder::new().with_tls_config(tls);
    let connector = match transport {
        Transport::Tls => builder.https_only().enable_http1().wrap_connector(http),
        Transport::PlainLoopback => builder.https_or_http().enable_http1().wrap_connector(http),
    };
    let client = Client::builder(TokioExecutor::new()).build(connector);
    BasicAuth::new(
        BodyLimit {
            inner: client,
            limit: MAX_RESPONSE_BYTES,
        },
        credentials,
    )
}

/// Adds an `Authorization: Basic` header to every request (the middleware pattern `libdav`
/// documents). The header is marked sensitive, so it is never printed by `Debug`.
#[derive(Clone)]
pub(crate) struct BasicAuth<S> {
    inner: S,
    header: HeaderValue,
}

impl<S> BasicAuth<S> {
    fn new(inner: S, credentials: &Credentials) -> Result<Self, BackendError> {
        // The first colon ends the user name (RFC 7617): with one in it, the server would
        // check another user with a mangled password.
        if credentials.username.contains(':') {
            return Err(BackendError::Configuration(
                "a user name with a colon cannot log in with HTTP Basic authentication".to_owned(),
            ));
        }
        let token = STANDARD.encode(format!("{}:{}", credentials.username, credentials.password));
        let mut header = HeaderValue::from_str(&format!("Basic {token}"))
            .map_err(|_| BackendError::Configuration("the user name cannot be sent".to_owned()))?;
        header.set_sensitive(true);
        Ok(Self { inner, header })
    }
}

impl<S> fmt::Debug for BasicAuth<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BasicAuth(<redacted>)")
    }
}

impl<S, Body> Service<Request<Body>> for BasicAuth<S>
where
    S: Service<Request<Body>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, mut request: Request<Body>) -> Self::Future {
        if request.extensions().get::<Anonymous>().is_none() {
            request
                .headers_mut()
                .insert(AUTHORIZATION, self.header.clone());
        }
        self.inner.call(request)
    }
}

/// Fails reading an answer body once it grows beyond `limit` bytes (see
/// [`MAX_RESPONSE_BYTES`]).
#[derive(Clone)]
pub(crate) struct BodyLimit<S> {
    inner: S,
    limit: usize,
}

impl<S, Body, Answer> Service<Request<Body>> for BodyLimit<S>
where
    S: Service<Request<Body>, Response = Response<Answer>>,
    S::Future: Send + 'static,
{
    type Response = Response<Limited<Answer>>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request<Body>) -> Self::Future {
        let limit = self.limit;
        let answer = self.inner.call(request);
        Box::pin(async move {
            let response = answer.await?;
            Ok(response.map(|body| Limited::new(body, limit)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_is_accepted_except_plain_loopback_for_tests() {
        assert!(checked_url("https://cloud.example.org/remote.php/dav", Transport::Tls).is_ok());
        assert!(checked_url("http://cloud.example.org/", Transport::Tls).is_err());
        assert!(checked_url("http://127.0.0.1:8080/", Transport::Tls).is_err());
        assert!(checked_url("http://127.0.0.1:8080/", Transport::PlainLoopback).is_ok());
        assert!(checked_url("http://localhost/", Transport::PlainLoopback).is_ok());
        assert!(checked_url("http://[::1]:9/", Transport::PlainLoopback).is_ok());
        assert!(checked_url("http://cloud.example.org/", Transport::PlainLoopback).is_err());
        assert!(checked_url("not a url", Transport::Tls).is_err());
    }

    #[test]
    fn a_bare_host_name_becomes_an_https_address() {
        let uri = |url: &str| checked_url(url, Transport::Tls).expect(url).to_string();
        assert_eq!(uri("cloud.example.org"), "https://cloud.example.org/");
        assert_eq!(
            uri("cloud.example.org:8443"),
            "https://cloud.example.org:8443/"
        );
        assert_eq!(
            uri(" cloud.example.org/nextcloud "),
            "https://cloud.example.org/nextcloud"
        );
    }

    #[test]
    fn https_is_judged_by_the_parsed_scheme() {
        assert!(is_https("cloud.example.org"));
        assert!(is_https("HTTPS://cloud.example.org"));
        assert!(!is_https("http://cloud.example.org"));
        assert!(!is_https("HTTP://cloud.example.org"));
        assert!(!is_https("ftp://cloud.example.org"));
        assert!(!is_https("not a url"));
    }

    #[test]
    fn the_normaliser_adds_https_only_without_a_scheme() {
        for (input, normal) in [
            ("cloud.example.org", "https://cloud.example.org"),
            (
                "  cloud.example.org:8443/x ",
                "https://cloud.example.org:8443/x",
            ),
            (
                "cloud.example.org/?r=https://x",
                "https://cloud.example.org/?r=https://x",
            ),
            ("https://cloud.example.org", "https://cloud.example.org"),
            ("HTTPS://Cloud.Example.org/X", "https://Cloud.Example.org/X"),
            ("http://localhost:8080/", "http://localhost:8080/"),
            ("localhost:8080", "https://localhost:8080"),
        ] {
            assert_eq!(normalized_url(input), normal);
        }
    }

    #[tokio::test]
    async fn answers_beyond_the_limit_are_not_read() {
        use http_body_util::{BodyExt, Full};
        use hyper::body::Bytes;
        use std::convert::Infallible;

        let server = tower_service_fn(|_| {
            std::future::ready(Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(
                vec![b'x'; 2048],
            )))))
        });
        let mut small = BodyLimit {
            inner: server.clone(),
            limit: 1024,
        };
        let answer = small.call(Request::new(String::new())).await.unwrap();
        let error = answer.into_body().collect().await.unwrap_err();
        assert!(error.is::<http_body_util::LengthLimitError>());
        let mut large = BodyLimit {
            inner: server,
            limit: 4096,
        };
        let answer = large.call(Request::new(String::new())).await.unwrap();
        assert_eq!(
            answer.into_body().collect().await.unwrap().to_bytes().len(),
            2048
        );
    }

    /// A service from a closure, for the middleware tests.
    fn tower_service_fn<F>(function: F) -> ServiceFn<F> {
        ServiceFn(function)
    }

    #[derive(Clone)]
    struct ServiceFn<F>(F);

    impl<F, Future, Answer, Error> Service<Request<String>> for ServiceFn<F>
    where
        F: FnMut(Request<String>) -> Future,
        Future: std::future::Future<Output = Result<Answer, Error>>,
    {
        type Response = Answer;
        type Error = Error;
        type Future = Future;

        fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, request: Request<String>) -> Future {
            (self.0)(request)
        }
    }

    #[test]
    fn credentials_never_show_the_password() {
        let credentials = Credentials {
            username: "ada".to_owned(),
            password: "hunter2".to_owned(),
        };
        assert!(!format!("{credentials:?}").contains("hunter2"));
        let auth = BasicAuth::new((), &credentials).unwrap();
        assert!(!format!("{auth:?}").contains("hunter2"));
        assert!(auth.header.is_sensitive());
        assert!(!format!("{:?}", auth.header).contains("aHVudGVyMg"));
        let colon = Credentials {
            username: "ada:admin".to_owned(),
            password: "hunter2".to_owned(),
        };
        let error = BasicAuth::new((), &colon).err().unwrap();
        assert!(!error.to_string().contains("hunter2"));
    }
}
