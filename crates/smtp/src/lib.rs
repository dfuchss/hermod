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
//!
//! Every step has a time limit, so a server that stops answering (or a connection left
//! half-open, as after the computer slept) cannot hold the send forever: setting up the session
//! (connect, TLS, greeting, EHLO), STARTTLS, AUTH and each command get their own; handing over
//! the message and hearing the reply get one scaled by its size. A step that runs out before
//! the server asked for the message (DATA's 354) leaves it unsent ([`SmtpError::TimedOut`]);
//! after that it may have been sent ([`SmtpError::Interrupted`]). Once the server took it, QUIT
//! gets only a short while: the message counts as sent either way. [`send_time_limit`] bounds
//! the whole send.

use lettre::address::{Address, AddressError, Envelope};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use lettre::transport::smtp::response::Severity;
use std::time::Duration;

/// How long one command may take, from sending it to the server's whole reply. STARTTLS with
/// its handshake and new EHLO, and AUTH with all its rounds, count as one command.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the TCP connect to one of the server's addresses may take.
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long setting up the session may take: resolving the name, the TCP connect, TLS from the
/// first byte, the server's greeting and EHLO.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long handing over an empty message and hearing the reply may take ...
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(60);

/// ... plus one second per this many bytes of the message: a big message on a slow line has
/// time, while a server that trickles cannot stretch the send indefinitely.
const MESSAGE_BYTES_PER_SECOND: usize = 64 * 1024;

/// How long QUIT may take once the server took the message, which counts as sent either way.
const QUIT_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// The server did not answer this step in time, before it asked for the message: the
    /// message was not sent.
    #[error("the SMTP server did not answer in time ({0})")]
    TimedOut(&'static str),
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
            Self::Unreachable(_)
            | Self::UnexpectedReply(_)
            | Self::Interrupted(_)
            | Self::TimedOut(_) => false,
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

/// Sends `raw_message` as it is to `recipients` (To, Cc and Bcc) through `server`, within
/// [`send_time_limit`].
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
    let addresses = within(
        CONNECT_TIMEOUT,
        "resolving",
        hermod_core::loopback::resolve_loopback(&server.host, server.port),
    )
    .await?;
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

/// The longest [`send`] takes to one server address: the sum of the limits of its steps. With
/// [`Security::InsecurePlainLoopback`] it first resolves the host on its own and may try
/// several addresses, but only after one refused the connection at once.
pub fn send_time_limit(recipients: usize, message_len: usize) -> Duration {
    // STARTTLS, AUTH, MAIL FROM, DATA and one RCPT TO per recipient.
    let commands = u32::try_from(recipients.saturating_add(4)).unwrap_or(u32::MAX);
    // Resolving (plain loopback only) and connecting.
    CONNECT_TIMEOUT
        .saturating_mul(2)
        .saturating_add(COMMAND_TIMEOUT.saturating_mul(commands))
        .saturating_add(message_timeout(message_len))
        .saturating_add(QUIT_TIMEOUT)
}

/// How long handing over a message of `len` bytes and hearing the reply may take.
fn message_timeout(len: usize) -> Duration {
    let seconds = u64::try_from(len / MESSAGE_BYTES_PER_SECOND).unwrap_or(u64::MAX);
    MESSAGE_TIMEOUT.saturating_add(Duration::from_secs(seconds))
}

/// Runs `step` (a lettre step or the loopback lookup), failing with [`SmtpError::TimedOut`]
/// (naming `what`) once it takes longer than `limit`.
async fn within<T, E: Into<SmtpError>>(
    limit: Duration,
    what: &'static str,
    step: impl Future<Output = Result<T, E>>,
) -> Result<T, SmtpError> {
    tokio::time::timeout(limit, step)
        .await
        .map_err(|_| SmtpError::TimedOut(what))?
        .map_err(Into::into)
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
        Some(credentials) => within(
            COMMAND_TIMEOUT,
            "login",
            session.auth(&[Mechanism::Plain, Mechanism::Login], credentials),
        )
        .await
        .map(drop),
        None => Ok(()),
    };
    let result = match result {
        Ok(()) => transaction(&mut session, envelope, raw_message).await,
        Err(error) => Err(error),
    };
    // A broken connection is dropped as it is: QUIT could only wait for the timeout. After a
    // send, QUIT gets a short while, then the connection is closed all the same.
    if result.is_ok() {
        let _ = tokio::time::timeout(QUIT_TIMEOUT, session.abort()).await;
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
    let setup = AsyncSmtpConnection::connect_tokio1(
        address,
        Some(TCP_CONNECT_TIMEOUT),
        &hello,
        wrapper,
        None,
    );
    let mut session = within(CONNECT_TIMEOUT, "connecting", setup).await?;
    if let Encryption::StartTls(parameters) = &connection.encryption {
        let upgrade = session.starttls(parameters.clone(), &hello);
        within(COMMAND_TIMEOUT, "STARTTLS", upgrade).await?;
    }
    Ok(session)
}

/// MAIL, RCPT and DATA, then the message. A refusal before the message is handed over leaves
/// it unsent; after it, only the server's reply says whether it took the message: without
/// one (in time), it is [`SmtpError::Interrupted`].
async fn transaction(
    session: &mut AsyncSmtpConnection,
    envelope: &Envelope,
    raw_message: &[u8],
) -> Result<(), SmtpError> {
    let parameters = mail_parameters(session, envelope, raw_message)?;
    let mail = session.command(Mail::new(envelope.from().cloned(), parameters));
    within(COMMAND_TIMEOUT, "MAIL FROM", mail).await?;
    for recipient in envelope.to() {
        let rcpt = session.command(Rcpt::new(recipient.clone(), Vec::new()));
        within(COMMAND_TIMEOUT, "RCPT TO", rcpt).await?;
    }
    let data = within(COMMAND_TIMEOUT, "DATA", session.command(Data)).await?;
    if data.code().severity != Severity::PositiveIntermediate {
        return Err(SmtpError::UnexpectedReply(data.code().to_string()));
    }
    let handed_over = tokio::time::timeout(
        message_timeout(raw_message.len()),
        session.message(raw_message),
    )
    .await;
    let Ok(handed_over) = handed_over else {
        return Err(SmtpError::Interrupted(
            "the server did not confirm the message in time".to_owned(),
        ));
    };
    match handed_over {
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
