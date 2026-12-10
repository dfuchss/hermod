//! Opening an authenticated session to a server.

use crate::error::{ImapError, Result};
use crate::session::{AsyncImapSession, Credentials, Greeting, read_greeting};
use crate::tls::{connect_tcp, upgrade_to_tls};
use async_imap::Client;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_util::either::Either;

/// How the connection is secured. Plain-text IMAP is offered only to this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    /// TLS from the first byte, usually port 993.
    ImplicitTls,
    /// Plain connection upgraded with STARTTLS, usually port 143.
    StartTls,
    /// No TLS at all, and only if the host resolves to loopback addresses only (see
    /// `hermod_core::loopback`): for local test servers, set explicitly per account.
    InsecurePlainLoopback,
}

/// Where an IMAP server listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAddress {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

/// The stream of a session: TLS, or plain TCP to this computer
/// ([`Security::InsecurePlainLoopback`]).
pub(crate) type ImapStream = Either<TlsStream<TcpStream>, TcpStream>;

/// A logged-in session over TLS (or, explicitly, over plain TCP to this computer).
pub type TlsImapSession = AsyncImapSession<ImapStream>;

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
    let host = server.host.as_str();
    match server.security {
        Security::ImplicitTls => {
            let tcp = connect_tcp((host, server.port)).await?;
            let tls = upgrade_to_tls(tcp, host).await?;
            AsyncImapSession::login(Either::Left(tls), credentials, Greeting::Pending).await
        }
        Security::StartTls => {
            let mut client = Client::new(connect_tcp((host, server.port)).await?);
            read_greeting(&mut client).await?;
            client.run_command_and_check_ok("STARTTLS", None).await?;
            let tls = upgrade_to_tls(client.into_inner(), host).await?;
            AsyncImapSession::login(Either::Left(tls), credentials, Greeting::AlreadyRead).await
        }
        Security::InsecurePlainLoopback => {
            let addresses = hermod_core::loopback::resolve_loopback(host, server.port).await?;
            let tcp = connect_tcp(addresses.as_slice()).await?;
            AsyncImapSession::login(Either::Right(tcp), credentials, Greeting::Pending).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Other hosts never get a connection in plain mode.
    #[tokio::test]
    async fn plain_mode_refuses_other_hosts() {
        let credentials = Credentials {
            username: "ada".to_owned(),
            password: "secret".to_owned(),
        };
        for host in ["192.0.2.1", "0.0.0.0", "::", "::ffff:127.0.0.1", "fe80::1"] {
            let server = ServerAddress {
                host: host.to_owned(),
                port: 143,
                security: Security::InsecurePlainLoopback,
            };
            let error = connect(&server, &credentials).await.unwrap_err();
            assert!(
                matches!(error, ImapError::NotLoopback(_)),
                "{host}: {error}"
            );
        }
    }
}
