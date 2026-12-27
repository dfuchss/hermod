//! TLS connection setup: rustls with the operating system's certificate verifier.

use crate::error::{ImapError, Result};
use socket2::{SockRef, TcpKeepalive};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpStream, ToSocketAddrs};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;

/// Idle time before the first keepalive probe, and the time between probes: a dead peer (a
/// half-open connection, e.g. after sleep or a network change) is noticed within minutes.
const KEEPALIVE_TIME: Duration = Duration::from_mins(1);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Opens a TCP connection to `address` (e.g. `(host, port)`; see `hermod_core::tcp`) with TCP
/// keepalive on.
pub(crate) async fn connect_tcp(address: impl ToSocketAddrs) -> Result<TcpStream> {
    let tcp = hermod_core::tcp::connect(address).await?;
    let keepalive = TcpKeepalive::new()
        .with_time(KEEPALIVE_TIME)
        .with_interval(KEEPALIVE_INTERVAL);
    SockRef::from(&tcp).set_tcp_keepalive(&keepalive)?;
    Ok(tcp)
}

/// Runs the TLS handshake over `tcp`, verifying the certificate for `host` with the platform
/// verifier (system trust store, revocation where the OS supports it).
pub(crate) async fn upgrade_to_tls(tcp: TcpStream, host: &str) -> Result<TlsStream<TcpStream>> {
    let config = client_config().map_err(|error| ImapError::Tls(error.to_string()))?;
    let server_name = ServerName::try_from(host.to_owned())
        .map_err(|_| ImapError::InvalidServerName(host.to_owned()))?;
    let connector = TlsConnector::from(Arc::new(config));
    connector
        .connect(server_name, tcp)
        .await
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

/// tokio-rustls reports certificate and protocol failures as an `io::Error` wrapping the
/// rustls error; those are TLS errors (retrying cannot help), not network trouble.
fn handshake_error(error: std::io::Error) -> ImapError {
    let tls_failure = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<tokio_rustls::rustls::Error>())
        .map(ToString::to_string);
    tls_failure.map_or_else(|| ImapError::Io(error), ImapError::Tls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio_rustls::rustls::{CertificateError, Error as TlsError};

    #[test]
    fn certificate_failures_are_tls_errors() {
        let refused = std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            TlsError::InvalidCertificate(CertificateError::UnknownIssuer),
        );
        assert!(
            matches!(handshake_error(refused), ImapError::Tls(reason) if reason.contains("certificate"))
        );
        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert!(matches!(handshake_error(reset), ImapError::Io(_)));
    }

    /// A server answering the handshake with plain text (e.g. STARTTLS on the TLS port).
    #[tokio::test]
    async fn non_tls_answer_is_a_tls_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.write_all(b"* OK IMAP server ready\r\n").await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        });
        let tcp = connect_tcp(("127.0.0.1", port)).await.unwrap();

        let error = upgrade_to_tls(tcp, "localhost").await.unwrap_err();

        assert!(matches!(error, ImapError::Tls(_)), "{error:?}");
        server.abort();
    }
}
