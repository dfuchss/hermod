//! The HTTP client under `libdav`: hyper with rustls and the operating system's certificate
//! verifier (as the IMAP, POP3 and SMTP crates), plus HTTP Basic authentication.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hermod_core::contacts::ContactsError;
use http::header::{AUTHORIZATION, HeaderValue};
use http::{Request, Uri};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use rustls_platform_verifier::ConfigVerifierExt;
use std::fmt;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio_rustls::rustls::ClientConfig;
use tower_service::Service;

/// How long connecting to the server may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Idle time before the first TCP keepalive probe.
const KEEPALIVE: Duration = Duration::from_mins(1);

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

/// The client `libdav` sends its requests with.
pub(crate) type DavHttpClient = BasicAuth<Client<HttpsConnector<HttpConnector>, String>>;

/// Checks that `url` may be used with `transport`: HTTPS, or plain HTTP to this machine only
/// with [`Transport::PlainLoopback`].
pub(crate) fn checked_url(url: &str, transport: Transport) -> Result<Uri, ContactsError> {
    let uri: Uri = url
        .trim()
        .parse()
        .map_err(|_| ContactsError::Configuration(format!("{url:?} is not a valid URL")))?;
    let host = uri
        .host()
        .ok_or_else(|| ContactsError::Configuration(format!("{url:?} names no server")))?;
    match (uri.scheme_str(), transport) {
        (Some("https"), _) => Ok(uri),
        (Some("http"), Transport::PlainLoopback) if is_loopback(host) => Ok(uri),
        _ => Err(ContactsError::Configuration(format!(
            "{url:?} is not an https:// URL; contacts are only synced over TLS"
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
) -> Result<DavHttpClient, ContactsError> {
    let tls = ClientConfig::with_platform_verifier()
        .map_err(|error| ContactsError::Tls(error.to_string()))?;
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
    BasicAuth::new(client, credentials)
}

/// Adds an `Authorization: Basic` header to every request (the middleware pattern `libdav`
/// documents). The header is marked sensitive, so it is never printed by `Debug`.
#[derive(Clone)]
pub(crate) struct BasicAuth<S> {
    inner: S,
    header: HeaderValue,
}

impl<S> BasicAuth<S> {
    fn new(inner: S, credentials: &Credentials) -> Result<Self, ContactsError> {
        let token = STANDARD.encode(format!("{}:{}", credentials.username, credentials.password));
        let mut header = HeaderValue::from_str(&format!("Basic {token}"))
            .map_err(|_| ContactsError::Configuration("the user name cannot be sent".to_owned()))?;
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
        request
            .headers_mut()
            .insert(AUTHORIZATION, self.header.clone());
        self.inner.call(request)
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
    }
}
