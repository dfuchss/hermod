//! An in-memory IMAP server for tests of the engine and its users (feature `fake`).
//!
//! [`FakeServer`] holds mailboxes that tests change between syncs; [`FakeConnector`] hands
//! out [`FakeSession`]s on it. The sessions answer like a server with the given capabilities:
//! QRESYNC reports changes and vanished UIDs on EXAMINE, CONDSTORE filters flag fetches by
//! modseq, a plain server only lists UIDs and flags. IDLE wakes up on every change. Changes
//! follow the capabilities too: UID MOVE needs `MOVE`, UID EXPUNGE and the new UIDs of COPY
//! and APPEND need `UIDPLUS`, `UNCHANGEDSINCE` fails on messages changed after it, STOREs
//! can be refused. Downloads can break off (or hang, for a crash) after some messages. SMTP
//! submissions are recorded; the server can go offline (connecting and sending fail).
//! A POP3 maildrop ([`FakeServer::pop`], see [`FakePopServer`]) serves POP3 accounts.
//! DAV accounts get the real `CardDAV` and `CalDAV` backends, allowed to use plain HTTP to this
//! machine, for a [`FakeDavServer`] the test starts; their password comes from
//! [`FakeServer::set_dav_passwords`], else from the keyring.
#![allow(
    clippy::unused_async_trait_impl,
    reason = "the fake answers from memory, but implements the async session trait"
)]

use crate::config::{AccountConfig, DavAccountConfig};
use crate::connector::{
    CheckedLogin, Connector, PasswordSource, checked_dav_backend, incoming_failure,
};
use crate::error::Error;
pub use crate::fake_pop::{FakePopServer, FakePopSession, Stall};
use crate::operations::OutgoingMail;
pub use hermod_dav::fake::FakeDavServer;
use hermod_dav::{CalDavBackend, CardDavBackend, Transport};
use hermod_imap::{
    ChangeDetection, FlagAction, FlagFetch, Flags, IdleOutcome, ImapError, ImapSession,
    KnownMailboxState, MailboxInfo, MailboxStatus, MessageFlags, MessageSize, ModSeq, RawMessage,
    SearchKey, ServerCapabilities, SpecialUse, StoreOutcome, Uid, UidSet, UidValidity,
};
use hermod_protocol::{LoginFailure, LoginServer, unix_now};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;

/// Capabilities of a server with QRESYNC.
pub const QRESYNC: &[&str] = &["IMAP4rev1", "IDLE", "ENABLE", "CONDSTORE", "QRESYNC"];
/// Capabilities of a server with CONDSTORE but no QRESYNC.
pub const CONDSTORE: &[&str] = &["IMAP4rev1", "IDLE", "CONDSTORE"];
/// Capabilities of a server with neither.
pub const PLAIN: &[&str] = &["IMAP4rev1", "IDLE"];
/// A CONDSTORE server with MOVE and UIDPLUS.
pub const CONDSTORE_MOVE_UIDPLUS: &[&str] = &["IMAP4rev1", "IDLE", "CONDSTORE", "MOVE", "UIDPLUS"];
/// A plain server with UIDPLUS but no MOVE.
pub const PLAIN_UIDPLUS: &[&str] = &["IMAP4rev1", "IDLE", "UIDPLUS"];

/// A mutable in-memory IMAP server; clones share the same state.
#[derive(Clone)]
pub struct FakeServer {
    state: Arc<Mutex<ServerState>>,
    changes: Arc<Notify>,
    /// Woken when a download hangs ([`FakeServer::stall_after_downloads`]).
    stalled: Arc<Notify>,
    pop: FakePopServer,
    dav_passwords: Arc<Mutex<Option<Arc<dyn PasswordSource>>>>,
}

struct ServerState {
    capabilities: ServerCapabilities,
    mailboxes: BTreeMap<String, FakeMailbox>,
    downloaded_messages: usize,
    /// The UIDs of each `UID FETCH` of full messages, in order.
    raw_fetches: Vec<Vec<Uid>>,
    /// Each partial fetch (`BODY.PEEK[]<offset.length>`): UID, offset and bytes sent.
    partial_fetches: Vec<(Uid, u32, usize)>,
    /// Partial fetches send the whole message (a server that ignores the range).
    whole_partials: bool,
    /// How long each `UID FETCH` of full messages takes (a slow server).
    fetch_delay: Duration,
    /// The `RFC822.SIZE` reported for every message instead of its own (a server that lies).
    reported_size: Option<u32>,
    /// The `RFC822.SIZE` reported for single messages by UID (over [`Self::reported_size`]).
    reported_sizes: HashMap<Uid, u32>,
    /// The UIDs of each `UID FETCH` of headers, in order.
    header_fetches: Vec<Vec<Uid>>,
    full_flag_listings: usize,
    /// The keys of each `UID SEARCH` (other than for a Message-ID), in order.
    searches: Vec<Vec<SearchKey>>,
    store_commands: usize,
    /// UID MOVE and UID COPY commands.
    transfer_commands: usize,
    expunge_commands: usize,
    reachable: Reachable,
    reject_mail: bool,
    /// Mail to this recipient is put off ([`FakeServer::defer_mail_to`]).
    deferred_recipient: Option<String>,
    /// What happens after the next message is taken.
    next_mail: NextMail,
    refuse_flag_changes: bool,
    /// The command after which the connection breaks once.
    break_after: Option<BreakAfter>,
    /// A message delivered into the target of the next COPY just before it is copied: the
    /// mailbox's name, the bytes and the INTERNALDATE.
    before_next_copy: Option<(String, Vec<u8>, Option<i64>)>,
    /// A message delivered just before the next flag fetch: the mailbox's name and the bytes.
    before_next_flag_fetch: Option<(String, Vec<u8>)>,
    /// How many more full messages are sent before downloads break off, and how.
    download_cut: Option<(usize, DownloadCut)>,
    /// What SELECT reports as PERMANENTFLAGS; None sends none (all flags are kept).
    permanent_flags: Option<Flags>,
    sent_mail: Vec<OutgoingMail>,
    /// The only password a login check ([`Connector::check_login`]) of the IMAP side takes;
    /// None: any.
    imap_password: Option<String>,
    /// The same for the SMTP side.
    smtp_password: Option<String>,
    /// The servers login checks asked, in order.
    checked_logins: Vec<LoginServer>,
    /// Raised by [`FakeServer::drop_connections`]: sessions opened before are dead.
    connection_epoch: u64,
    /// Set by [`FakeServer::silence_connections`]: sessions of this epoch get no answer.
    silent_epoch: Option<u64>,
}

