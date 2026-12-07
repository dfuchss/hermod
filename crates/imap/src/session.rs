//! The `ImapSession` trait the sync engine talks to, and its async-imap implementation.

use crate::capabilities::{AuthMethod, ChangeDetection, ServerCapabilities};
use crate::commands::{examine_command, fetch_flags_command, fetch_raw_command};
use crate::error::{ImapError, Result};
use crate::responses::{
    apply_to_flag_fetch, apply_to_mailbox_status, capability_names, mailbox_info, raw_message,
};
use crate::types::{
    FlagFetch, IdleOutcome, KnownMailboxState, MailboxInfo, MailboxStatus, ModSeq, RawMessage,
};
use crate::uid_set::UidSet;
use async_imap::extensions::idle::IdleResponse;
use async_imap::imap_proto::{RequestId, Response, Status};
use async_imap::types::UnsolicitedResponse;
use async_imap::{Authenticator, Client, Connection, Session};
use futures_util::TryStreamExt;
use std::fmt;
use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

/// What the read-only sync needs from an IMAP connection, in domain terms.
/// Implemented by [`AsyncImapSession`]; tests of the engine can use a fake.
pub trait ImapSession: Send {
    /// Capabilities after login.
    fn capabilities(&self) -> &ServerCapabilities;

    /// The change detection this session uses (QRESYNC is already enabled if chosen).
    fn change_detection(&self) -> ChangeDetection;

    /// All mailboxes (`LIST "" *`).
    fn list_mailboxes(&mut self) -> impl Future<Output = Result<Vec<MailboxInfo>>> + Send;

    /// Opens a mailbox read-only. With QRESYNC and a known state the status also carries the
    /// vanished UIDs and flag changes since then.
    fn examine(
        &mut self,
        mailbox: &str,
        known_state: Option<KnownMailboxState>,
    ) -> impl Future<Output = Result<MailboxStatus>> + Send;

    /// UIDs and flags (plus modseq with CONDSTORE) of the given messages in the open mailbox;
    /// with `changed_since` only those changed after that modseq (ignored without CONDSTORE).
    fn fetch_flags(
        &mut self,
        uids: &UidSet,
        changed_since: Option<ModSeq>,
    ) -> impl Future<Output = Result<FlagFetch>> + Send;

    /// The complete raw messages; batch large sets with [`UidSet::batches`].
    fn fetch_raw(&mut self, uids: &UidSet) -> impl Future<Output = Result<Vec<RawMessage>>> + Send;

    /// Waits (IDLE) until the open mailbox changes or `timeout` passes.
    fn idle(&mut self, timeout: Duration) -> impl Future<Output = Result<IdleOutcome>> + Send;

    fn logout(self) -> impl Future<Output = Result<()>> + Send
    where
        Self: Sized;
}

/// Byte stream an IMAP session runs over (TLS in production, an in-memory pipe in tests).
pub trait Transport: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send {}

impl<Stream: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send> Transport for Stream {}

/// Login data of an account.
#[derive(Clone)]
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

/// Whether the server greeting still has to be read (not after STARTTLS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Greeting {
    Pending,
    AlreadyRead,
}

/// [`ImapSession`] on top of async-imap.
#[derive(Debug)]
pub struct AsyncImapSession<Stream: Transport> {
    /// None only after an IDLE failed half-way; then the connection is unusable.
    session: Option<Session<Stream>>,
    capabilities: ServerCapabilities,
    change_detection: ChangeDetection,
}

impl<Stream: Transport> AsyncImapSession<Stream> {
    /// Logs in over an established (TLS) stream and enables QRESYNC if the server has it.
    pub async fn login(
        stream: Stream,
        credentials: &Credentials,
        greeting: Greeting,
    ) -> Result<Self> {
        let mut client = Client::new(stream);
        if greeting == Greeting::Pending {
            read_greeting(&mut client).await?;
        }
        let capabilities = query_capabilities(&mut client).await?;
        let mut session = authenticate(client, &capabilities, credentials).await?;
        // Capabilities often grow after login, so ask again.
        let capabilities = query_capabilities(&mut session).await?;
        let change_detection = capabilities.change_detection();
        if change_detection == ChangeDetection::QuickResync {
            session.run_command_and_check_ok("ENABLE QRESYNC").await?;
        }
        Ok(Self {
            session: Some(session),
            capabilities,
            change_detection,
        })
    }

    fn session(&mut self) -> Result<&mut Session<Stream>> {
        self.session.as_mut().ok_or(ImapError::ConnectionClosed)
    }

    /// Sends `command` and hands every response up to its tagged completion to
    /// `on_response`. Used where async-imap has no typed method (QRESYNC, VANISHED).
    async fn run_command_with(
        &mut self,
        command: &str,
        on_response: impl FnMut(&Response<'_>) + Send,
    ) -> Result<()> {
        let session = self.session()?;
        let tag = session.run_command(command).await?;
        collect_until_tagged(session, &tag, command, on_response).await
    }
}

impl<Stream: Transport> ImapSession for AsyncImapSession<Stream> {
    fn capabilities(&self) -> &ServerCapabilities {
        &self.capabilities
    }

    fn change_detection(&self) -> ChangeDetection {
        self.change_detection
    }

    async fn list_mailboxes(&mut self) -> Result<Vec<MailboxInfo>> {
        let session = self.session()?;
        let names = session.list(Some(""), Some("*")).await?;
        Ok(names
            .map_ok(|name| mailbox_info(&name))
            .try_collect()
            .await?)
    }

