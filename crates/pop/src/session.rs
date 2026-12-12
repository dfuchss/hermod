//! One POP3 connection.

use crate::error::{PopError, Result};
use crate::tls::{connect_tcp, upgrade_to_tls};
use crate::unstuff::Unstuffer;
use std::collections::HashSet;
use std::fmt;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::time::{Instant, timeout};

/// How long the server may stay silent before the connection is given up. The timer restarts
/// whenever bytes arrive, so a large message on a slow line is fine as long as it keeps
/// flowing; TCP keepalive notices a dead peer sooner (see `tls::connect_tcp`).
pub const DEFAULT_INACTIVITY_TIMEOUT: Duration = Duration::from_mins(5);

/// Longest status line accepted.
const MAX_STATUS_LINE: usize = 8 * 1024;
/// Largest `CAPA` listing accepted (it arrives before the login).
const MAX_CAPA: usize = 1024 * 1024;
/// Largest `LIST` or `UIDL` listing accepted.
const MAX_LISTING: usize = 64 * 1024 * 1024;
/// Largest message accepted by `RETR` and `TOP` (on the wire, dot-stuffing and the final
/// line included).
pub const MAX_MESSAGE: usize = 256 * 1024 * 1024;

/// Largest header `TOP n 0` may send (on the wire): a larger one is a broken or hostile
/// server's.
const MAX_HEADER: u64 = 1024 * 1024;

/// Where a streamed response goes, piece by piece; an error stops the response (and leaves
/// the session unusable).
pub type Sink<'a> = dyn FnMut(&[u8]) -> std::io::Result<()> + Send + 'a;

/// Slowest transfer still accepted, measured over one inactivity period. Without a floor a
/// peer sending a byte just before every timeout would hold the connection forever.
const MIN_BYTES_PER_SECOND: u64 = 256;

/// Tracks the throughput of one response.
struct Pace {
    window_start: Instant,
    bytes: u64,
}

impl Pace {
    fn new() -> Self {
        Self {
            window_start: Instant::now(),
            bytes: 0,
        }
    }

    /// Counts `received` bytes; false when a whole `window` passed with too few of them.
    fn keeps_up(&mut self, received: usize, window: Duration) -> bool {
        self.bytes += received as u64;
        if self.window_start.elapsed() < window {
            return true;
        }
        let enough = self.bytes >= window.as_secs() * MIN_BYTES_PER_SECOND;
        self.window_start = Instant::now();
        self.bytes = 0;
        enough
    }
}

/// Anything a POP3 session can run over: TCP, TLS, or an in-memory pipe in tests.
pub(crate) trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}

/// How to secure the connection. Plain text is offered only to this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    /// TLS from the first byte (port 995).
    Tls,
    /// Plain connection upgraded with `STLS` before logging in (port 110).
    StartTls,
    /// No TLS at all, and only if the host resolves to loopback addresses only (see
    /// `hermod_core::loopback`): for local test servers, set explicitly per account.
    InsecurePlainLoopback,
}

/// User name and password. The password is redacted in `Debug` output.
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

/// The answer to `STAT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub messages: u32,
    pub octets: u64,
}

/// The lines of a `CAPA` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities(pub Vec<String>);

impl Capabilities {
    /// Whether the server advertises `name` (case-insensitive, first word of a line).
    pub fn has(&self, name: &str) -> bool {
        self.0.iter().any(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case(name))
        })
    }
}

/// A POP3 session. Every network step fails with [`PopError::Timeout`] once the server has
/// been silent for the inactivity timeout; after a network or protocol error the session
/// refuses further commands.
pub struct PopSession {
    reader: BufReader<Box<dyn Transport>>,
    inactivity: Duration,
    greeting: String,
    broken: bool,
    /// The stream is encrypted (TLS from the start, or after `STLS`).
    pub(crate) secured: bool,
    logged_in: bool,
}

