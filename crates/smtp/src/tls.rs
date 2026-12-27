//! TLS from the first byte, over a connection opened here: lettre sets up TLS itself only on
//! connections it opens (one address after the other) or with STARTTLS.

use crate::SmtpError;
use lettre::transport::smtp::client::AsyncTokioStream;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;

/// What the TLS handshake with a server needs.
pub(crate) struct ImplicitTls {
    connector: TlsConnector,
    server_name: ServerName<'static>,
}

impl ImplicitTls {
    /// Verifies the certificate for `host` with the platform verifier.
    pub(crate) fn new(host: &str) -> Result<Self, SmtpError> {
        let config = client_config().map_err(io::Error::other)?;
        let server_name = ServerName::try_from(host.to_owned())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        Ok(Self {
            connector: TlsConnector::from(Arc::new(config)),
            server_name,
        })
    }

    /// Runs the TLS handshake over `tcp`.
    pub(crate) async fn handshake(&self, tcp: TcpStream) -> io::Result<TlsTransport> {
        self.connector
            .connect(self.server_name.clone(), tcp)
            .await
            .map(TlsTransport)
    }
}

/// The platform verifier's configuration; with the test-only feature `test-roots`, it also
/// trusts the roots of `hermod_core::test_roots`.
#[cfg(not(feature = "test-roots"))]
fn client_config() -> Result<ClientConfig, tokio_rustls::rustls::Error> {
    use rustls_platform_verifier::ConfigVerifierExt;
    ClientConfig::with_platform_verifier()
}

#[cfg(feature = "test-roots")]
fn client_config() -> Result<ClientConfig, tokio_rustls::rustls::Error> {
    hermod_core::test_roots::client_config()
}

/// A TLS stream in the form lettre takes an open connection.
#[derive(Debug)]
pub(crate) struct TlsTransport(TlsStream<TcpStream>);

impl AsyncTokioStream for TlsTransport {
    fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.get_ref().0.peer_addr()
    }
}

impl AsyncRead for TlsTransport {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(context, buffer)
    }
}

impl AsyncWrite for TlsTransport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(context)
    }
}
