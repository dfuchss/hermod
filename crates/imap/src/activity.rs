//! Time and size limits for IMAP commands: a command fails once the connection carried no
//! data for [`RESPONSE_TIMEOUT`], or once it ran longer than [`RESPONSE_TIMEOUT`] plus one
//! second for each [`MIN_PACE`] bytes it moved (a large message on a slow line is waited for,
//! a server that trickles a byte now and then is not), or once its answer grew beyond
//! [`MAX_ANSWER_BYTES`].
//!
//! Own code: tokio-io-timeout times out every pending read, also IDLE's intended wait of up to
//! 29 minutes, and its timeout can only be changed through the stream, which async-imap's IDLE
//! handle owns while waiting. Here only the steps wrapped in [`within`] are timed.

use crate::error::{ImapError, Result};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

/// How long the server may stay silent (and not take data) while Hermod waits for (the rest
/// of) an answer. A half-open connection would otherwise hang the account for good. TCP
/// keepalive usually notices a dead peer sooner (see `tls::connect_tcp`).
pub(crate) const RESPONSE_TIMEOUT: Duration = Duration::from_mins(5);

/// The slowest average pace, in bytes per second, a command's data may move at once it took
/// longer than [`RESPONSE_TIMEOUT`] (128 kbit/s): the largest answer then takes about 70
/// minutes at most.
pub(crate) const MIN_PACE: u64 = 16 * 1024;

/// The largest message Hermod downloads, by its `RFC822.SIZE`: a larger one is kept by its
/// header only (the engine checks the size before it fetches).
pub const MAX_MESSAGE_BYTES: u64 = 64 * 1024 * 1024;

/// The most bytes the server may send for one command: room for one message of
/// [`MAX_MESSAGE_BYTES`] with the rest of its answer, or the flags of about a million
/// messages. A server sending more is broken or hostile, and would otherwise make Hermod hold
/// it all in memory.
pub(crate) const MAX_ANSWER_BYTES: u64 = MAX_MESSAGE_BYTES + 1024 * 1024;

/// What a connection did during the current command.
#[derive(Debug)]
struct State {
    /// When data last moved.
    last: Instant,
    /// When the current command began.
    began: Instant,
    /// Bytes moved either way since then, for its pace.
    moved: u64,
    /// Bytes received since then, for its size.
    received: u64,
    /// The most bytes the current command's answer may have.
    limit: u64,
}

/// When data moved over a connection, and how much; shared between [`Watched`] and its
/// session.
#[derive(Clone, Debug)]
pub(crate) struct Activity(Arc<Mutex<State>>);

impl Activity {
    fn new() -> Self {
        let now = Instant::now();
        Self(Arc::new(Mutex::new(State {
            last: now,
            began: now,
            moved: 0,
            received: 0,
            limit: MAX_ANSWER_BYTES,
        })))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn touch(&self) {
        self.state().last = Instant::now();
    }

    /// Starts the limits of a new command whose answer may have up to `limit` bytes (at most
    /// [`MAX_ANSWER_BYTES`]).
    pub(crate) fn begin_command(&self, limit: u64) {
        let mut state = self.state();
        let now = Instant::now();
        state.last = now;
        state.began = now;
        state.moved = 0;
        state.received = 0;
        state.limit = limit.min(MAX_ANSWER_BYTES);
    }

    /// The most bytes the current command's answer may have.
    fn limit(&self) -> u64 {
        self.state().limit
    }

    /// Records `bytes` moved (`received` from the server, or sent); false once the
    /// command's answer is over its limit.
    fn moved(&self, bytes: usize, received: bool) -> bool {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        let mut state = self.state();
        state.last = Instant::now();
        state.moved = state.moved.saturating_add(bytes);
        if received {
            state.received = state.received.saturating_add(bytes);
        }
        state.received <= state.limit
    }

    fn too_large(&self) -> bool {
        let state = self.state();
        state.received > state.limit
    }

    /// When the current step fails: after [`RESPONSE_TIMEOUT`] of silence, or at the command's
    /// deadline (its [`RESPONSE_TIMEOUT`] plus the time its data earned at [`MIN_PACE`]).
    fn deadline(&self) -> Instant {
        let state = self.state();
        let earned = Duration::from_secs(state.moved / MIN_PACE);
        (state.last + RESPONSE_TIMEOUT).min(state.began + RESPONSE_TIMEOUT + earned)
    }
}

/// Runs one network step of a command, failing once the connection was silent for
/// [`RESPONSE_TIMEOUT`], the command ran past its deadline or its answer grew too large.
pub(crate) async fn within<Output, Failure: Into<ImapError>>(
    activity: &Activity,
    step: impl Future<Output = std::result::Result<Output, Failure>>,
) -> Result<Output> {
    activity.touch();
    let mut step = std::pin::pin!(step);
    loop {
        if let Ok(result) = tokio::time::timeout_at(activity.deadline(), step.as_mut()).await {
            return result.map_err(|error| {
                if activity.too_large() {
                    ImapError::AnswerTooLarge(activity.limit())
                } else {
                    error.into()
                }
            });
        }
        if activity.deadline() <= Instant::now() {
            return Err(ImapError::ResponseTimeout(RESPONSE_TIMEOUT));
        }
    }
}

/// A transport that records each read or write of data in its [`Activity`].
#[derive(Debug)]
pub(crate) struct Watched<Stream> {
    inner: Stream,
    activity: Activity,
}

impl<Stream> Watched<Stream> {
    pub(crate) fn new(inner: Stream) -> Self {
        Self {
            inner,
            activity: Activity::new(),
        }
    }

    pub(crate) fn activity(&self) -> &Activity {
        &self.activity
    }
}

impl<Stream: AsyncRead + Unpin> AsyncRead for Watched<Stream> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buffer.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(context, buffer);
        let read = buffer.filled().len() - before;
        if matches!(result, Poll::Ready(Ok(()))) && read > 0 && !this.activity.moved(read, true) {
            return Poll::Ready(Err(io::Error::other("the answer is too large")));
        }
        result
    }
}

impl<Stream: AsyncWrite + Unpin> AsyncWrite for Watched<Stream> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.inner).poll_write(context, data);
        if let Poll::Ready(Ok(written)) = result
            && written > 0
        {
            this.activity.moved(written, false);
        }
        result
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(context)
    }
}
