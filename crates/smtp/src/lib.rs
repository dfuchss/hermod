//! SMTP submission for Hermod, done with `lettre`'s SMTP connection.
//!
//! [`send`] hands the message bytes to the server unchanged (a signed message must not be
//! re-encoded); `lettre` only dot-stuffs them on the wire, which the server undoes. The
//! transaction (MAIL, RCPT, DATA) is driven here, so a connection that breaks once the message
//! was handed over is told apart ([`SmtpError::Interrupted`]): the server may have taken it,
//! and sending it again could deliver it twice. TLS is
//! rustls with the operating system's certificate verifier (`rustls-platform-verifier`), like
//! `hermod-imap`; the only unencrypted mode is [`Security::InsecurePlainLoopback`], to this
//! computer only. Credentials come from the caller.

use lettre::address::{Address, AddressError, Envelope};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use lettre::transport::smtp::response::Severity;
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
    /// No TLS at all, and only if the host resolves to loopback addresses only (see
    /// `hermod_core::loopback`): for local test servers, set explicitly per account.
    InsecurePlainLoopback,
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
    /// A plain connection without TLS to a host that is not this computer.
    #[error(transparent)]
    NotLoopback(#[from] hermod_core::loopback::LoopbackError),
    #[error("{0} has no address to connect to")]
    Unreachable(String),
    /// The server does not offer what the message needs.
    #[error("the SMTP server does not accept {0}")]
    Unsupported(&'static str),
    #[error("SMTP: {0}")]
    Smtp(#[from] lettre::transport::smtp::Error),
    /// The connection broke (or the reply made no sense) after the whole message was handed
    /// over, before the server said whether it took it: it may have been sent.
    #[error(
        "the connection broke after the message was handed to the server, so it may have been \
         sent already: {0}"
    )]
    Interrupted(String),
    /// A positive reply of the wrong kind before the message was handed over.
    #[error("unexpected SMTP reply {0}")]
    UnexpectedReply(String),
}

impl SmtpError {
    /// Whether sending again cannot help (a refused address, a 5xx answer or a failed TLS
    /// handshake), as opposed to a network or server problem that may go away. Refused
    /// credentials are not permanent: the mail can go once the user typed the right password.
    pub fn is_permanent(&self) -> bool {
        match self {
            Self::InvalidAddress { .. }
            | Self::NoRecipients
            | Self::NotLoopback(_)
            | Self::Unsupported(_) => true,
            // An interrupted send is never sent again automatically
            // ([`Self::may_have_been_sent`]), but trying again is up to the user.
            Self::Unreachable(_) | Self::UnexpectedReply(_) | Self::Interrupted(_) => false,
            Self::Smtp(error) => {
                (error.is_permanent() && !self.refused_credentials()) || self.tls_failed()
            }
        }
    }

