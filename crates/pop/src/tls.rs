//! Connection setup: TCP with keepalive, and rustls with the operating system's certificate
//! verifier (the same approach as `hermod-imap`).

use crate::error::{PopError, Result};
use crate::session::Transport;
use socket2::{SockRef, TcpKeepalive};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpStream, ToSocketAddrs};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;

/// Idle time before the first keepalive probe, and the time between probes: a dead peer (a
/// half-open connection, e.g. after sleep or a network change) is noticed within minutes.
const KEEPALIVE_TIME: Duration = Duration::from_mins(1);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Opens a TCP connection to `address` (e.g. `(host, port)`; see `hermod_core::tcp`) with TCP
/// keepalive on, failing after `limit`.
pub(crate) async fn connect_tcp(address: impl ToSocketAddrs, limit: Duration) -> Result<TcpStream> {
    let tcp = timeout(limit, hermod_core::tcp::connect(address))
        .await
        .map_err(|_| PopError::Timeout(limit))??;
    let keepalive = TcpKeepalive::new()
        .with_time(KEEPALIVE_TIME)
        .with_interval(KEEPALIVE_INTERVAL);
    SockRef::from(&tcp).set_tcp_keepalive(&keepalive)?;
    Ok(tcp)
}

/// Runs the TLS handshake over `stream`, verifying the certificate for `host` with the
/// platform verifier (system trust store, revocation where the OS supports it).
pub(crate) async fn upgrade_to_tls<S: Transport>(
    stream: S,
    host: &str,
    limit: Duration,
) -> Result<TlsStream<S>> {
    let config = client_config().map_err(|error| PopError::Tls(error.to_string()))?;
    let server_name = ServerName::try_from(host.to_owned())
        .map_err(|_| PopError::InvalidServerName(host.to_owned()))?;
    let connector = TlsConnector::from(Arc::new(config));
    timeout(limit, connector.connect(server_name, stream))
        .await
        .map_err(|_| PopError::Timeout(limit))?
        .map_err(handshake_error)
}

/// The platform verifier's configuration; with the test-only feature `test-roots`, it also
/// trusts the roots of `hermod_core::test_roots`.
#[cfg(not(feature = "test-roots"))]
fn client_config() -> std::result::Result<ClientConfig, tokio_rustls::rustls::Error> {
    use rustls_platform_verifier::ConfigVerifierExt;
    ClientConfig::with_platform_verifier()
}

#[cfg(feature = "test-roots")]
fn client_config() -> std::result::Result<ClientConfig, tokio_rustls::rustls::Error> {
    hermod_core::test_roots::client_config()
}

/// rustls reports certificate and protocol failures as an `io::Error` wrapping its own error;
/// those are not transient network trouble.
pub(crate) fn handshake_error(error: std::io::Error) -> PopError {
    let tls_failure = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<tokio_rustls::rustls::Error>())
        .map(ToString::to_string);
    tls_failure.map_or_else(|| PopError::Io(error), PopError::Tls)
}