/// What the SMTP side of [`FakeServer`] does after it took the next message.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NextMail {
    /// Says it took it.
    Answered,
    /// The connection breaks before the client hears so.
    Interrupted,
    /// Never answers.
    Stalled,
}

/// Where [`FakeServer`] breaks the connection once.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BreakAfter {
    /// Right after a COPY succeeded: the server goes offline.
    Copy,
    /// A COPY is done, but its answer is lost: the connection breaks.
    CopyAnswer,
    /// The connection breaks before the next COPY reaches the server: nothing is copied.
    BeforeCopy,
    /// As [`BreakAfter::BeforeCopy`], and the server goes offline.
    BeforeCopyOffline,
    /// An APPEND is stored, but its answer is lost: the connection breaks.
    Append,
    /// The connection breaks before the next APPEND reaches the server, which goes offline:
    /// nothing is stored.
    BeforeAppendOffline,
}

/// How downloads end after [`ServerState::download_cut`] messages.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DownloadCut {
    /// The connection breaks.
    Break,
    /// The server never answers again on that connection (a crash of the client meanwhile).
    Stall,
}

/// Which side of the server answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reachable {
    Both,
    SmtpOnly,
    Neither,
}

impl ServerState {
    fn imap_reachable(&self) -> bool {
        self.reachable == Reachable::Both
    }
}

struct FakeMailbox {
    uid_validity: u32,
    uid_next: u32,
    highest_modseq: u64,
    messages: BTreeMap<Uid, FakeMessage>,
    /// Expunged UIDs with the modseq of the expunge, for QRESYNC's VANISHED.
    expunged: Vec<(Uid, u64)>,
    special_use: Option<SpecialUse>,
}

struct FakeMessage {
    flags: Flags,
    modseq: u64,
    raw: Vec<u8>,
    /// INTERNALDATE (Unix seconds): when the server received it; COPY and MOVE keep it.
    received: i64,
}

impl FakeMailbox {
    fn new(uid_validity: u32) -> Self {
        Self {
            uid_validity,
            uid_next: 1,
            highest_modseq: 1,
            messages: BTreeMap::new(),
            expunged: Vec::new(),
            special_use: None,
        }
    }

    fn next_modseq(&mut self) -> u64 {
        self.highest_modseq += 1;
        self.highest_modseq
    }

    /// Stores a new message under the next UID, received at `received` (default: now, plus
    /// the UID in seconds so the arrival order is the UID order).
    fn add(&mut self, raw: Vec<u8>, flags: Flags, received: Option<i64>) -> Uid {
        let uid = Uid(self.uid_next);
        self.uid_next += 1;
        let modseq = self.next_modseq();
        let received = received.unwrap_or_else(|| unix_now() + i64::from(uid.0));
        self.messages.insert(
            uid,
            FakeMessage {
                flags,
                modseq,
                raw,
                received,
            },
        );
        uid
    }

    fn remove(&mut self, uid: Uid) -> Option<FakeMessage> {
        let modseq = self.next_modseq();
        let removed = self.messages.remove(&uid);
        if removed.is_some() {
            self.expunged.push((uid, modseq));
        }
        removed
    }
}

impl FakeServer {
    /// A server with the given capabilities and an empty INBOX.
    pub fn new(capabilities: &[&str]) -> Self {
        let server = Self {
            state: Arc::new(Mutex::new(ServerState {
                capabilities: ServerCapabilities::new(capabilities),
                mailboxes: BTreeMap::new(),
                downloaded_messages: 0,
                raw_fetches: Vec::new(),
                partial_fetches: Vec::new(),
                whole_partials: false,
                fetch_delay: Duration::ZERO,
                reported_size: None,
                reported_sizes: HashMap::new(),
                header_fetches: Vec::new(),
                full_flag_listings: 0,
                searches: Vec::new(),
                store_commands: 0,
                transfer_commands: 0,
                expunge_commands: 0,
                reachable: Reachable::Both,
                reject_mail: false,
                deferred_recipient: None,
                next_mail: NextMail::Answered,
                refuse_flag_changes: false,
                break_after: None,
                before_next_copy: None,
                before_next_flag_fetch: None,
                download_cut: None,
                permanent_flags: None,
                sent_mail: Vec::new(),
                imap_password: None,
                smtp_password: None,
                checked_logins: Vec::new(),
                connection_epoch: 0,
                silent_epoch: None,
            })),
            changes: Arc::new(Notify::new()),
            stalled: Arc::new(Notify::new()),
            pop: FakePopServer::default(),
            dav_passwords: Arc::default(),
        };
        server.add_mailbox("INBOX");
        server
    }

    /// DAV accounts take their passwords from `source` (as the real connector does) instead
    /// of the keyring.
    pub fn set_dav_passwords(&self, source: Arc<dyn PasswordSource>) {
        *self
            .dav_passwords
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(source);
    }

