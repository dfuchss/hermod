//! An in-memory POP3 server for tests (feature `fake`), reached through
//! [`crate::fake::FakeConnector::connect_pop`] as [`crate::fake::FakeServer::pop`].
//!
//! It behaves like RFC 1939 asks: a session numbers the maildrop as it was at login, `DELE`
//! only marks, and only `QUIT` deletes the marked messages; a session dropped without `QUIT`
//! deletes nothing. Tests can deliver and remove mail between sessions, check a password
//! through a [`PasswordSource`] (as the real connector does), report the mailbox in use, drop
//! `UIDL` support, refuse to send one message, break the connection at one, and stall a
//! session at a chosen command to simulate a crash there.
#![allow(
    clippy::unused_async_trait_impl,
    reason = "the fake answers from memory, but implements the async session trait"
)]

use crate::config::AccountConfig;
use crate::connector::{PasswordSource, PopMaildrop, judge_pop_login, password_of};
use crate::error::Error;
use hermod_pop::PopError;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::Notify;

/// Where a session stops answering, for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stall {
    /// At `RETR` of this message number.
    Retr(u32),
    /// At `QUIT`, after the `DELE`s.
    Quit,
}

/// A mutable in-memory POP3 server; clones share the same state.
#[derive(Clone, Default)]
pub struct FakePopServer {
    state: Arc<Mutex<PopState>>,
    stalled: Arc<Notify>,
}

#[derive(Default)]
struct PopState {
    /// Unique id and bytes of each message, in maildrop order.
    maildrop: Vec<(String, Vec<u8>)>,
    delivered: u32,
    without_uidl: bool,
    offline: bool,
    in_use: bool,
    password: Option<(String, Arc<dyn PasswordSource>)>,
    logins: usize,
    retrieved: usize,
    stall: Option<Stall>,
    refused: Option<String>,
    /// The connection breaks at `RETR` of this message number, once.
    broken_at: Option<u32>,
    /// What `LIST` says for a message instead of its real size.
    declared: HashMap<String, u64>,
    /// `RETR` of these messages runs over the size limit (the listed size was too small).
    oversized: HashSet<String>,
    /// Whether `TOP` is answered (it is optional, RFC 1939).
    top: Top,
    /// `TOP`s answered.
    tops: usize,
    /// Streamed `RETR`s answered (to the end or not), and the largest piece one sent.
    streamed: usize,
    largest_piece: usize,
    /// Pause after each piece of a streamed `RETR`.
    piece_delay: std::time::Duration,
}

/// Whether the maildrop answers `TOP`.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Top {
    #[default]
    Answered,
    Refused,
}

/// The size of the pieces a streamed `RETR` sends.
const PIECE: usize = 64 * 1024;

impl FakePopServer {
    /// Adds a message at the end of the maildrop; returns its unique id.
    pub fn deliver(&self, raw: &[u8]) -> String {
        let mut state = self.state();
        state.delivered += 1;
        let uidl = format!("uidl-{}", state.delivered);
        state.maildrop.push((uidl.clone(), raw.to_vec()));
        uidl
    }

    /// Adds a message under a unique id the test chooses, e.g. one the server used before.
    pub fn deliver_as(&self, uidl: &str, raw: &[u8]) {
        self.state().maildrop.push((uidl.to_owned(), raw.to_vec()));
    }

    /// Removes a message as another client (or the provider) would.
    pub fn remove(&self, uidl: &str) {
        let mut state = self.state();
        state.maildrop.retain(|(id, _)| id != uidl);
        state.declared.remove(uidl);
        state.oversized.remove(uidl);
    }

    /// The unique ids in the maildrop, in order.
    pub fn uidls(&self) -> Vec<String> {
        self.state()
            .maildrop
            .iter()
            .map(|(uidl, _)| uidl.clone())
            .collect()
    }

    /// Answers `UIDL` with `-ERR`, like a server without the command.
    pub fn drop_uidl_support(&self) {
        self.state().without_uidl = true;
    }

    /// Unreachable: connecting fails like a network error.
    pub fn set_offline(&self, offline: bool) {
        self.state().offline = offline;
    }

    /// Refuses logins with `-ERR [IN-USE]` (another session holds the lock).
    pub fn set_in_use(&self, in_use: bool) {
        self.state().in_use = in_use;
    }

