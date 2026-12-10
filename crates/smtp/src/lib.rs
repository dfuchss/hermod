//! SMTP submission for Hermod, done by `lettre`.
//!
//! [`send`] hands the message bytes to `lettre`'s `send_raw` unchanged (a signed message must
//! not be re-encoded); `lettre` only dot-stuffs them on the wire, which the server undoes. TLS is
//! rustls with the operating system's certificate verifier (`rustls-platform-verifier`), like
//! `hermod-imap`; there is no unencrypted mode. Credentials come from the caller.

use lettre::address::{Address, AddressError, Envelope};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use std::time::Duration;

/// How long one SMTP command may take before the send fails.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// How the connection to the server is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    /// Plain connection upgraded with STARTTLS, which must succeed (usually port 587).
    StartTls,
    /// TLS from the first byte (usually port 465).
    ImplicitTls,
}

/// An SMTP submission server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtpServer {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

/// User name and password for AUTH PLAIN or LOGIN.
#[derive(Clone, PartialEq, Eq)]
pub struct SmtpCredentials {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for SmtpCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SmtpCredentials")
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SmtpError {
    #[error("invalid address {address:?}: {source}")]
    InvalidAddress {
        address: String,
        source: AddressError,
    },
    #[error("the message has no recipients")]
    NoRecipients,
    #[error("SMTP: {0}")]
    Smtp(#[from] lettre::transport::smtp::Error),
}

impl SmtpError {
    /// Whether sending again cannot help (a refused address, a 5xx answer or a failed TLS
    /// handshake), as opposed to a network or server problem that may go away. Refused
    /// credentials are not permanent: the mail can go once the user typed the right password.
    pub fn is_permanent(&self) -> bool {
        match self {
            Self::InvalidAddress { .. } | Self::NoRecipients => true,
            Self::Smtp(error) => {
                (error.is_permanent() && !self.refused_credentials()) || self.tls_failed()
            }
        }
    }

    /// Whether TLS could not be set up: an untrusted certificate, or no TLS at all. lettre
    /// reports these as connection errors whose source is the `io::Error` tokio-rustls wraps
    /// the rustls error in.
    pub fn tls_failed(&self) -> bool {
        let Self::Smtp(error) = self else {
            return false;
        };
        let is_rustls = |error: &(dyn std::error::Error + 'static)| {
            error.is::<tokio_rustls::rustls::Error>()
                || error
                    .downcast_ref::<std::io::Error>()
                    .and_then(std::io::Error::get_ref)
                    .is_some_and(
                        <dyn std::error::Error + Send + Sync>::is::<tokio_rustls::rustls::Error>,
                    )
        };
        error.is_tls()
            || std::iter::successors(std::error::Error::source(error), |source| source.source())
                .any(is_rustls)
    }

    /// Whether the server refused the login (535, RFC 4954).
    pub fn refused_credentials(&self) -> bool {
        matches!(self, Self::Smtp(error)
            if error.status().is_some_and(|code| code.to_string() == "535"))
    }
}

/// Sends `raw_message` as it is to `recipients` (To, Cc and Bcc) through `server`.
pub async fn send(
    server: &SmtpServer,
    credentials: &SmtpCredentials,
    envelope_from: &str,
    recipients: &[String],
    raw_message: &[u8],
) -> Result<(), SmtpError> {
    let envelope = envelope(envelope_from, recipients)?;
    let transport = transport(server, credentials)?;
    deliver(&transport, &envelope, raw_message).await
}

/// The SMTP envelope: `MAIL FROM` and one `RCPT TO` per recipient.
pub fn envelope(envelope_from: &str, recipients: &[String]) -> Result<Envelope, SmtpError> {
    if recipients.is_empty() {
        return Err(SmtpError::NoRecipients);
    }
    let to = recipients
        .iter()
        .map(|recipient| parse_address(recipient))
        .collect::<Result<Vec<_>, _>>()?;
    Envelope::new(Some(parse_address(envelope_from)?), to).map_err(|_| SmtpError::NoRecipients)
}

fn parse_address(address: &str) -> Result<Address, SmtpError> {
    address
        .trim()
        .parse()
        .map_err(|source| SmtpError::InvalidAddress {
            address: address.to_owned(),
            source,
        })
}

fn transport(
    server: &SmtpServer,
    credentials: &SmtpCredentials,
) -> Result<AsyncSmtpTransport<Tokio1Executor>, SmtpError> {
    let parameters = tls_parameters(&server.host)?;
    let tls = match server.security {
        Security::StartTls => Tls::Required(parameters),
        Security::ImplicitTls => Tls::Wrapper(parameters),
    };
    Ok(
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(server.host.as_str())
            .port(server.port)
            .tls(tls)
            .credentials(Credentials::new(
                credentials.username.clone(),
                credentials.password.clone(),
            ))
            .authentication(vec![Mechanism::Plain, Mechanism::Login])
            .timeout(Some(COMMAND_TIMEOUT))
            .build(),
    )
}

/// rustls with the platform verifier; with the test-only feature `test-roots`, it also trusts
/// the roots of `hermod_core::test_roots`.
#[cfg(not(feature = "test-roots"))]
fn tls_parameters(host: &str) -> Result<TlsParameters, SmtpError> {
    Ok(TlsParameters::new_rustls(host.to_owned())?)
}

#[cfg(feature = "test-roots")]
fn tls_parameters(host: &str) -> Result<TlsParameters, SmtpError> {
    use lettre::transport::smtp::client::{Certificate, TlsParametersBuilder};
    let mut builder = TlsParametersBuilder::new(host.to_owned());
    for root in hermod_core::test_roots::roots() {
        builder = builder.add_root_certificate(Certificate::from_der(root.to_vec())?);
    }
    Ok(builder.build_rustls()?)
}

async fn deliver(
    transport: &AsyncSmtpTransport<Tokio1Executor>,
    envelope: &Envelope,
    raw_message: &[u8],
) -> Result<(), SmtpError> {
    transport.send_raw(envelope, raw_message).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