impl fmt::Debug for PopSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PopSession")
            .field("greeting", &self.greeting)
            .field("broken", &self.broken)
            .finish_non_exhaustive()
    }
}

impl PopSession {
    /// Connects to `host:port` securely and reads the greeting. Log in with
    /// [`PopSession::login`] afterwards.
    pub async fn connect(
        host: &str,
        port: u16,
        security: Security,
        inactivity: Duration,
    ) -> Result<Self> {
        match security {
            Security::Tls => {
                let tcp = connect_tcp((host, port), inactivity).await?;
                let tls = upgrade_to_tls(tcp, host, inactivity).await?;
                let mut session = Self::new(tls, inactivity).await?;
                session.secured = true;
                Ok(session)
            }
            Security::StartTls => {
                let tcp = connect_tcp((host, port), inactivity).await?;
                Self::new(tcp, inactivity).await?.start_tls(host).await
            }
            Security::InsecurePlainLoopback => {
                let addresses = hermod_core::loopback::resolve_loopback(host, port).await?;
                let tcp = connect_tcp(addresses.as_slice(), inactivity).await?;
                Self::new(tcp, inactivity).await
            }
        }
    }

    /// Starts a session on an already open stream and reads the greeting. Crate-private: a
    /// session over a stream of unknown security must not be handed to callers, who log in
    /// over it.
    pub(crate) async fn new(
        stream: impl Transport + 'static,
        inactivity: Duration,
    ) -> Result<Self> {
        let mut session = Self::without_greeting(Box::new(stream), inactivity);
        session.broken = true;
        let result = session.read_status("greeting", false).await;
        session.greeting = session.track(result)?;
        Ok(session)
    }

    fn without_greeting(stream: Box<dyn Transport>, inactivity: Duration) -> Self {
        Self {
            reader: BufReader::new(stream),
            inactivity,
            greeting: String::new(),
            broken: false,
            secured: false,
            logged_in: false,
        }
    }

    /// The text after `+OK` in the server greeting.
    pub fn greeting(&self) -> &str {
        &self.greeting
    }

    /// Upgrades the connection with `STLS`. Call before [`PopSession::login`]; capabilities
    /// learned earlier no longer hold afterwards.
    pub async fn start_tls(mut self, host: &str) -> Result<Self> {
        if self.secured || self.logged_in {
            return Err(PopError::InvalidInput(
                "STLS needs a plain connection that is not logged in yet",
            ));
        }
        self.exchange("STLS", "STLS", false).await?;
        if !self.reader.buffer().is_empty() {
            // Bytes already received in the clear must not be trusted as post-TLS data.
            return Err(PopError::UnexpectedResponse(
                "data received before the TLS handshake".to_owned(),
            ));
        }
        let inactivity = self.inactivity;
        let tls = upgrade_to_tls(self.reader.into_inner(), host, inactivity).await?;
        let mut session = Self::without_greeting(Box::new(tls), inactivity);
        session.secured = true;
        Ok(session)
    }

    /// `USER` and `PASS`. A refused password is [`PopError::AuthenticationFailed`].
    pub async fn login(&mut self, credentials: &Credentials) -> Result<()> {
        for value in [&credentials.username, &credentials.password] {
            if value.contains(['\r', '\n']) {
                return Err(PopError::InvalidInput(
                    "line break in user name or password",
                ));
            }
        }
        self.exchange("USER", &format!("USER {}", credentials.username), true)
            .await?;
        self.exchange("PASS", &format!("PASS {}", credentials.password), true)
            .await?;
        self.logged_in = true;
        Ok(())
    }

    /// `CAPA`.
    pub async fn capa(&mut self) -> Result<Capabilities> {
        let (_, body) = self.exchange_multiline("CAPA", "CAPA", MAX_CAPA).await?;
        Ok(Capabilities(lines(&body)))
    }

