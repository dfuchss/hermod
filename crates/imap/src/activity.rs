//! Inactivity timeout for IMAP commands: a command fails once the connection carried no data
//! for [`RESPONSE_TIMEOUT`], however long the whole answer (a large message on a slow line)
//! takes.
//!
//! Own code: tokio-io-timeout times out every pending read, also IDLE's intended wait of up to
//! 29 minutes, and its timeout can only be changed through the stream, which async-imap's IDLE
//! handle owns while waiting. Here only the steps wrapped in [`within`] are timed.

use crate::error::{ImapError, Result};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

/// How long the server may stay silent (and not take data) while Hermod waits for (the rest
/// of) an answer. A half-open connection would otherwise hang the account for good. TCP
/// keepalive usually notices a dead peer sooner (see `tls::connect_tcp`).
pub(crate) const RESPONSE_TIMEOUT: Duration = Duration::from_mins(5);

/// When data last moved over a connection; shared between [`Watched`] and its session.
#[derive(Clone, Debug)]
pub(crate) struct Activity(Arc<Mutex<Instant>>);

impl Activity {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    fn touch(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn silent_until(&self) -> Instant {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) + RESPONSE_TIMEOUT
    }
}

/// Runs one network step of a command, failing once the connection was silent for
/// [`RESPONSE_TIMEOUT`].
pub(crate) async fn within<Output, Failure: Into<ImapError>>(
    activity: &Activity,
    step: impl Future<Output = std::result::Result<Output, Failure>>,
) -> Result<Output> {
    activity.touch();
    let mut step = std::pin::pin!(step);
    loop {
        if let Ok(result) = tokio::time::timeout_at(activity.silent_until(), step.as_mut()).await {
            return result.map_err(Into::into);
        }
        if activity.silent_until() <= Instant::now() {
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
        if matches!(result, Poll::Ready(Ok(()))) && buffer.filled().len() > before {
            this.activity.touch();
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
        if matches!(result, Poll::Ready(Ok(written)) if written > 0) {
            this.activity.touch();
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