    /// Where DAV accounts get their passwords: as set, else the keyring.
    fn dav_passwords(&self) -> Arc<dyn PasswordSource> {
        self.dav_passwords
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| Arc::new(KeyringPasswords))
    }

    /// The POP3 maildrop that POP3 accounts download from.
    pub fn pop(&self) -> FakePopServer {
        self.pop.clone()
    }

    pub fn add_mailbox(&self, name: &str) {
        self.state()
            .mailboxes
            .entry(name.to_owned())
            .or_insert_with(|| FakeMailbox::new(1));
    }

    /// Adds a mailbox that LIST announces with a special use, e.g. Trash.
    pub fn add_special_mailbox(&self, name: &str, special_use: SpecialUse) {
        self.add_mailbox(name);
        self.change(name, |mailbox| mailbox.special_use = Some(special_use));
    }

    /// Offline, connecting and sending fail; changes made meanwhile wait in the op queue.
    pub fn set_offline(&self, offline: bool) {
        self.state().reachable = if offline {
            Reachable::Neither
        } else {
            Reachable::Both
        };
    }

    /// Takes only the IMAP side offline (connecting fails, open sessions break); SMTP works.
    pub fn set_imap_offline(&self, offline: bool) {
        self.state().reachable = if offline {
            Reachable::SmtpOnly
        } else {
            Reachable::Both
        };
    }

    /// Lets the IMAP side take only `password` in a login check (the sessions of added
    /// accounts open without one).
    pub fn require_imap_password(&self, password: &str) {
        self.state().imap_password = Some(password.to_owned());
    }

    /// Lets the SMTP side take only `password` in a login check.
    pub fn require_smtp_password(&self, password: &str) {
        self.state().smtp_password = Some(password.to_owned());
    }

    /// The servers login checks asked so far, in order.
    pub fn checked_logins(&self) -> Vec<LoginServer> {
        self.state().checked_logins.clone()
    }

    /// Lets the SMTP side refuse every message for good (like a 5xx answer).
    pub fn reject_mail(&self, reject: bool) {
        self.state().reject_mail = reject;
    }

    /// Lets the SMTP side put off every message to `recipient` (like a 450 answer to its RCPT;
    /// None: takes them all again).
    pub fn defer_mail_to(&self, recipient: Option<&str>) {
        self.state().deferred_recipient = recipient.map(str::to_owned);
    }

    /// Takes the next message, then breaks the connection before the client hears that it did
    /// (a reset after the end of DATA, before the 250).
    pub fn interrupt_next_mail(&self) {
        self.state().next_mail = NextMail::Interrupted;
    }

    /// Takes the next message, then never answers (a half-open connection after the end of
    /// DATA): only the engine's limit for a send ends it.
    pub fn stall_next_mail(&self) {
        self.state().next_mail = NextMail::Stalled;
    }

    /// Announces PERMANENTFLAGS on SELECT, e.g. without `\\*` so keywords are not kept.
    pub fn set_permanent_flags(&self, flags: &[&str]) {
        self.state().permanent_flags = Some(flags.iter().copied().collect());
    }

    /// Stores the next APPEND but breaks the connection before the client hears it was done.
    pub fn break_after_next_append(&self) {
        self.state().break_after = Some(BreakAfter::Append);
    }

    /// Breaks the connection before the next APPEND reaches the server and goes offline, so
    /// nothing is stored and the retry waits for [`Self::set_offline`].
    pub fn drop_next_append_offline(&self) {
        self.state().break_after = Some(BreakAfter::BeforeAppendOffline);
    }

    /// Cuts every open IMAP connection (a network change, a laptop waking up): those sessions
    /// fail from now on, while new ones work.
    pub fn drop_connections(&self) {
        self.state().connection_epoch += 1;
    }

    /// Leaves every open IMAP connection half-open (the peer vanished without a word, as after
    /// a network change): a NOOP on them never gets an answer, other commands fail; new
    /// connections work.
    pub fn silence_connections(&self) {
        let mut state = self.state();
        state.silent_epoch = Some(state.connection_epoch);
        state.connection_epoch += 1;
    }

    /// Takes the server offline right after the next COPY, before the client can delete the
    /// original.
    pub fn break_after_next_copy(&self) {
        self.state().break_after = Some(BreakAfter::Copy);
    }

    /// Copies on the next COPY but breaks the connection before the client hears it was done.
    pub fn lose_next_copy_answer(&self) {
        self.state().break_after = Some(BreakAfter::CopyAnswer);
    }

    /// Delivers `raw` (received at `received`, None: now) into `mailbox` just before the
    /// next COPY copies: another client's mail that comes in between.
    pub fn deliver_before_next_copy(&self, mailbox: &str, raw: &[u8], received: Option<i64>) {
        self.state().before_next_copy = Some((mailbox.to_owned(), raw.to_vec(), received));
    }

    /// Delivers `raw` into `mailbox` just before the next fetch of flags: mail that arrives
    /// between a sync's EXAMINE and its FETCH.
    pub fn deliver_before_next_flag_fetch(&self, mailbox: &str, raw: &[u8]) {
        self.state().before_next_flag_fetch = Some((mailbox.to_owned(), raw.to_vec()));
    }

    /// Breaks the connection before the next COPY reaches the server, so nothing is copied.
    pub fn drop_next_copy(&self) {
        self.state().break_after = Some(BreakAfter::BeforeCopy);
    }

    /// Breaks the connection before the next COPY reaches the server and goes offline, so
    /// nothing is copied and the retry waits for [`Self::set_offline`].
    pub fn drop_next_copy_offline(&self) {
        self.state().break_after = Some(BreakAfter::BeforeCopyOffline);
    }

    /// Sends `messages` more full messages (a fetch asking for more gets only those), then the
    /// connection breaks at the next download, once.
    pub fn break_after_downloads(&self, messages: usize) {
        self.state().download_cut = Some((messages, DownloadCut::Break));
    }

    /// Like [`Self::break_after_downloads`], but the next download never gets an answer: the
    /// client's process may die there ([`Self::wait_until_stalled`]).
    pub fn stall_after_downloads(&self, messages: usize) {
        self.state().download_cut = Some((messages, DownloadCut::Stall));
    }

    /// Returns once a download hangs.
    pub async fn wait_until_stalled(&self) {
        self.stalled.notified().await;
    }

    /// Lets every STORE fail with `NO`, as for a read-only mailbox.
    pub fn refuse_flag_changes(&self, refuse: bool) {
        self.state().refuse_flag_changes = refuse;
    }

    /// The messages submitted by SMTP so far.
    pub fn sent_mail(&self) -> Vec<OutgoingMail> {
        self.state().sent_mail.clone()
    }

    /// How many STORE commands sessions sent.
    pub fn store_commands(&self) -> usize {
        self.state().store_commands
    }

    /// How many UID MOVE and UID COPY commands sessions sent.
    pub fn transfer_commands(&self) -> usize {
        self.state().transfer_commands
    }

    /// How many UID EXPUNGE commands sessions sent.
    pub fn expunge_commands(&self) -> usize {
        self.state().expunge_commands
    }

    /// The UIDs in a mailbox, ascending.
    pub fn uids(&self, mailbox: &str) -> Vec<Uid> {
        self.change(mailbox, |mailbox| {
            mailbox.messages.keys().copied().collect()
        })
    }

    /// The flags of a message, None if there is no such message.
    pub fn flags(&self, mailbox: &str, uid: Uid) -> Option<Vec<String>> {
        self.change(mailbox, |mailbox| {
            mailbox
                .messages
                .get(&uid)
                .map(|message| message.flags.iter().map(str::to_owned).collect())
        })
    }

    /// The raw bytes of a message, None if there is no such message.
    pub fn raw(&self, mailbox: &str, uid: Uid) -> Option<Vec<u8>> {
        self.change(mailbox, |mailbox| {
            mailbox
                .messages
                .get(&uid)
                .map(|message| message.raw.clone())
        })
    }

    /// When a message arrived (its INTERNALDATE), None if there is no such message.
    pub fn received(&self, mailbox: &str, uid: Uid) -> Option<i64> {
        self.change(mailbox, |mailbox| {
            mailbox.messages.get(&uid).map(|message| message.received)
        })
    }

    /// The names of the mailboxes, sorted.
    pub fn mailbox_names(&self) -> Vec<String> {
        self.state().mailboxes.keys().cloned().collect()
    }

    /// Deletes the mailbox with all its messages, as `DELETE` on a real server.
    pub fn delete_mailbox(&self, name: &str) {
        self.state().mailboxes.remove(name);
        self.changes.notify_one();
    }

    /// Appends a message and returns its UID.
    pub fn deliver(&self, mailbox: &str, raw: &[u8]) -> Uid {
        self.deliver_received(mailbox, raw, None)
    }

    /// Appends a message received at `received` (Unix seconds; None: now) and returns its UID.
    pub fn deliver_received(&self, mailbox: &str, raw: &[u8], received: Option<i64>) -> Uid {
        let uid = self.change(mailbox, |mailbox| {
            mailbox.add(raw.to_vec(), Flags::default(), received)
        });
        self.changes.notify_one();
        uid
    }

    /// Puts other bytes under a stored message's UID, as a lying server would (its UID, flags
    /// and modseq stay).
    pub fn replace_raw(&self, mailbox: &str, uid: Uid, raw: &[u8]) {
        self.change(mailbox, |mailbox| {
            if let Some(message) = mailbox.messages.get_mut(&uid) {
                message.raw = raw.to_vec();
            }
        });
    }

    /// Moves a message to another mailbox as another client would; returns its new UID.
    pub fn move_message(&self, from: &str, uid: Uid, to: &str) -> Option<Uid> {
        let moved = self.change(from, |mailbox| mailbox.remove(uid))?;
        let new_uid = self.change(to, |mailbox| {
            mailbox.add(moved.raw, moved.flags, Some(moved.received))
        });
        self.changes.notify_one();
        Some(new_uid)
    }

    pub fn set_flags(&self, mailbox: &str, uid: Uid, flags: &[&str]) {
        self.change(mailbox, |mailbox| {
            let modseq = mailbox.next_modseq();
            if let Some(message) = mailbox.messages.get_mut(&uid) {
                message.flags = flags.iter().copied().collect();
                message.modseq = modseq;
            }
        });
        self.changes.notify_one();
    }

    pub fn expunge(&self, mailbox: &str, uid: Uid) {
        self.change(mailbox, |mailbox| mailbox.remove(uid));
        self.changes.notify_one();
    }

    /// Changes UIDVALIDITY and numbers the messages anew from UID 1, as after a server rebuild.
    pub fn renumber(&self, mailbox: &str, uid_validity: u32) {
        self.change(mailbox, |mailbox| {
            let messages = std::mem::take(&mut mailbox.messages);
            let modseq = mailbox.next_modseq();
            *mailbox = FakeMailbox::new(uid_validity);
            mailbox.highest_modseq = modseq;
            for (index, (_, mut message)) in (1..).zip(messages) {
                message.modseq = modseq;
                mailbox.messages.insert(Uid(index), message);
                mailbox.uid_next = index + 1;
            }
        });
    }

    /// How many full messages sessions have downloaded so far.
    pub fn downloaded_messages(&self) -> usize {
        self.state().downloaded_messages
    }

    /// The UIDs each download of full messages asked for, in order.
    pub fn raw_fetches(&self) -> Vec<Vec<Uid>> {
        self.state().raw_fetches.clone()
    }

    /// Each partial fetch so far: UID, offset and the bytes sent.
    pub fn partial_fetches(&self) -> Vec<(Uid, u32, usize)> {
        self.state().partial_fetches.clone()
    }

    /// Makes partial fetches send the whole message, as a server that ignores the range.
    pub fn ignore_partial_ranges(&self) {
        self.state().whole_partials = true;
    }

    /// Makes every download of full messages take `delay`, as a slow server or connection.
    /// Reports `size` as every message's `RFC822.SIZE` from now on (None: the real one).
    pub fn set_reported_size(&self, size: Option<u32>) {
        self.state().reported_size = size;
    }

    /// Reports `size` as the `RFC822.SIZE` of the messages with `uid` (in any mailbox).
    pub fn set_reported_size_of(&self, uid: Uid, size: u32) {
        self.state().reported_sizes.insert(uid, size);
    }

    /// The UIDs each fetch of headers only asked for, in order.
    pub fn header_fetches(&self) -> Vec<Vec<Uid>> {
        self.state().header_fetches.clone()
    }

    pub fn set_fetch_delay(&self, delay: Duration) {
        self.state().fetch_delay = delay;
    }

    /// The keys of every search on the server so far.
    pub fn searches(&self) -> Vec<Vec<SearchKey>> {
        self.state().searches.clone()
    }

    /// How many flag fetches asked for every message (no `CHANGEDSINCE`).
    pub fn full_flag_listings(&self) -> usize {
        self.state().full_flag_listings
    }

    pub fn session(&self) -> FakeSession {
        let (capabilities, epoch) = {
            let state = self.state();
            (state.capabilities.clone(), state.connection_epoch)
        };
        FakeSession {
            server: self.clone(),
            change_detection: capabilities.change_detection(),
            capabilities,
            selected: None,
            epoch,
        }
    }

    /// What the IMAP or SMTP side says to a login check with `password`.
    fn judge_login(&self, server: LoginServer, password: &str) -> Result<(), LoginFailure> {
        let state = self.state();
        let (reachable, expected) = match server {
            LoginServer::Incoming => (state.imap_reachable(), &state.imap_password),
            LoginServer::Sending => (state.reachable != Reachable::Neither, &state.smtp_password),
        };
        let failure = |refused, reason: &str| LoginFailure {
            server,
            refused,
            reason: reason.to_owned(),
        };
        if !reachable {
            return Err(failure(false, "network error: connection refused"));
        }
        if expected
            .as_deref()
            .is_some_and(|expected| expected != password)
        {
            return Err(failure(true, "login failed: wrong password"));
        }
        Ok(())
    }

    /// What the SMTP side does with `mail`: refuses it, or takes it (true if it then stalls).
    fn take_mail(&self, mail: &OutgoingMail) -> Result<bool, Error> {
        let mut state = self.state();
        let failure = |permanent| Error::Smtp {
            reason: "the fake server refused".to_owned(),
            permanent,
        };
        if state.reachable == Reachable::Neither {
            return Err(failure(false));
        }
        if state.reject_mail {
            return Err(failure(true));
        }
        if let Some(recipient) = &state.deferred_recipient
            && mail.recipients.contains(recipient)
        {
            return Err(Error::MailDeferred("450 domain not found".to_owned()));
        }
        state.sent_mail.push(mail.clone());
        match std::mem::replace(&mut state.next_mail, NextMail::Answered) {
            NextMail::Answered => Ok(false),
            NextMail::Interrupted => Err(Error::SendInterrupted(
                "the connection broke, so it may have been sent already".to_owned(),
            )),
            NextMail::Stalled => Ok(true),
        }
    }

    fn state(&self) -> MutexGuard<'_, ServerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `apply` on an existing mailbox; panics on unknown names (a broken test).
    fn change<Output>(
        &self,
        mailbox: &str,
        apply: impl FnOnce(&mut FakeMailbox) -> Output,
    ) -> Output {
        let mut state = self.state();
        let Some(mailbox) = state.mailboxes.get_mut(mailbox) else {
            panic!("the fake server has no mailbox {mailbox}");
        };
        apply(mailbox)
    }
}