    /// `STAT`: message count and total size.
    pub async fn stat(&mut self) -> Result<Stat> {
        let text = self.exchange("STAT", "STAT", false).await?;
        // RFC 1939 allows trailing text ("+OK 2 320 octets").
        let mut tokens = text.split_whitespace();
        let parsed = tokens
            .next()
            .zip(tokens.next())
            .and_then(|(count, octets)| Some((count.parse().ok()?, octets.parse().ok()?)));
        let (messages, octets) = parsed.ok_or(PopError::UnexpectedResponse(text))?;
        Ok(Stat { messages, octets })
    }

    /// `LIST`: `(message number, size in octets)` of every message.
    pub async fn list(&mut self) -> Result<Vec<(u32, u64)>> {
        let (_, body) = self.exchange_multiline("LIST", "LIST", MAX_LISTING).await?;
        scan_listing(&body)
    }

    /// `UIDL`: `(message number, unique id)` of every message.
    pub async fn uidl(&mut self) -> Result<Vec<(u32, String)>> {
        let (_, body) = self.exchange_multiline("UIDL", "UIDL", MAX_LISTING).await?;
        scan_uidl(&body)
    }

    /// `RETR`: the raw message, dot-unstuffed, each line ending as the server sent it.
    pub async fn retr(&mut self, message: u32) -> Result<Vec<u8>> {
        let (_, body) = self
            .exchange_multiline("RETR", &format!("RETR {message}"), MAX_MESSAGE)
            .await?;
        Ok(body)
    }

    /// `TOP`: the headers and the first `lines` body lines of a message.
    pub async fn top(&mut self, message: u32, lines: u32) -> Result<Vec<u8>> {
        let (_, body) = self
            .exchange_multiline("TOP", &format!("TOP {message} {lines}"), MAX_MESSAGE)
            .await?;
        Ok(body)
    }

    /// `RETR` streamed: the message goes to `sink` piece by piece (dot-unstuffed, each line
    /// ending as the server sent it) instead of into memory, at most `limit` bytes on the wire
    /// ([`PopError::ResponseTooLarge`] beyond). Returns the bytes `sink` got.
    pub async fn retr_into(
        &mut self,
        message: u32,
        limit: u64,
        sink: &mut Sink<'_>,
    ) -> Result<u64> {
        self.exchange_streamed("RETR", &format!("RETR {message}"), limit, sink)
            .await
    }

    /// `TOP n 0`: the header of a message and the blank line after it (at most
    /// [`MAX_HEADER`] bytes).
    pub async fn top_header(&mut self, message: u32) -> Result<Vec<u8>> {
        let mut header = Vec::new();
        let mut keep = |bytes: &[u8]| {
            header.extend_from_slice(bytes);
            Ok(())
        };
        self.exchange_streamed("TOP", &format!("TOP {message} 0"), MAX_HEADER, &mut keep)
            .await?;
        Ok(header)
    }

    /// `DELE`: marks a message for deletion; it is removed when the session ends with
    /// [`PopSession::quit`].
    pub async fn dele(&mut self, message: u32) -> Result<()> {
        self.exchange("DELE", &format!("DELE {message}"), false)
            .await
            .map(drop)
    }

    /// `QUIT`: commits the deletions. An `-ERR` here means some of them were not applied.
    pub async fn quit(mut self) -> Result<()> {
        self.exchange("QUIT", "QUIT", false).await.map(drop)
    }

    // -- wire level --

    async fn exchange(&mut self, command: &'static str, line: &str, auth: bool) -> Result<String> {
        self.ensure_usable()?;
        // Broken until the answer is fully read: a cancelled future leaves it on the wire.
        self.broken = true;
        let result = self.send_and_read_status(command, line, auth).await;
        self.track(result)
    }

    async fn exchange_multiline(
        &mut self,
        command: &'static str,
        line: &str,
        limit: usize,
    ) -> Result<(String, Vec<u8>)> {
        self.ensure_usable()?;
        self.broken = true;
        let result = self.send_and_read_multiline(command, line, limit).await;
        self.track(result)
    }