    /// Accepts only `password`, asked from `source` like the real connector does; a refused
    /// one is reported to `source`.
    pub fn require_password(&self, password: &str, source: Arc<dyn PasswordSource>) {
        self.state().password = Some((password.to_owned(), source));
    }

    /// How many logins were tried (with a password from the source).
    pub fn logins(&self) -> usize {
        self.state().logins
    }

    /// How many `RETR`s were answered.
    pub fn retrieved(&self) -> usize {
        self.state().retrieved
    }

    /// The next session stops answering at `stall`; see [`Self::wait_until_stalled`].
    pub fn stall_at(&self, stall: Stall) {
        self.state().stall = Some(stall);
    }

    /// Returns once a session stalled.
    pub async fn wait_until_stalled(&self) {
        self.stalled.notified().await;
    }

    /// Breaks the connection at `RETR` of this message number in the next session that gets
    /// there (a network failure midway).
    pub fn break_at_retr(&self, message: u32) {
        self.state().broken_at = Some(message);
    }

    /// `LIST` reports this size for the message, whatever its bytes are.
    pub fn declare_size(&self, uidl: &str, octets: u64) {
        self.state().declared.insert(uidl.to_owned(), octets);
    }

    /// `RETR` of this message runs over the size limit mid-response (the session is out of
    /// step afterwards), whatever `LIST` said.
    pub fn overrun_at_retr(&self, uidl: &str) {
        self.state().oversized.insert(uidl.to_owned());
    }

    /// Answers `TOP` with `-ERR`, like a server without the command.
    pub fn drop_top_support(&self) {
        self.state().top = Top::Refused;
    }

    /// How many `TOP`s were answered.
    pub fn tops(&self) -> usize {
        self.state().tops
    }

    /// How many streamed `RETR`s were answered, and the largest piece one of them sent.
    pub fn streamed(&self) -> (usize, usize) {
        let state = self.state();
        (state.streamed, state.largest_piece)
    }

    /// Pauses after each piece of a streamed `RETR` (to cancel one midway).
    pub fn set_piece_delay(&self, delay: std::time::Duration) {
        self.state().piece_delay = delay;
    }

    /// Answers `RETR` of this message with `-ERR`.
    pub fn refuse_to_send(&self, uidl: &str) {
        self.state().refused = Some(uidl.to_owned());
    }

    /// Logs in with `password` and out again, without asking or telling the password source.
    pub(crate) fn check_password(&self, password: &str) -> Result<(), PopError> {
        self.reach()?;
        let expected = self.state().password.clone();
        self.log_in(expected.is_none_or(|(expected, _)| expected == password))
            .map(drop)
    }

    /// Fails like a network error while the server is offline.
    fn reach(&self) -> Result<(), PopError> {
        if self.state().offline {
            let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
            return Err(PopError::Io(refused));
        }
        Ok(())
    }

    /// The server's answer to a login whose password is right (`accepted`) or not.
    fn log_in(&self, accepted: bool) -> Result<FakePopSession, PopError> {
        let in_use = {
            let mut state = self.state();
            state.logins += 1;
            state.in_use
        };
        if !accepted {
            Err(PopError::AuthenticationFailed(
                "[AUTH] wrong password".to_owned(),
            ))
        } else if in_use {
            Err(PopError::MailboxInUse("[IN-USE] locked".to_owned()))
        } else {
            Ok(self.session())
        }
    }

    /// A logged-in session, as the connector of `account` would open it.
    pub async fn connect(&self, account: &AccountConfig) -> Result<FakePopSession, Error> {
        self.reach()?;
        let password = self.state().password.clone();
        match password {
            None => Ok(self.log_in(true)?),
            Some((expected, source)) => {
                let typed = password_of(&source, account).await?;
                let login = self.log_in(typed == expected);
                judge_pop_login(source.as_ref(), account, &typed, login)
            }
        }
    }