/// Hands out sessions on a [`FakeServer`].
pub struct FakeConnector(pub FakeServer);

impl Connector for FakeConnector {
    type Session = FakeSession;
    type Pop = FakePopSession;
    type Contacts = CheckedLogin<CardDavBackend>;
    type Calendars = CheckedLogin<CalDavBackend>;

    async fn connect_contacts(&self, account: &DavAccountConfig) -> Result<Self::Contacts, Error> {
        checked_dav_backend(&self.0.dav_passwords(), account, Transport::PlainLoopback).await
    }

    async fn connect_calendars(
        &self,
        account: &DavAccountConfig,
    ) -> Result<Self::Calendars, Error> {
        checked_dav_backend(&self.0.dav_passwords(), account, Transport::PlainLoopback).await
    }

    async fn connect(&self, _account: &AccountConfig) -> Result<FakeSession, Error> {
        if !self.0.state().imap_reachable() {
            return Err(Error::Imap(ImapError::ConnectionClosed));
        }
        Ok(self.0.session())
    }

    async fn connect_pop(&self, account: &AccountConfig) -> Result<FakePopSession, Error> {
        self.0.pop.connect(account).await
    }

    async fn check_login(
        &self,
        account: &AccountConfig,
        server: LoginServer,
        password: &str,
    ) -> Result<(), LoginFailure> {
        if server == LoginServer::Sending && account.smtp.is_none() {
            return Ok(());
        }
        self.0.state().checked_logins.push(server);
        if server == LoginServer::Incoming && account.pop3().is_some() {
            let login = self.0.pop.check_password(password);
            return login.map_err(|error| incoming_failure(&error.into()));
        }
        self.0.judge_login(server, password)
    }

