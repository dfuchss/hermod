//! Opening an authenticated session to a server.

use crate::error::{ImapError, Result};
use crate::session::{AsyncImapSession, Credentials, Greeting, read_greeting};
use crate::tls::{connect_tcp, upgrade_to_tls};
use async_imap::Client;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

/// How the connection is secured. Plain-text IMAP is deliberately not offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    /// TLS from the first byte, usually port 993.
    ImplicitTls,
    /// Plain connection upgraded with STARTTLS, usually port 143.
    StartTls,
}

/// Where an IMAP server listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAddress {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

/// A logged-in session over TLS.
pub type TlsImapSession = AsyncImapSession<TlsStream<TcpStream>>;

/// How long [`connect`] may take for TCP, TLS and login together.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Connects, secures the connection and logs in; fails after [`CONNECT_TIMEOUT`].
pub async fn connect(server: &ServerAddress, credentials: &Credentials) -> Result<TlsImapSession> {
    tokio::time::timeout(CONNECT_TIMEOUT, connect_and_login(server, credentials))
        .await
        .map_err(|_| ImapError::ConnectTimeout(CONNECT_TIMEOUT))?
}

async fn connect_and_login(
    server: &ServerAddress,
    credentials: &Credentials,
) -> Result<TlsImapSession> {
    let tcp = connect_tcp(&server.host, server.port).await?;
    match server.security {
        Security::ImplicitTls => {
            let tls = upgrade_to_tls(tcp, &server.host).await?;
            AsyncImapSession::login(tls, credentials, Greeting::Pending).await
        }
        Security::StartTls => {
            let mut client = Client::new(tcp);
            read_greeting(&mut client).await?;
            client.run_command_and_check_ok("STARTTLS", None).await?;
            let tls = upgrade_to_tls(client.into_inner(), &server.host).await?;
            AsyncImapSession::login(tls, credentials, Greeting::AlreadyRead).await
        }
    }
}
