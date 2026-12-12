//! The `ImapSession` trait the sync engine talks to, and its async-imap implementation.

use crate::activity::{Activity, MAX_ANSWER_BYTES, Watched, within};
use crate::capabilities::{AuthMethod, ChangeDetection, ServerCapabilities};
use crate::commands::{
    append_command, create_command, delete_command, examine_command, fetch_flags_command,
    fetch_headers_command, fetch_partial_command, fetch_raw_command, fetch_sizes_command,
    rename_command, search_command, search_message_id_command, select_command, store_command,
    transfer_command,
};
use crate::error::{ImapError, Result};
use crate::responses::{
    appended_uid, apply_to_flag_fetch, apply_to_mailbox_status, apply_to_store_outcome,
    capability_names, copied_uids, header_message, mailbox_info, message_size, raw_message,
};
use crate::types::{
    FlagAction, FlagFetch, IdleOutcome, KnownMailboxState, MailboxInfo, MailboxStatus, MessageSize,
    ModSeq, RawMessage, SearchKey, StoreOutcome, Uid,
};
use crate::uid_set::UidSet;
use async_imap::extensions::idle::IdleResponse;
use async_imap::imap_proto::{MailboxDatum, RequestId, Response, Status};
use async_imap::types::UnsolicitedResponse;
use async_imap::{Authenticator, Client, Connection, Session};
use futures_util::TryStreamExt;
use futures_util::future::ready;
use std::fmt;
use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

/// The most mailboxes a LIST may name; more is a broken or hostile server's.
const MAX_MAILBOXES: usize = 10_000;

/// What the answer to a partial fetch may have beyond the piece asked for: its FETCH line,
/// the tagged completion and some unsolicited updates the server sends meanwhile.
const PARTIAL_ANSWER_SLACK: u64 = 256 * 1024;