    async fn send_mail(&self, _account: &AccountConfig, mail: &OutgoingMail) -> Result<(), Error> {
        let taken = self.0.take_mail(mail);
        if matches!(taken, Ok(true)) {
            return crate::connector::within_send_limit(mail, std::future::pending()).await;
        }
        taken.map(drop)
    }
}

/// Passwords from the keyring (the tests' mock store); a missing one fails.
struct KeyringPasswords;

impl PasswordSource for KeyringPasswords {
    fn password(&self, account: &hermod_core::AccountId) -> Result<String, Error> {
        crate::secrets::load_password(account)?.ok_or_else(|| Error::Password {
            account: account.to_string(),
            reason: "the keyring has none".to_owned(),
        })
    }

    fn rejected(&self, _account: &hermod_core::AccountId, _password: &str) {}
}

/// One connection to a [`FakeServer`].
pub struct FakeSession {
    server: FakeServer,
    capabilities: ServerCapabilities,
    change_detection: ChangeDetection,
    selected: Option<String>,
    /// [`ServerState::connection_epoch`] when it connected.
    epoch: u64,
}

impl FakeSession {
    /// Runs `read` on the selected mailbox.
    fn selected<Output>(
        &self,
        read: impl FnOnce(&FakeMailbox) -> Output,
    ) -> Result<Output, ImapError> {
        let state = self.server.state();
        let mailbox = self
            .selected
            .as_ref()
            .and_then(|name| state.mailboxes.get(name))
            .ok_or_else(|| command_failed("FETCH", "no mailbox selected"))?;
        Ok(read(mailbox))
    }

    /// How many full messages a download may still send (None: all it asks for); with none
    /// left it breaks the connection or hangs, once ([`FakeServer::break_after_downloads`]).
    async fn download_allowance(&self) -> Result<Option<usize>, ImapError> {
        let cut = {
            let mut state = self.server.state();
            match state.download_cut {
                Some((0, how)) => {
                    state.download_cut = None;
                    if how == DownloadCut::Break {
                        state.connection_epoch += 1;
                    }
                    Some(how)
                }
                Some((left, _)) => return Ok(Some(left)),
                None => return Ok(None),
            }
        };
        if cut == Some(DownloadCut::Stall) {
            self.server.stalled.notify_one();
            std::future::pending::<()>().await;
        }
        Err(ImapError::ConnectionClosed)
    }

    /// An open connection breaks when the server goes offline or drops it.
    fn check_online(&self) -> Result<(), ImapError> {
        let state = self.server.state();
        if !state.imap_reachable() || state.connection_epoch != self.epoch {
            return Err(ImapError::ConnectionClosed);
        }
        Ok(())
    }

    /// Runs `change` on the selected mailbox and wakes IDLE.
    fn change_selected<Output>(
        &self,
        command: &str,
        change: impl FnOnce(&mut FakeMailbox) -> Result<Output, ImapError>,
    ) -> Result<Output, ImapError> {
        let mut state = self.server.state();
        let mailbox = self
            .selected
            .as_ref()
            .and_then(|name| state.mailboxes.get_mut(name))
            .ok_or_else(|| command_failed(command, "no mailbox selected"))?;
        let output = change(mailbox)?;
        drop(state);
        self.server.changes.notify_one();
        Ok(output)
    }

    /// Adds a message to `target` (COPY, MOVE, APPEND); its UID with UIDPLUS.
    fn add_to(
        &self,
        target: &str,
        raw: Vec<u8>,
        flags: Flags,
        received: Option<i64>,
    ) -> Result<Option<Uid>, ImapError> {
        let mut state = self.server.state();
        let mailbox = state
            .mailboxes
            .get_mut(target)
            .ok_or_else(|| command_failed("COPY", "[TRYCREATE] no such mailbox"))?;
        let uid = mailbox.add(raw, flags, received);
        drop(state);
        self.server.changes.notify_one();
        Ok(self.capabilities.supports_uidplus().then_some(uid))
    }