    /// Whether the server may have taken the message although the send failed: it must not be
    /// sent again unasked.
    pub fn may_have_been_sent(&self) -> bool {
        matches!(self, Self::Interrupted(_))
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

    /// Whether nobody listened at the address (nothing was sent).
    fn connection_refused(&self) -> bool {
        let Self::Smtp(error) = self else {
            return false;
        };
        std::iter::successors(std::error::Error::source(error), |source| source.source()).any(
            |source| {
                source
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
            },
        )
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
    if server.security == Security::InsecurePlainLoopback {
        return send_plain_loopback(server, credentials, &envelope, raw_message).await;
    }
    let connection = connection(server, &server.host, credentials)?;
    deliver(&connection, &envelope, raw_message).await
}

/// Sends without TLS once every address of the host is known to be a loopback address: the
/// connection goes to the checked addresses as IP literals, one after the other while they
/// refuse it, so the name is never resolved again (which could then point elsewhere).
async fn send_plain_loopback(
    server: &SmtpServer,
    credentials: &SmtpCredentials,
    envelope: &Envelope,
    raw_message: &[u8],
) -> Result<(), SmtpError> {
    let addresses = hermod_core::loopback::resolve_loopback(&server.host, server.port).await?;
    let mut outcome = Err(SmtpError::Unreachable(server.host.clone()));
    for address in addresses {
        let connection = connection(server, &address.ip().to_string(), credentials)?;
        outcome = deliver(&connection, envelope, raw_message).await;
        if !outcome.as_ref().is_err_and(SmtpError::connection_refused) {
            break;
        }
    }
    outcome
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

/// How the connection is secured.
enum Encryption {
    /// Only with [`Security::InsecurePlainLoopback`] (and in tests).
    None,
    StartTls(TlsParameters),
    Wrapper(TlsParameters),
}

/// Where and how to connect, and the login.
struct Connection {
    host: String,
    port: u16,
    encryption: Encryption,
    credentials: Option<Credentials>,
}

/// The connection to `host` (the server's name, or with [`Security::InsecurePlainLoopback`]
/// one of its checked addresses).
fn connection(
    server: &SmtpServer,
    host: &str,
    credentials: &SmtpCredentials,
) -> Result<Connection, SmtpError> {
    let encryption = match server.security {
        Security::StartTls => Encryption::StartTls(tls_parameters(&server.host)?),
        Security::ImplicitTls => Encryption::Wrapper(tls_parameters(&server.host)?),
        Security::InsecurePlainLoopback => Encryption::None,
    };
    Ok(Connection {
        host: host.to_owned(),
        port: server.port,
        encryption,
        credentials: Some(Credentials::new(
            credentials.username.clone(),
            credentials.password.clone(),
        )),
    })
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

/// Connects, logs in and sends one message; the connection is closed in any case.
async fn deliver(
    connection: &Connection,
    envelope: &Envelope,
    raw_message: &[u8],
) -> Result<(), SmtpError> {
    let mut session = connect(connection).await?;
    let result = match &connection.credentials {
        Some(credentials) => session
            .auth(&[Mechanism::Plain, Mechanism::Login], credentials)
            .await
            .map(drop)
            .map_err(SmtpError::from),
        None => Ok(()),
    };
    let result = match result {
        Ok(()) => transaction(&mut session, envelope, raw_message).await,
        Err(error) => Err(error),
    };
    // A broken connection is dropped as it is: QUIT could only wait for the timeout.
    if result.is_ok() {
        session.abort().await;
    }
    result
}

/// The SMTP session, TLS set up as `connection` asks (STARTTLS must succeed).
async fn connect(connection: &Connection) -> Result<AsyncSmtpConnection, SmtpError> {
    let hello = ClientId::default();
    let wrapper = match &connection.encryption {
        Encryption::Wrapper(parameters) => Some(parameters.clone()),
        Encryption::None | Encryption::StartTls(_) => None,
    };
    let address = (connection.host.as_str(), connection.port);
    let mut session =
        AsyncSmtpConnection::connect_tokio1(address, Some(COMMAND_TIMEOUT), &hello, wrapper, None)
            .await?;
    if let Encryption::StartTls(parameters) = &connection.encryption {
        session.starttls(parameters.clone(), &hello).await?;
    }
    Ok(session)
}

/// MAIL, RCPT and DATA, then the message. A refusal before the message is handed over leaves
/// it unsent; after it, only the server's reply says whether it took the message: without
/// one, it is [`SmtpError::Interrupted`].
async fn transaction(
    session: &mut AsyncSmtpConnection,
    envelope: &Envelope,
    raw_message: &[u8],
) -> Result<(), SmtpError> {
    let parameters = mail_parameters(session, envelope, raw_message)?;
    session
        .command(Mail::new(envelope.from().cloned(), parameters))
        .await?;
    for recipient in envelope.to() {
        session
            .command(Rcpt::new(recipient.clone(), Vec::new()))
            .await?;
    }
    let data = session.command(Data).await?;
    if data.code().severity != Severity::PositiveIntermediate {
        return Err(SmtpError::UnexpectedReply(data.code().to_string()));
    }
    match session.message(raw_message).await {
        Ok(reply) if reply.code().severity == Severity::PositiveCompletion => Ok(()),
        Ok(reply) => Err(SmtpError::Interrupted(format!(
            "unexpected reply {}",
            reply.code()
        ))),
        // A 4xx or 5xx reply: the server says it did not take the message.
        Err(error) if error.status().is_some() => Err(SmtpError::Smtp(error)),
        Err(error) => Err(SmtpError::Interrupted(error.to_string())),
    }
}

/// SMTPUTF8 for addresses that are not ASCII, 8BITMIME for such a message, as the server offers
/// them (else the message cannot be sent there).
fn mail_parameters(
    session: &AsyncSmtpConnection,
    envelope: &Envelope,
    raw_message: &[u8],
) -> Result<Vec<MailParameter>, SmtpError> {
    let offers = |extension| session.server_info().supports_feature(extension);
    let mut parameters = Vec::new();
    let ascii_addresses = envelope
        .from()
        .into_iter()
        .chain(envelope.to())
        .all(|address| AsRef::<str>::as_ref(address).is_ascii());
    if !ascii_addresses {
        if !offers(Extension::SmtpUtfEight) {
            return Err(SmtpError::Unsupported("addresses that are not ASCII"));
        }
        parameters.push(MailParameter::SmtpUtfEight);
    }
    if !raw_message.is_ascii() {
        if !offers(Extension::EightBitMime) {
            return Err(SmtpError::Unsupported("8-bit messages"));
        }
        parameters.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    Ok(parameters)
}

#[cfg(test)]
mod tests;