    fn session(&self) -> FakePopSession {
        let listing = self
            .state()
            .maildrop
            .iter()
            .zip(1..)
            .map(|((uidl, _), number)| (number, uidl.clone()))
            .collect();
        FakePopSession {
            server: self.clone(),
            listing,
            marked: BTreeSet::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, PopState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops for good if the session is to stall at `here`.
    async fn stall_if(&self, here: Stall) {
        let stall = {
            let mut state = self.state();
            let stall = state.stall == Some(here);
            if stall {
                state.stall = None;
            }
            stall
        };
        if stall {
            self.stalled.notify_one();
            std::future::pending::<()>().await;
        }
    }
}

/// One session on a [`FakePopServer`].
pub struct FakePopSession {
    server: FakePopServer,
    /// Number and unique id of each message at login.
    listing: Vec<(u32, String)>,
    /// Marked by `DELE`.
    marked: BTreeSet<u32>,
}

impl FakePopSession {
    fn uidl_of(&self, number: u32) -> Result<String, PopError> {
        self.listing
            .iter()
            .find(|(listed, _)| *listed == number)
            .map(|(_, uidl)| uidl.clone())
            .ok_or_else(|| PopError::Refused {
                command: "RETR",
                reason: "no such message".to_owned(),
            })
    }
}

impl PopMaildrop for FakePopSession {
    async fn uidl(&mut self) -> Result<Vec<(u32, String)>, PopError> {
        if self.server.state().without_uidl {
            return Err(PopError::Refused {
                command: "UIDL",
                reason: "unknown command".to_owned(),
            });
        }
        Ok(self.listing.clone())
    }

    async fn list(&mut self) -> Result<Vec<(u32, u64)>, PopError> {
        let state = self.server.state();
        let size = |uidl: &str| {
            state.declared.get(uidl).copied().unwrap_or_else(|| {
                state
                    .maildrop
                    .iter()
                    .find(|(id, _)| id == uidl)
                    .map_or(0, |(_, raw)| raw.len() as u64)
            })
        };
        Ok(self
            .listing
            .iter()
            .map(|(number, uidl)| (*number, size(uidl)))
            .collect())
    }

    async fn retr(&mut self, message: u32) -> Result<Vec<u8>, PopError> {
        self.server.stall_if(Stall::Retr(message)).await;
        let uidl = self.uidl_of(message)?;
        let mut state = self.server.state();
        if state.broken_at.take_if(|at| *at == message).is_some() {
            return Err(PopError::ConnectionClosed);
        }
        if state.oversized.contains(&uidl) {
            return Err(PopError::ResponseTooLarge);
        }
        if state.refused.as_ref() == Some(&uidl) {
            return Err(PopError::Refused {
                command: "RETR",
                reason: "cannot read this message".to_owned(),
            });
        }
        let raw = state
            .maildrop
            .iter()
            .find(|(id, _)| *id == uidl)
            .map(|(_, raw)| raw.clone())
            .ok_or(PopError::ConnectionClosed)?;
        state.retrieved += 1;
        Ok(raw)
    }

    async fn retr_into(
        &mut self,
        message: u32,
        limit: u64,
        sink: &mut hermod_pop::Sink<'_>,
    ) -> Result<u64, PopError> {
        let raw = self.retr(message).await?;
        let delay = {
            let mut state = self.server.state();
            state.streamed += 1;
            state.largest_piece = state.largest_piece.max(PIECE.min(raw.len()));
            state.piece_delay
        };
        let mut written = 0_u64;
        for piece in raw.chunks(PIECE) {
            written += piece.len() as u64;
            if written > limit {
                return Err(PopError::ResponseTooLarge);
            }
            sink(piece)?;
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
        Ok(written)
    }

    async fn top_header(&mut self, message: u32) -> Result<Vec<u8>, PopError> {
        let uidl = self.uidl_of(message)?;
        let mut state = self.server.state();
        if state.top == Top::Refused {
            return Err(PopError::Refused {
                command: "TOP",
                reason: "unknown command".to_owned(),
            });
        }
        state.tops += 1;
        let raw = state
            .maildrop
            .iter()
            .find(|(id, _)| *id == uidl)
            .map(|(_, raw)| raw.clone())
            .ok_or(PopError::ConnectionClosed)?;
        let end = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map_or(raw.len(), |at| at + 4);
        Ok(raw[..end].to_vec())
    }

    async fn dele(&mut self, message: u32) -> Result<(), PopError> {
        self.uidl_of(message)?;
        self.marked.insert(message);
        Ok(())
    }

    async fn quit(self) -> Result<(), PopError> {
        self.server.stall_if(Stall::Quit).await;
        let doomed: Vec<String> = self
            .marked
            .iter()
            .filter_map(|number| self.uidl_of(*number).ok())
            .collect();
        self.server
            .state()
            .maildrop
            .retain(|(uidl, _)| !doomed.contains(uidl));
        Ok(())
    }
}