    /// APPEND: stores the message (received at `received`, else now), then breaks the
    /// connection if told to ([`FakeServer::break_after_next_append`]).
    fn append_at(
        &self,
        mailbox: &str,
        flags: &[String],
        received: Option<i64>,
        message: &[u8],
    ) -> Result<Option<Uid>, ImapError> {
        self.check_online()?;
        {
            let mut state = self.server.state();
            if state
                .break_after
                .take_if(|after| *after == BreakAfter::BeforeAppendOffline)
                .is_some()
            {
                state.reachable = Reachable::Neither;
                state.connection_epoch += 1;
                return Err(ImapError::ConnectionClosed);
            }
        }
        let uid = self.add_to(
            mailbox,
            message.to_vec(),
            flags.iter().map(String::as_str).collect(),
            received,
        )?;
        let mut state = self.server.state();
        if state
            .break_after
            .take_if(|after| *after == BreakAfter::Append)
            .is_some()
        {
            state.connection_epoch += 1;
            return Err(ImapError::ConnectionClosed);
        }
        Ok(uid)
    }

    fn uses_modseq(&self) -> bool {
        self.change_detection != ChangeDetection::UidAndFlagDiff
    }

    fn message_flags(&self, uid: Uid, message: &FakeMessage) -> MessageFlags {
        MessageFlags {
            uid,
            flags: message.flags.clone(),
            modseq: self.uses_modseq().then_some(ModSeq(message.modseq)),
        }
    }

    fn status(&self, mailbox: &FakeMailbox, known: Option<KnownMailboxState>) -> MailboxStatus {
        let mut status = MailboxStatus {
            uid_validity: Some(UidValidity(mailbox.uid_validity)),
            uid_next: Some(Uid(mailbox.uid_next)),
            highest_modseq: self.uses_modseq().then_some(ModSeq(mailbox.highest_modseq)),
            message_count: u32::try_from(mailbox.messages.len()).unwrap_or(u32::MAX),
            ..MailboxStatus::default()
        };
        let resync = known.filter(|known| {
            self.change_detection == ChangeDetection::QuickResync
                && known.uid_validity.0 == mailbox.uid_validity
        });
        if let Some(known) = resync {
            status.vanished = vanished_since(mailbox, known.highest_modseq);
            status.changed = mailbox
                .messages
                .iter()
                .filter(|(_, message)| message.modseq > known.highest_modseq.0)
                .map(|(uid, message)| self.message_flags(*uid, message))
                .collect();
        }
        status
    }
}

impl ImapSession for FakeSession {
    fn capabilities(&self) -> &ServerCapabilities {
        &self.capabilities
    }

    fn change_detection(&self) -> ChangeDetection {
        self.change_detection
    }

    async fn list_mailboxes(&mut self) -> Result<Vec<MailboxInfo>, ImapError> {
        self.check_online()?;
        let state = self.server.state();
        Ok(state
            .mailboxes
            .iter()
            .map(|(name, mailbox)| MailboxInfo {
                display_name: name.clone(),
                name: name.clone(),
                delimiter: Some("/".to_owned()),
                selectable: true,
                special_use: mailbox.special_use,
            })
            .collect())
    }

    async fn examine(
        &mut self,
        mailbox: &str,
        known_state: Option<KnownMailboxState>,
    ) -> Result<MailboxStatus, ImapError> {
        let state = self.server.state();
        let fake_mailbox = state
            .mailboxes
            .get(mailbox)
            .ok_or_else(|| command_failed("EXAMINE", "no such mailbox"))?;
        let status = self.status(fake_mailbox, known_state);
        drop(state);
        self.selected = Some(mailbox.to_owned());
        Ok(status)
    }

    async fn fetch_flags(
        &mut self,
        uids: &UidSet,
        changed_since: Option<ModSeq>,
    ) -> Result<FlagFetch, ImapError> {
        let delivery = self.server.state().before_next_flag_fetch.take();
        if let Some((mailbox, raw)) = delivery {
            self.server.deliver(&mailbox, &raw);
        }
        let since = changed_since.filter(|_| self.uses_modseq());
        if since.is_none() {
            self.server.state().full_flag_listings += 1;
        }
        let with_vanished = self.change_detection == ChangeDetection::QuickResync;
        self.selected(|mailbox| FlagFetch {
            messages: mailbox
                .messages
                .iter()
                .filter(|(uid, message)| {
                    uids.contains(**uid) && since.is_none_or(|since| message.modseq > since.0)
                })
                .map(|(uid, message)| self.message_flags(*uid, message))
                .collect(),
            vanished: match since {
                Some(since) if with_vanished => vanished_since(mailbox, since),
                _ => Vec::new(),
            },
        })
    }

    async fn fetch_sizes(&mut self, uids: &UidSet) -> Result<Vec<MessageSize>, ImapError> {
        let (reported, reported_sizes) = {
            let state = self.server.state();
            (state.reported_size, state.reported_sizes.clone())
        };
        self.selected(|mailbox| {
            mailbox
                .messages
                .iter()
                .filter(|(uid, _)| uids.contains(**uid))
                .map(|(uid, message)| MessageSize {
                    uid: *uid,
                    internal_date: Some(message.received),
                    size: reported_sizes
                        .get(uid)
                        .copied()
                        .or(reported)
                        .unwrap_or_else(|| u32::try_from(message.raw.len()).unwrap_or(u32::MAX)),
                })
                .collect()
        })
    }

    async fn fetch_raw(
        &mut self,
        uids: &UidSet,
        max_bytes: usize,
    ) -> Result<Vec<RawMessage>, ImapError> {
        let delay = self.server.state().fetch_delay;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let allowed = self.download_allowance().await?;
        let mut messages = self.selected(|mailbox| {
            mailbox
                .messages
                .iter()
                .filter(|(uid, _)| uids.contains(**uid))
                .map(|(uid, message)| RawMessage {
                    uid: *uid,
                    internal_date: Some(message.received),
                    bytes: message.raw.clone(),
                })
                .collect::<Vec<_>>()
        })?;
        if let Some(allowed) = allowed {
            messages.truncate(allowed);
        }
        let mut kept = 0_usize;
        let messages: Vec<RawMessage> = messages
            .into_iter()
            .enumerate()
            .take_while(|(index, message)| {
                kept = kept.saturating_add(message.bytes.len());
                *index == 0 || kept <= max_bytes
            })
            .map(|(_, message)| message)
            .collect();
        let mut state = self.server.state();
        state.downloaded_messages += messages.len();
        if let Some((left, _)) = &mut state.download_cut {
            *left = left.saturating_sub(messages.len());
        }
        state
            .raw_fetches
            .push(messages.iter().map(|message| message.uid).collect());
        drop(state);
        Ok(messages)
    }