/// What the sync and the replay of offline changes need from an IMAP connection, in domain
/// terms.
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

    /// The sizes (`RFC822.SIZE`) of the given messages in the open mailbox, to plan
    /// downloads in batches of bounded size.
    fn fetch_sizes(
        &mut self,
        uids: &UidSet,
    ) -> impl Future<Output = Result<Vec<MessageSize>>> + Send;

    /// The complete raw messages, in the order the server sends them, until they hold
    /// `max_bytes` (the first always): the server may send more than its `RFC822.SIZE` said,
    /// so the rest of the answer is read but dropped, and the caller asks for it again.
    fn fetch_raw(
        &mut self,
        uids: &UidSet,
        max_bytes: usize,
    ) -> impl Future<Output = Result<Vec<RawMessage>>> + Send;

    /// Bytes `offset..offset + length` of a message in the open mailbox
    /// (`BODY.PEEK[]<offset.length>`): fewer at its end (none past it); None if the server
    /// sent nothing for the UID (the message is gone). For downloading a message too large to
    /// hold in memory piece by piece: one answer is never much larger than `length`.
    fn fetch_partial(
        &mut self,
        uid: Uid,
        offset: u32,
        length: u32,
    ) -> impl Future<Output = Result<Option<Vec<u8>>>> + Send;

    /// The headers of the given messages (`BODY.PEEK[HEADER]`), for messages too large to
    /// download ([`crate::MAX_MESSAGE_BYTES`]).
    fn fetch_headers(
        &mut self,
        uids: &UidSet,
    ) -> impl Future<Output = Result<Vec<RawMessage>>> + Send;

    /// Opens a mailbox read-write, for the changes below.
    fn select(&mut self, mailbox: &str) -> impl Future<Output = Result<MailboxStatus>> + Send;

    /// Adds or removes flags of messages in the selected mailbox; with `unchanged_since` only
    /// of those that did not change on the server after that modseq (CONDSTORE; the others are
    /// [`StoreOutcome::modified`]).
    fn store_flags(
        &mut self,
        uids: &UidSet,
        action: FlagAction,
        flags: &[String],
        unchanged_since: Option<ModSeq>,
    ) -> impl Future<Output = Result<StoreOutcome>> + Send;

    /// Copies messages of the selected mailbox to `target`; with UIDPLUS the new UID of each
    /// as (source UID, target UID).
    fn copy_messages(
        &mut self,
        uids: &UidSet,
        target: &str,
    ) -> impl Future<Output = Result<Vec<(Uid, Uid)>>> + Send;

    /// Moves messages of the selected mailbox to `target` (needs MOVE); with UIDPLUS the new
    /// UID of each as (source UID, target UID).
    fn move_messages(
        &mut self,
        uids: &UidSet,
        target: &str,
    ) -> impl Future<Output = Result<Vec<(Uid, Uid)>>> + Send;

    /// Expunges `\Deleted` messages of the selected mailbox (`UID EXPUNGE`, needs UIDPLUS).
    fn expunge_messages(&mut self, uids: &UidSet) -> impl Future<Output = Result<()>> + Send;

    /// Appends `message` byte for byte to `mailbox` with `flags`; its UID if the server has
    /// UIDPLUS.
    fn append(
        &mut self,
        mailbox: &str,
        flags: &[String],
        message: &[u8],
    ) -> impl Future<Output = Result<Option<Uid>>> + Send;

    /// Like [`ImapSession::append`], with the message's INTERNALDATE (Unix seconds): imported
    /// mail keeps the date it arrived at first.
    fn append_dated(
        &mut self,
        mailbox: &str,
        flags: &[String],
        internal_date: i64,
        message: &[u8],
    ) -> impl Future<Output = Result<Option<Uid>>> + Send;

    /// Creates the mailbox `name` (modified UTF-7, with the server's hierarchy delimiter).
    fn create_mailbox(&mut self, name: &str) -> impl Future<Output = Result<()>> + Send;

    /// Renames the mailbox `from` to `to`; its inferiors move along (RFC 3501 RENAME).
    fn rename_mailbox(&mut self, from: &str, to: &str) -> impl Future<Output = Result<()>> + Send;

    /// Deletes the mailbox `name` with the messages still in it.
    fn delete_mailbox(&mut self, name: &str) -> impl Future<Output = Result<()>> + Send;

    /// The UIDs of the messages in the selected mailbox whose Message-ID contains
    /// `message_id` (`UID SEARCH HEADER`).
    fn search_message_id(
        &mut self,
        message_id: &str,
    ) -> impl Future<Output = Result<Vec<Uid>>> + Send;

    /// The UIDs of the messages in the selected mailbox that meet every key (`UID SEARCH`).
    fn search(&mut self, keys: &[SearchKey]) -> impl Future<Output = Result<Vec<Uid>>> + Send;

    /// Checks that the connection still answers (`NOOP`). News it brings about the open
    /// mailbox is dropped: callers open a mailbox afresh before they rely on its state.
    fn noop(&mut self) -> impl Future<Output = Result<()>> + Send;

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
    /// None only after an IDLE failed half-way or a timeout; then the connection is unusable.
    session: Option<Session<Watched<Stream>>>,
    activity: Activity,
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
        let stream = Watched::new(stream);
        let activity = stream.activity().clone();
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
            activity,
            capabilities,
            change_detection,
        })
    }

    /// The session for a new command, whose limits start now.
    fn session(&mut self) -> Result<&mut Session<Watched<Stream>>> {
        self.session_within(MAX_ANSWER_BYTES)
    }

    /// The session for a new command whose answer may have up to `limit` bytes.
    fn session_within(&mut self, limit: u64) -> Result<&mut Session<Watched<Stream>>> {
        self.activity.begin_command(limit);
        self.session.as_mut().ok_or(ImapError::ConnectionClosed)
    }

    /// Sends an APPEND `command` and then `message` as its literal.
    async fn append_with(&mut self, command: &str, message: &[u8]) -> Result<Option<Uid>> {
        let activity = self.activity.clone();
        let session = self.session()?;
        let appending = async {
            let tag = within(&activity, session.run_command(command)).await?;
            wait_for_continuation(session, &tag, command).await?;
            let stream = session.get_mut();
            within(&activity, stream.write_all(message)).await?;
            within(&activity, stream.write_all(b"\r\n")).await?;
            within(&activity, stream.flush()).await?;
            let mut uid = None;
            collect_until_tagged(session, &tag, command, |response| {
                uid = uid.or(appended_uid(response));
            })
            .await?;
            Ok(uid)
        };
        let result = appending.await;
        self.forget_after_timeout(result)
    }

    /// After a timeout or an answer cut short the connection's state is unknown: it is
    /// dropped, so every later command fails at once and the caller reconnects.
    fn forget_after_timeout<Output>(&mut self, result: Result<Output>) -> Result<Output> {
        if matches!(
            result,
            Err(ImapError::ResponseTimeout(_)
                | ImapError::AnswerTooLarge(_)
                | ImapError::TooManyMailboxes(_))
        ) {
            self.session = None;
        }
        result
    }

    /// Sends `command` and hands every response up to its tagged completion to
    /// `on_response`. Used where async-imap has no typed method (QRESYNC, VANISHED).
    async fn run_command_with(
        &mut self,
        command: &str,
        on_response: impl FnMut(&Response<'_>) + Send,
    ) -> Result<()> {
        self.run_command_within(command, MAX_ANSWER_BYTES, on_response)
            .await
    }

    /// [`Self::run_command_with`] for a command whose answer may have up to `limit` bytes.
    async fn run_command_within(
        &mut self,
        command: &str,
        limit: u64,
        on_response: impl FnMut(&Response<'_>) + Send,
    ) -> Result<()> {
        let activity = self.activity.clone();
        let result = match self.session_within(limit) {
            Ok(session) => match within(&activity, session.run_command(command)).await {
                Ok(tag) => collect_until_tagged(session, &tag, command, on_response).await,
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        self.forget_after_timeout(result)
    }

    /// `UID COPY` or `UID MOVE` of messages; the COPYUID mapping if reported.
    async fn transfer(
        &mut self,
        verb: &str,
        uids: &UidSet,
        target: &str,
    ) -> Result<Vec<(Uid, Uid)>> {
        let mut mapping = Vec::new();
        self.run_command_with(&transfer_command(verb, uids, target)?, |response| {
            mapping.extend(copied_uids(response));
        })
        .await?;
        Ok(mapping)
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
        let activity = self.activity.clone();
        let session = self.session()?;
        let listing = async {
            let names = session.list(Some(""), Some("*")).await?;
            names
                .map_ok(|name| mailbox_info(&name))
                .map_err(ImapError::from)
                .try_fold(Vec::new(), |mut mailboxes, mailbox| {
                    mailboxes.push(mailbox);
                    ready(if mailboxes.len() > MAX_MAILBOXES {
                        Err(ImapError::TooManyMailboxes(MAX_MAILBOXES))
                    } else {
                        Ok(mailboxes)
                    })
                })
                .await
        };
        let result = within::<Vec<MailboxInfo>, ImapError>(&activity, listing).await;
        self.forget_after_timeout(result)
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

    async fn fetch_sizes(&mut self, uids: &UidSet) -> Result<Vec<MessageSize>> {
        let mut sizes = Vec::new();
        self.run_command_with(&fetch_sizes_command(uids), |response| {
            sizes.extend(message_size(response));
        })
        .await?;
        Ok(sizes)
    }

    async fn fetch_raw(&mut self, uids: &UidSet, max_bytes: usize) -> Result<Vec<RawMessage>> {
        let mut messages = Vec::new();
        let mut kept = 0_usize;
        let mut full = false;
        self.run_command_with(&fetch_raw_command(uids), |response| {
            let Some(message) = raw_message(response) else {
                return;
            };
            kept = kept.saturating_add(message.bytes.len());
            full |= !messages.is_empty() && kept > max_bytes;
            if !full {
                messages.push(message);
            }
        })
        .await?;
        Ok(messages)
    }

    async fn fetch_partial(
        &mut self,
        uid: Uid,
        offset: u32,
        length: u32,
    ) -> Result<Option<Vec<u8>>> {
        let mut piece = None;
        // The piece and the lines around it: a server answering with far more is cut off
        // instead of filling memory up to the limit for whole messages.
        let limit = u64::from(length).saturating_add(PARTIAL_ANSWER_SLACK);
        let command = fetch_partial_command(uid, offset, length);
        self.run_command_within(&command, limit, |response| {
            if let Some(message) = raw_message(response).filter(|message| message.uid == uid) {
                piece = Some(message.bytes);
            }
        })
        .await?;
        Ok(piece)
    }

    async fn fetch_headers(&mut self, uids: &UidSet) -> Result<Vec<RawMessage>> {
        let mut headers = Vec::new();
        self.run_command_with(&fetch_headers_command(uids), |response| {
            headers.extend(header_message(response));
        })
        .await?;
        Ok(headers)
    }

    async fn select(&mut self, mailbox: &str) -> Result<MailboxStatus> {
        let mut status = MailboxStatus::default();
        self.run_command_with(&select_command(mailbox)?, |response| {
            apply_to_mailbox_status(&mut status, response);
        })
        .await?;
        Ok(status)
    }

    async fn store_flags(
        &mut self,
        uids: &UidSet,
        action: FlagAction,
        flags: &[String],
        unchanged_since: Option<ModSeq>,
    ) -> Result<StoreOutcome> {
        let command = store_command(uids, action, flags, unchanged_since)?;
        let mut outcome = StoreOutcome::default();
        self.run_command_with(&command, |response| {
            apply_to_store_outcome(&mut outcome, response);
        })
        .await?;
        Ok(outcome)
    }

    async fn copy_messages(&mut self, uids: &UidSet, target: &str) -> Result<Vec<(Uid, Uid)>> {
        self.transfer("COPY", uids, target).await
    }

    async fn move_messages(&mut self, uids: &UidSet, target: &str) -> Result<Vec<(Uid, Uid)>> {
        self.transfer("MOVE", uids, target).await
    }

    async fn expunge_messages(&mut self, uids: &UidSet) -> Result<()> {
        self.run_command_with(&format!("UID EXPUNGE {uids}"), |_| {})
            .await
    }

    /// async-imap's own `append` drops the APPENDUID code, so this sends the same command
    /// sequence itself: the command, the server's continuation, then the literal written
    /// straight to the stream (async-imap writes it the same way, unbuffered).
    async fn append(
        &mut self,
        mailbox: &str,
        flags: &[String],
        message: &[u8],
    ) -> Result<Option<Uid>> {
        let command = append_command(mailbox, flags, None, message.len())?;
        self.append_with(&command, message).await
    }

    async fn append_dated(
        &mut self,
        mailbox: &str,
        flags: &[String],
        internal_date: i64,
        message: &[u8],
    ) -> Result<Option<Uid>> {
        let command = append_command(mailbox, flags, Some(internal_date), message.len())?;
        self.append_with(&command, message).await
    }

    async fn create_mailbox(&mut self, name: &str) -> Result<()> {
        self.run_command_with(&create_command(name)?, |_| {}).await
    }

    async fn rename_mailbox(&mut self, from: &str, to: &str) -> Result<()> {
        self.run_command_with(&rename_command(from, to)?, |_| {})
            .await
    }

    async fn delete_mailbox(&mut self, name: &str) -> Result<()> {
        self.run_command_with(&delete_command(name)?, |_| {}).await
    }

    async fn search_message_id(&mut self, message_id: &str) -> Result<Vec<Uid>> {
        let mut uids = Vec::new();
        self.run_command_with(&search_message_id_command(message_id)?, |response| {
            if let Response::MailboxData(MailboxDatum::Search(found)) = response {
                uids.extend(found.iter().map(|uid| Uid(*uid)));
            }
        })
        .await?;
        Ok(uids)
    }

    async fn search(&mut self, keys: &[SearchKey]) -> Result<Vec<Uid>> {
        let literal_plus = self.capabilities.has("LITERAL+");
        let command = search_command(keys, literal_plus)?;
        let mut uids = Vec::new();
        self.run_command_with(&command, |response| {
            if let Response::MailboxData(MailboxDatum::Search(found)) = response {
                uids.extend(found.iter().map(|uid| Uid(*uid)));
            }
        })
        .await?;
        Ok(uids)
    }

    async fn noop(&mut self) -> Result<()> {
        self.run_command_with("NOOP", |_| {}).await
    }

    async fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome> {
        self.activity.begin_command(MAX_ANSWER_BYTES);
        let session = self.session.take().ok_or(ImapError::ConnectionClosed)?;
        let mut idle_handle = session.idle();
        within(&self.activity, idle_handle.init()).await?;
        let idle_response = {
            // Dropping the stop source would end the wait at once, so keep it bound.
            let (wait_for_change, _interrupt) = idle_handle.wait_with_timeout(timeout);
            wait_for_change.await?
        };
        self.activity.begin_command(MAX_ANSWER_BYTES);
        self.session = Some(within(&self.activity, idle_handle.done()).await?);
        Ok(match idle_response {
            IdleResponse::NewData(_) => IdleOutcome::Changed,
            IdleResponse::Timeout | IdleResponse::ManualInterrupt => IdleOutcome::TimedOut,
        })
    }

    async fn logout(mut self) -> Result<()> {
        let activity = self.activity.clone();
        within(&activity, self.session()?.logout()).await
    }
}

/// Reads responses until the tagged one for `tag`; fails unless it is OK. `on_response` sees
/// every response, the tagged OK included (it may carry a response code).
async fn collect_until_tagged<Stream: Transport>(
    connection: &mut Connection<Watched<Stream>>,
    tag: &RequestId,
    command: &str,
    mut on_response: impl FnMut(&Response<'_>) + Send,
) -> Result<()> {
    let activity = connection.get_ref().activity().clone();
    loop {
        let response = within(&activity, connection.read_response())
            .await?
            .ok_or(ImapError::ConnectionClosed)?;
        match response.parsed() {
            Response::Done {
                tag: done_tag,
                status,
                outcome,
            } if done_tag == tag => {
                return match status {
                    Status::Ok => {
                        on_response(response.parsed());
                        Ok(())
                    }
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

/// Reads until the server's `+` continuation for a literal; fails if the command is answered
/// (refused) instead.
async fn wait_for_continuation<Stream: Transport>(
    connection: &mut Connection<Watched<Stream>>,
    tag: &RequestId,
    command: &str,
) -> Result<()> {
    let activity = connection.get_ref().activity().clone();
    loop {
        let response = within(&activity, connection.read_response())
            .await?
            .ok_or(ImapError::ConnectionClosed)?;
        match response.parsed() {
            Response::Continue { .. } => return Ok(()),
            Response::Done {
                tag: done_tag,
                outcome,
                ..
            } if done_tag == tag => {
                return Err(ImapError::CommandFailed {
                    command: command_name(command),
                    reason: outcome.information.as_deref().unwrap_or("").to_owned(),
                });
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => return Err(ImapError::ConnectionClosed),
            _ => {}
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
    login_result.map_err(|(error, _client)| login_error(error))
}

/// RFC 5530 response codes of a refused login that say nothing about the credentials.
const LOGIN_TEMPORARILY_REFUSED: [&str; 3] = ["[UNAVAILABLE]", "[INUSE]", "[LIMIT]"];

/// Only a NO answer refuses the credentials; a lost connection or a NO with a code like
/// `[UNAVAILABLE]` does not (async-imap keeps a code imap-proto does not know in the text).
fn login_error(error: async_imap::error::Error) -> ImapError {
    match error {
        async_imap::error::Error::No(text)
            if LOGIN_TEMPORARILY_REFUSED
                .iter()
                .any(|code| text.contains(code)) =>
        {
            ImapError::LoginUnavailable(text)
        }
        error @ async_imap::error::Error::No(_) => ImapError::Login(error),
        async_imap::error::Error::Io(error) => ImapError::Io(error),
        async_imap::error::Error::ConnectionLost => ImapError::ConnectionClosed,
        error => ImapError::Protocol(error),
    }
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