    async fn exchange_streamed(
        &mut self,
        command: &'static str,
        line: &str,
        limit: u64,
        sink: &mut Sink<'_>,
    ) -> Result<u64> {
        self.ensure_usable()?;
        self.broken = true;
        let result = async {
            self.send(line).await?;
            self.read_status(command, false).await?;
            self.read_multiline_into(limit, sink).await
        }
        .await;
        self.track(result)
    }

    async fn send_and_read_status(
        &mut self,
        command: &'static str,
        line: &str,
        auth: bool,
    ) -> Result<String> {
        self.send(line).await?;
        self.read_status(command, auth).await
    }

    async fn send_and_read_multiline(
        &mut self,
        command: &'static str,
        line: &str,
        limit: usize,
    ) -> Result<(String, Vec<u8>)> {
        self.send(line).await?;
        let status = self.read_status(command, false).await?;
        let body = self.read_multiline(limit).await?;
        Ok((status, body))
    }

    fn ensure_usable(&self) -> Result<()> {
        if self.broken {
            Err(PopError::ConnectionClosed)
        } else {
            Ok(())
        }
    }

    /// Ends an exchange: the session is usable again unless the error may have left the
    /// stream out of step.
    fn track<T>(&mut self, result: Result<T>) -> Result<T> {
        self.broken = result.as_ref().is_err_and(PopError::breaks_connection);
        result
    }

    /// Writes one command line. Never logged: it may carry the password.
    async fn send(&mut self, line: &str) -> Result<()> {
        let inactivity = self.inactivity;
        let stream = self.reader.get_mut();
        let write = async {
            stream.write_all(line.as_bytes()).await?;
            stream.write_all(b"\r\n").await?;
            stream.flush().await
        };
        timeout(inactivity, write)
            .await
            .map_err(|_| PopError::Timeout(inactivity))??;
        Ok(())
    }

    /// Reads `+OK text` and returns the text, or maps `-ERR text` to an error.
    async fn read_status(&mut self, command: &'static str, auth: bool) -> Result<String> {
        let mut raw = Vec::new();
        self.read_line(&mut raw, MAX_STATUS_LINE, &mut Pace::new())
            .await?;
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end_matches(['\r', '\n']);
        let (word, text) = line.split_once(' ').unwrap_or((line, ""));
        let outcome = if word.eq_ignore_ascii_case("+OK") {
            Ok(text.trim().to_owned())
        } else if word.eq_ignore_ascii_case("-ERR") {
            Err(PopError::from_err_line(command, text.trim(), auth))
        } else {
            Err(PopError::UnexpectedResponse(line.to_owned()))
        };
        // The answer to PASS may echo the password.
        outcome.map_err(|error| {
            if command == "PASS" {
                error.withhold_text()
            } else {
                error
            }
        })
    }