    async fn fetch_partial(
        &mut self,
        uid: Uid,
        offset: u32,
        length: u32,
    ) -> Result<Option<Vec<u8>>, ImapError> {
        let (delay, whole) = {
            let state = self.server.state();
            (state.fetch_delay, state.whole_partials)
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let piece = self.selected(|mailbox| {
            mailbox.messages.get(&uid).map(|message| {
                if whole {
                    return message.raw.clone();
                }
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(message.raw.len());
                let end = start
                    .saturating_add(usize::try_from(length).unwrap_or(usize::MAX))
                    .min(message.raw.len());
                message.raw[start..end].to_vec()
            })
        })?;
        if let Some(piece) = &piece {
            self.server
                .state()
                .partial_fetches
                .push((uid, offset, piece.len()));
        }
        Ok(piece)
    }

    async fn fetch_headers(&mut self, uids: &UidSet) -> Result<Vec<RawMessage>, ImapError> {
        let headers = self.selected(|mailbox| {
            mailbox
                .messages
                .iter()
                .filter(|(uid, _)| uids.contains(**uid))
                .map(|(uid, message)| {
                    let end = message
                        .raw
                        .windows(4)
                        .position(|window| window == b"\r\n\r\n")
                        .map_or(message.raw.len(), |at| at + 4);
                    RawMessage {
                        uid: *uid,
                        internal_date: Some(message.received),
                        bytes: message.raw[..end].to_vec(),
                    }
                })
                .collect::<Vec<_>>()
        })?;
        self.server
            .state()
            .header_fetches
            .push(headers.iter().map(|header| header.uid).collect());
        Ok(headers)
    }

    async fn select(&mut self, mailbox: &str) -> Result<MailboxStatus, ImapError> {
        self.check_online()?;
        let status = self.examine(mailbox, None).await?;
        Ok(MailboxStatus {
            permanent_flags: self.server.state().permanent_flags.clone(),
            ..status
        })
    }

    async fn store_flags(
        &mut self,
        uids: &UidSet,
        action: FlagAction,
        flags: &[String],
        unchanged_since: Option<ModSeq>,
    ) -> Result<StoreOutcome, ImapError> {
        self.check_online()?;
        {
            let mut state = self.server.state();
            state.store_commands += 1;
            if state.refuse_flag_changes {
                return Err(command_failed("STORE", "permission denied"));
            }
        }
        let uses_modseq = self.uses_modseq();
        self.change_selected("STORE", |mailbox| {
            let mut outcome = StoreOutcome::default();
            for (uid, message) in &mut mailbox.messages {
                if !uids.contains(*uid) {
                    continue;
                }
                if unchanged_since.is_some_and(|since| message.modseq > since.0) {
                    outcome.modified.push(*uid);
                    continue;
                }
                for flag in flags {
                    message.flags.set(flag, action == FlagAction::Add);
                }
                mailbox.highest_modseq += 1;
                message.modseq = mailbox.highest_modseq;
                outcome.updated.push(MessageFlags {
                    uid: *uid,
                    flags: message.flags.clone(),
                    modseq: uses_modseq.then_some(ModSeq(message.modseq)),
                });
            }
            Ok(outcome)
        })
    }

    async fn copy_messages(
        &mut self,
        uids: &UidSet,
        target: &str,
    ) -> Result<Vec<(Uid, Uid)>, ImapError> {
        {
            let mut state = self.server.state();
            if let Some(after) = state.break_after.take_if(|after| {
                matches!(
                    after,
                    BreakAfter::BeforeCopy | BreakAfter::BeforeCopyOffline
                )
            }) {
                if after == BreakAfter::BeforeCopyOffline {
                    state.reachable = Reachable::Neither;
                }
                state.connection_epoch += 1;
                return Err(ImapError::ConnectionClosed);
            }
            state.transfer_commands += 1;
        }
        let delivery = self.server.state().before_next_copy.take();
        if let Some((mailbox, raw, received)) = delivery {
            self.server.deliver_received(&mailbox, &raw, received);
        }
        let copies = self.change_selected("COPY", |mailbox| {
            Ok(mailbox
                .messages
                .iter()
                .filter(|(uid, _)| uids.contains(**uid))
                .map(|(uid, message)| {
                    let copy = (message.raw.clone(), message.flags.clone(), message.received);
                    (*uid, copy)
                })
                .collect::<Vec<_>>())
        })?;
        let mut mapping = Vec::new();
        for (uid, (raw, flags, received)) in copies {
            mapping.extend(
                self.add_to(target, raw, flags, Some(received))?
                    .map(|new| (uid, new)),
            );
        }
        let mut state = self.server.state();
        if state
            .break_after
            .take_if(|after| *after == BreakAfter::Copy)
            .is_some()
        {
            state.reachable = Reachable::Neither;
        }
        if state
            .break_after
            .take_if(|after| *after == BreakAfter::CopyAnswer)
            .is_some()
        {
            state.connection_epoch += 1;
            return Err(ImapError::ConnectionClosed);
        }
        Ok(mapping)
    }

    async fn move_messages(
        &mut self,
        uids: &UidSet,
        target: &str,
    ) -> Result<Vec<(Uid, Uid)>, ImapError> {
        if !self.capabilities.supports_move() {
            return Err(command_failed("MOVE", "unknown command"));
        }
        if !self.server.state().mailboxes.contains_key(target) {
            return Err(command_failed("MOVE", "[TRYCREATE] no such mailbox"));
        }
        self.server.state().transfer_commands += 1;
        let moved = self.change_selected("MOVE", |mailbox| {
            let chosen: Vec<Uid> = mailbox
                .messages
                .keys()
                .copied()
                .filter(|uid| uids.contains(*uid))
                .collect();
            Ok(chosen
                .into_iter()
                .filter_map(|uid| mailbox.remove(uid).map(|message| (uid, message)))
                .collect::<Vec<_>>())
        })?;
        let mut mapping = Vec::new();
        for (uid, message) in moved {
            let new_uid =
                self.add_to(target, message.raw, message.flags, Some(message.received))?;
            mapping.extend(new_uid.map(|new| (uid, new)));
        }
        Ok(mapping)
    }

    async fn expunge_messages(&mut self, uids: &UidSet) -> Result<(), ImapError> {
        self.check_online()?;
        if !self.capabilities.supports_uidplus() {
            return Err(command_failed("UID EXPUNGE", "unknown command"));
        }
        self.server.state().expunge_commands += 1;
        self.change_selected("UID EXPUNGE", |mailbox| {
            let deleted: Vec<Uid> = mailbox
                .messages
                .iter()
                .filter(|(uid, message)| {
                    uids.contains(**uid) && message.flags.contains("\\Deleted")
                })
                .map(|(uid, _)| *uid)
                .collect();
            for uid in deleted {
                mailbox.remove(uid);
            }
            Ok(())
        })
    }

    async fn append(
        &mut self,
        mailbox: &str,
        flags: &[String],
        message: &[u8],
    ) -> Result<Option<Uid>, ImapError> {
        self.append_at(mailbox, flags, None, message)
    }

    async fn append_dated(
        &mut self,
        mailbox: &str,
        flags: &[String],
        internal_date: i64,
        message: &[u8],
    ) -> Result<Option<Uid>, ImapError> {
        self.append_at(mailbox, flags, Some(internal_date), message)
    }

    async fn create_mailbox(&mut self, name: &str) -> Result<(), ImapError> {
        self.check_online()?;
        let mut state = self.server.state();
        if state.mailboxes.contains_key(name) {
            return Err(command_failed("CREATE", "[ALREADYEXISTS] mailbox exists"));
        }
        let uid_validity = u32::try_from(state.mailboxes.len()).unwrap_or(u32::MAX) + 1;
        state
            .mailboxes
            .insert(name.to_owned(), FakeMailbox::new(uid_validity));
        Ok(())
    }

    /// Renames the mailbox and its inferiors (by the `/` delimiter), keeping UIDVALIDITY.
    async fn rename_mailbox(&mut self, from: &str, to: &str) -> Result<(), ImapError> {
        self.check_online()?;
        let mut state = self.server.state();
        if !state.mailboxes.contains_key(from) {
            return Err(command_failed("RENAME", "[NONEXISTENT] no such mailbox"));
        }
        if state.mailboxes.contains_key(to) {
            return Err(command_failed("RENAME", "[ALREADYEXISTS] mailbox exists"));
        }
        let inferiors = format!("{from}/");
        let moved: Vec<String> = state
            .mailboxes
            .keys()
            .filter(|name| *name == from || name.starts_with(&inferiors))
            .cloned()
            .collect();
        for name in moved {
            if let Some(mailbox) = state.mailboxes.remove(&name) {
                let renamed = format!("{to}{}", &name[from.len()..]);
                state.mailboxes.insert(renamed, mailbox);
            }
        }
        Ok(())
    }

    async fn delete_mailbox(&mut self, name: &str) -> Result<(), ImapError> {
        self.check_online()?;
        // Like Dovecot: a mailbox with mailboxes inside (by `/`) is not deleted.
        let inferiors = format!("{name}/");
        if self
            .server
            .state()
            .mailboxes
            .keys()
            .any(|known| known.starts_with(&inferiors))
        {
            return Err(command_failed("DELETE", "mailbox has children"));
        }
        if self.server.state().mailboxes.remove(name).is_none() {
            return Err(command_failed("DELETE", "[NONEXISTENT] no such mailbox"));
        }
        self.server.changes.notify_one();
        Ok(())
    }

    async fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome, ImapError> {
        Ok(
            match tokio::time::timeout(timeout, self.server.changes.notified()).await {
                Ok(()) => IdleOutcome::Changed,
                Err(_) => IdleOutcome::TimedOut,
            },
        )
    }

    async fn search_message_id(&mut self, message_id: &str) -> Result<Vec<Uid>, ImapError> {
        self.check_online()?;
        self.selected(|mailbox| {
            mailbox
                .messages
                .iter()
                .filter(|(_, message)| {
                    header_value(&message.raw, "message-id")
                        .is_some_and(|value| value.contains(message_id))
                })
                .map(|(uid, _)| *uid)
                .collect()
        })
    }

    async fn search(&mut self, keys: &[SearchKey]) -> Result<Vec<Uid>, ImapError> {
        self.check_online()?;
        self.server.state().searches.push(keys.to_vec());
        self.selected(|mailbox| {
            mailbox
                .messages
                .iter()
                .filter(|(_, message)| keys.iter().all(|key| matches_key(message, key)))
                .map(|(uid, _)| *uid)
                .collect()
        })
    }

    async fn noop(&mut self) -> Result<(), ImapError> {
        let silent = self.server.state().silent_epoch == Some(self.epoch);
        if silent {
            std::future::pending::<()>().await;
        }
        self.check_online()
    }

    async fn logout(self) -> Result<(), ImapError> {
        Ok(())
    }
}

/// Whether `message` meets `key`, as a server searches: text case-insensitively, days in UTC.
fn matches_key(message: &FakeMessage, key: &SearchKey) -> bool {
    let contains = |haystack: Option<String>, needle: &str| {
        haystack.is_some_and(|text| text.to_lowercase().contains(&needle.to_lowercase()))
    };
    let day = |seconds: i64| seconds.div_euclid(86_400);
    match key {
        SearchKey::Text(text) => contains(Some(String::from_utf8_lossy(&message.raw).into()), text),
        SearchKey::From(text) => contains(header_value(&message.raw, "from"), text),
        SearchKey::To(text) => {
            contains(header_value(&message.raw, "to"), text)
                || contains(header_value(&message.raw, "cc"), text)
        }
        SearchKey::Subject(text) => contains(header_value(&message.raw, "subject"), text),
        SearchKey::Unseen => !message.flags.contains("\\Seen"),
        SearchKey::Flagged => message.flags.contains("\\Flagged"),
        SearchKey::Since(seconds) => day(message.received) >= day(*seconds),
        SearchKey::Before(seconds) => day(message.received) < day(*seconds),
    }
}

/// The value of the first `name` header of `raw` (folded lines are not joined).
fn header_value(raw: &[u8], name: &str) -> Option<String> {
    String::from_utf8_lossy(raw)
        .lines()
        .take_while(|line| !line.trim().is_empty())
        .find_map(|line| {
            let (field, value) = line.split_once(':')?;
            field
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
}

fn vanished_since(mailbox: &FakeMailbox, modseq: ModSeq) -> Vec<std::ops::RangeInclusive<Uid>> {
    mailbox
        .expunged
        .iter()
        .filter(|(_, expunged_at)| *expunged_at > modseq.0)
        .map(|(uid, _)| *uid..=*uid)
        .collect()
}

fn command_failed(command: &str, reason: &str) -> ImapError {
    ImapError::CommandFailed {
        command: command.to_owned(),
        reason: reason.to_owned(),
    }
}