    async fn examine(
        &mut self,
        mailbox: &str,
        known_state: Option<KnownMailboxState>,
    ) -> Result<MailboxStatus> {
        let command = examine_command(mailbox, self.change_detection, known_state)?;
        let mut status = MailboxStatus::default();
        self.run_command_with(&command, |response| {
            apply_to_mailbox_status(&mut status, response);
        })
        .await?;
        Ok(status)
    }

    async fn fetch_flags(
        &mut self,
        uids: &UidSet,
        changed_since: Option<ModSeq>,
    ) -> Result<FlagFetch> {
        let command = fetch_flags_command(uids, self.change_detection, changed_since);
        let mut flag_fetch = FlagFetch::default();
        self.run_command_with(&command, |response| {
            apply_to_flag_fetch(&mut flag_fetch, response);
        })
        .await?;
        Ok(flag_fetch)
    }

    async fn fetch_raw(&mut self, uids: &UidSet) -> Result<Vec<RawMessage>> {
        let mut messages = Vec::new();
        self.run_command_with(&fetch_raw_command(uids), |response| {
            messages.extend(raw_message(response));
        })
        .await?;
        Ok(messages)
    }

    async fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome> {
        let session = self.session.take().ok_or(ImapError::ConnectionClosed)?;
        let mut idle_handle = session.idle();
        idle_handle.init().await?;
        let idle_response = {
            // Dropping the stop source would end the wait at once, so keep it bound.
            let (wait_for_change, _interrupt) = idle_handle.wait_with_timeout(timeout);
            wait_for_change.await?
        };
        self.session = Some(idle_handle.done().await?);
        Ok(match idle_response {
            IdleResponse::NewData(_) => IdleOutcome::Changed,
            IdleResponse::Timeout | IdleResponse::ManualInterrupt => IdleOutcome::TimedOut,
        })
    }

    async fn logout(mut self) -> Result<()> {
        Ok(self.session()?.logout().await?)
    }
}

/// Reads responses until the tagged one for `tag`; fails unless it is OK.
async fn collect_until_tagged<Stream: Transport>(
    connection: &mut Connection<Stream>,
    tag: &RequestId,
    command: &str,
    mut on_response: impl FnMut(&Response<'_>) + Send,
) -> Result<()> {
    loop {
        let response = connection
            .read_response()
            .await?
            .ok_or(ImapError::ConnectionClosed)?;
        match response.parsed() {
            Response::Done {
                tag: done_tag,
                status,
                outcome,
            } if done_tag == tag => {
                return match status {
                    Status::Ok => Ok(()),
                    _ => Err(ImapError::CommandFailed {
                        command: command_name(command),
                        reason: outcome.information.as_deref().unwrap_or("").to_owned(),
                    }),
                };
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => return Err(ImapError::ConnectionClosed),
            other => on_response(other),
        }
    }
}

/// The command without its arguments, for error messages (`UID FETCH`, `EXAMINE`).
fn command_name(command: &str) -> String {
    let mut words = command.split(' ');
    match (words.next(), words.next()) {
        (Some("UID"), Some(second)) => format!("UID {second}"),
        (Some(first), _) => first.to_owned(),
        (None, _) => String::new(),
    }
}

pub(crate) async fn read_greeting<Stream: Transport>(client: &mut Client<Stream>) -> Result<()> {
    let greeting = client
        .read_response()
        .await?
        .ok_or(ImapError::ConnectionClosed)?;
    match greeting.parsed() {
        Response::Data {
            status: Status::Ok | Status::PreAuth,
            ..
        } => Ok(()),
        other => Err(ImapError::UnexpectedResponse(format!("{other:?}"))),
    }
}

/// Runs CAPABILITY via async-imap; the untagged answer arrives on the unsolicited channel.
async fn query_capabilities<Stream: Transport>(
    connection: &mut Connection<Stream>,
) -> Result<ServerCapabilities> {
    let (sender, receiver) = async_channel::unbounded();
    connection
        .run_command_and_check_ok("CAPABILITY", Some(sender))
        .await?;
    let mut names = Vec::new();
    while let Ok(UnsolicitedResponse::Other(response)) = receiver.try_recv() {
        names.extend(capability_names(response.parsed()));
    }
    Ok(ServerCapabilities::new(names))
}

async fn authenticate<Stream: Transport>(
    client: Client<Stream>,
    capabilities: &ServerCapabilities,
    credentials: &Credentials,
) -> Result<Session<Stream>> {
    let login_result = match capabilities.auth_method() {
        Some(AuthMethod::Plain) => {
            client
                .authenticate("PLAIN", PlainAuthenticator(credentials))
                .await
        }
        Some(AuthMethod::Login) => {
            client
                .login(&credentials.username, &credentials.password)
                .await
        }
        None => return Err(ImapError::NoUsableAuthMethod),
    };
    login_result.map_err(|(error, _client)| ImapError::Login(error))
}

/// SASL PLAIN (RFC 4616): `\0username\0password`.
struct PlainAuthenticator<'credentials>(&'credentials Credentials);

impl Authenticator for PlainAuthenticator<'_> {
    type Response = String;

    fn process(&mut self, _challenge: &[u8]) -> Self::Response {
        format!("\0{}\0{}", self.0.username, self.0.password)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_drop_arguments() {
        assert_eq!(command_name("UID FETCH 1:* (UID FLAGS)"), "UID FETCH");
        assert_eq!(command_name(r#"EXAMINE "INBOX""#), "EXAMINE");
    }

    #[test]
    fn credentials_debug_hides_password() {
        let credentials = Credentials {
            username: "me".to_owned(),
            password: "secret".to_owned(),
        };
        assert!(!format!("{credentials:?}").contains("secret"));
    }
}