    /// Reads a dot-terminated body, undoing the byte stuffing; the terminator is dropped and
    /// every other line keeps its line ending, so a message arrives byte for byte.
    async fn read_multiline(&mut self, limit: usize) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        let mut pace = Pace::new();
        loop {
            let start = body.len();
            self.read_line(&mut body, limit, &mut pace).await?;
            let line = &body[start..];
            if line == b".\r\n" || line == b".\n" {
                body.truncate(start);
                return Ok(body);
            }
            if line.first() == Some(&b'.') {
                body.remove(start);
            }
        }
    }

    /// Reads a dot-terminated body into `sink` as it arrives (see [`Unstuffer`]), at most
    /// `limit` bytes on the wire; returns the bytes `sink` got. The timeouts are those of
    /// [`Self::read_line`].
    async fn read_multiline_into(&mut self, limit: u64, sink: &mut Sink<'_>) -> Result<u64> {
        let inactivity = self.inactivity;
        let mut pace = Pace::new();
        let mut unstuffer = Unstuffer::new();
        let mut received = 0_u64;
        let mut written = 0_u64;
        loop {
            let chunk = timeout(inactivity, self.reader.fill_buf())
                .await
                .map_err(|_| PopError::Timeout(inactivity))??;
            if chunk.is_empty() {
                return Err(PopError::ConnectionClosed);
            }
            let mut counted = |bytes: &[u8]| {
                written += bytes.len() as u64;
                sink(bytes)
            };
            let ended = unstuffer.feed(chunk, &mut counted)?;
            let taken = ended.unwrap_or(chunk.len());
            self.reader.consume(taken);
            received += taken as u64;
            if !pace.keeps_up(taken, inactivity) {
                return Err(PopError::Timeout(inactivity));
            }
            if received > limit {
                return Err(PopError::ResponseTooLarge);
            }
            if ended.is_some() {
                return Ok(written);
            }
        }
    }

    /// Appends one line, including its `\n`, to `out`. The inactivity timer covers each
    /// read, not the whole line or response, so a big message on a slow but steady link is
    /// fine; `pace` ends a trickle that would restart the timer forever.
    async fn read_line(&mut self, out: &mut Vec<u8>, limit: usize, pace: &mut Pace) -> Result<()> {
        let inactivity = self.inactivity;
        loop {
            let chunk = timeout(inactivity, self.reader.fill_buf())
                .await
                .map_err(|_| PopError::Timeout(inactivity))??;
            if chunk.is_empty() {
                return Err(PopError::ConnectionClosed);
            }
            let line_end = chunk.iter().position(|&byte| byte == b'\n');
            let taken = line_end.map_or(chunk.len(), |index| index + 1);
            out.extend_from_slice(&chunk[..taken]);
            self.reader.consume(taken);
            if !pace.keeps_up(taken, inactivity) {
                return Err(PopError::Timeout(inactivity));
            }
            if out.len() > limit {
                return Err(PopError::ResponseTooLarge);
            }
            if line_end.is_some() {
                return Ok(());
            }
        }
    }
}

fn lines(body: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(body)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Parses the `number size` lines of a `LIST` listing; what follows the size is ignored (RFC
/// 1939 lets a server add more there).
fn scan_listing(body: &[u8]) -> Result<Vec<(u32, u64)>> {
    lines(body)
        .into_iter()
        .map(|line| {
            let mut tokens = line.split_whitespace();
            let parsed = tokens
                .next()
                .zip(tokens.next())
                .and_then(|(number, size)| Some((number.parse().ok()?, size.parse().ok()?)));
            parsed.ok_or(PopError::UnexpectedResponse(line))
        })
        .collect()
}

/// Parses a `UIDL` listing strictly: a unique id is 1 to 70 bytes of 0x21..=0x7E (RFC 1939),
/// and neither message numbers nor ids may repeat, or the engine's dedup would be fooled.
fn scan_uidl(body: &[u8]) -> Result<Vec<(u32, String)>> {
    let mut numbers = HashSet::new();
    let mut ids = HashSet::new();
    let mut entries = Vec::new();
    for raw in body.split_inclusive(|&byte| byte == b'\n') {
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let bad = || PopError::UnexpectedResponse("malformed UIDL line".to_owned());
        let (number, id) = line
            .iter()
            .position(|&byte| byte == b' ')
            .map(|space| (&line[..space], &line[space + 1..]))
            .ok_or_else(bad)?;
        let number: u32 = std::str::from_utf8(number)
            .ok()
            .and_then(|digits| digits.parse().ok())
            .ok_or_else(bad)?;
        let valid_id =
            (1..=70).contains(&id.len()) && id.iter().all(|byte| (0x21..=0x7E).contains(byte));
        if !valid_id || !numbers.insert(number) || !ids.insert(id) {
            return Err(bad());
        }
        entries.push((number, String::from_utf8_lossy(id).into_owned()));
    }
    Ok(entries)
}
