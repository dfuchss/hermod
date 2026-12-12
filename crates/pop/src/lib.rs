//! A POP3 client (RFC 1939, CAPA/STLS/response codes per RFC 2449, 2595, 3206) over tokio and
//! rustls.
//!
//! `async-pop` was evaluated and not used: it has no STLS, its rustls support is the
//! unmaintained rustls 0.21 (no platform verifier, not the TLS stack of the other protocol
//! crates), it owns the stream so inactivity timeouts and keepalive cannot be applied, and it
//! flattens `-ERR` response codes, which the engine needs to tell a refused password from a
//! busy mailbox. POP3 is a small line protocol; the whole client is a few hundred lines.

mod error;
mod session;
#[cfg(test)]
mod tests;
mod tls;
mod unstuff;

pub use error::{PopError, Result};
pub use session::{
    Capabilities, Credentials, DEFAULT_INACTIVITY_TIMEOUT, MAX_MESSAGE, PopSession, Security, Sink,
    Stat,
};
