//! An in-memory IMAP server for tests of the engine and its users (feature `fake`).
//!
//! [`FakeServer`] holds mailboxes that tests change between syncs; [`FakeConnector`] hands
//! out [`FakeSession`]s on it. The sessions answer like a server with the given capabilities:
//! QRESYNC reports changes and vanished UIDs on EXAMINE, CONDSTORE filters flag fetches by
//! modseq, a plain server only lists UIDs and flags. IDLE wakes up on every change.
#![allow(
    clippy::unused_async_trait_impl,
    reason = "the fake answers from memory, but implements the async session trait"
)]

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::error::Error;
use hermod_imap::{
    ChangeDetection, FlagFetch, Flags, IdleOutcome, ImapError, ImapSession, KnownMailboxState,
    MailboxInfo, MailboxStatus, MessageFlags, ModSeq, RawMessage, ServerCapabilities, Uid, UidSet,
    UidValidity,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;

/// Capabilities of a server with QRESYNC.
pub const QRESYNC: &[&str] = &["IMAP4rev1", "IDLE", "ENABLE", "CONDSTORE", "QRESYNC"];
/// Capabilities of a server with CONDSTORE but no QRESYNC.
pub const CONDSTORE: &[&str] = &["IMAP4rev1", "IDLE", "CONDSTORE"];
/// Capabilities of a server with neither.
pub const PLAIN: &[&str] = &["IMAP4rev1", "IDLE"];

/// A mutable in-memory IMAP server; clones share the same state.
#[derive(Clone)]
pub struct FakeServer {
    state: Arc<Mutex<ServerState>>,
    changes: Arc<Notify>,
}

struct ServerState {
    capabilities: ServerCapabilities,
    mailboxes: BTreeMap<String, FakeMailbox>,
    downloaded_messages: usize,
    full_flag_listings: usize,
}

struct FakeMailbox {
    uid_validity: u32,
    uid_next: u32,
    highest_modseq: u64,
    messages: BTreeMap<Uid, FakeMessage>,
    /// Expunged UIDs with the modseq of the expunge, for QRESYNC's VANISHED.
    expunged: Vec<(Uid, u64)>,
}

struct FakeMessage {
    flags: Flags,
    modseq: u64,
    raw: Vec<u8>,
}

impl FakeMailbox {
    fn new(uid_validity: u32) -> Self {
        Self {
            uid_validity,
            uid_next: 1,
            highest_modseq: 1,
            messages: BTreeMap::new(),
            expunged: Vec::new(),
        }
    }

    fn next_modseq(&mut self) -> u64 {
        self.highest_modseq += 1;
        self.highest_modseq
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
                full_flag_listings: 0,
            })),
            changes: Arc::new(Notify::new()),
        };
        server.add_mailbox("INBOX");
        server
    }

    pub fn add_mailbox(&self, name: &str) {
        self.state()
            .mailboxes
            .entry(name.to_owned())
            .or_insert_with(|| FakeMailbox::new(1));
    }

    /// Deletes the mailbox with all its messages, as `DELETE` on a real server.
    pub fn delete_mailbox(&self, name: &str) {
        self.state().mailboxes.remove(name);
        self.changes.notify_one();
    }

    /// Appends a message and returns its UID.
    pub fn deliver(&self, mailbox: &str, raw: &[u8]) -> Uid {
        let uid = self.change(mailbox, |mailbox| {
            let uid = Uid(mailbox.uid_next);
            mailbox.uid_next += 1;
            let modseq = mailbox.next_modseq();
            let message = FakeMessage {
                flags: Flags::default(),
                modseq,
                raw: raw.to_vec(),
            };
            mailbox.messages.insert(uid, message);
            uid
        });
        self.changes.notify_one();
        uid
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
        self.change(mailbox, |mailbox| {
            let modseq = mailbox.next_modseq();
            if mailbox.messages.remove(&uid).is_some() {
                mailbox.expunged.push((uid, modseq));
            }
        });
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

    /// How many flag fetches asked for every message (no `CHANGEDSINCE`).
    pub fn full_flag_listings(&self) -> usize {
        self.state().full_flag_listings
    }

    pub fn session(&self) -> FakeSession {
        let capabilities = self.state().capabilities.clone();
        FakeSession {
            server: self.clone(),
            change_detection: capabilities.change_detection(),
            capabilities,
            selected: None,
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

    async fn connect(&self, _account: &AccountConfig) -> Result<FakeSession, Error> {
        Ok(self.0.session())
    }
}

/// One connection to a [`FakeServer`].
pub struct FakeSession {
    server: FakeServer,
    capabilities: ServerCapabilities,
    change_detection: ChangeDetection,
    selected: Option<String>,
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
        let names: Vec<String> = self.server.state().mailboxes.keys().cloned().collect();
        Ok(names
            .into_iter()
            .map(|name| MailboxInfo {
                display_name: name.clone(),
                name,
                delimiter: Some("/".to_owned()),
                selectable: true,
                special_use: None,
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
                    set_contains(uids, **uid) && since.is_none_or(|since| message.modseq > since.0)
                })
                .map(|(uid, message)| self.message_flags(*uid, message))
                .collect(),
            vanished: match since {
                Some(since) if with_vanished => vanished_since(mailbox, since),
                _ => Vec::new(),
            },
        })
    }

    async fn fetch_raw(&mut self, uids: &UidSet) -> Result<Vec<RawMessage>, ImapError> {
        let messages = self.selected(|mailbox| {
            mailbox
                .messages
                .iter()
                .filter(|(uid, _)| set_contains(uids, **uid))
                .map(|(uid, message)| RawMessage {
                    uid: *uid,
                    internal_date: Some(1_700_000_000 + i64::from(uid.0) * 60),
                    bytes: message.raw.clone(),
                })
                .collect::<Vec<_>>()
        })?;
        self.server.state().downloaded_messages += messages.len();
        Ok(messages)
    }

    async fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome, ImapError> {
        Ok(
            match tokio::time::timeout(timeout, self.server.changes.notified()).await {
                Ok(()) => IdleOutcome::Changed,
                Err(_) => IdleOutcome::TimedOut,
            },
        )
    }

    async fn logout(self) -> Result<(), ImapError> {
        Ok(())
    }
}

fn vanished_since(mailbox: &FakeMailbox, modseq: ModSeq) -> Vec<std::ops::RangeInclusive<Uid>> {
    mailbox
        .expunged
        .iter()
        .filter(|(_, expunged_at)| *expunged_at > modseq.0)
        .map(|(uid, _)| *uid..=*uid)
        .collect()
}

/// Whether the wire-form UID set (`1:4,7,9:*`) contains `uid`.
fn set_contains(uids: &UidSet, uid: Uid) -> bool {
    let bound = |text: &str| {
        if text == "*" {
            Some(u32::MAX)
        } else {
            text.parse().ok()
        }
    };
    uids.as_str().split(',').any(|item| {
        let (start, end) = item.split_once(':').unwrap_or((item, item));
        matches!((bound(start), bound(end)), (Some(start), Some(end)) if (start..=end).contains(&uid.0))
    })
}

fn command_failed(command: &str, reason: &str) -> ImapError {
    ImapError::CommandFailed {
        command: command.to_owned(),
        reason: reason.to_owned(),
    }
}
