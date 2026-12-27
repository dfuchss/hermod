//! Local changes and the op queue: every change is applied to the store at once (so the UI
//! shows it), then queued and replayed on the server in order ([`crate::replay`]).
//!
//! Operations name mailboxes by [`MailboxId`]; the replay looks the server name up when it
//! runs, so renaming a mailbox never strands a queued change. The changes of one user action
//! share a [`Batch`]: the replay sends them as one command where they agree, and an undo takes
//! them back together while they are held.

use crate::error::Error;
use hermod_core::{AccountId, MailboxId, MessageId, ModSeq, Uid, UidValidity};
use hermod_store::{Batch, NewOperation, QueuedOperation, Store, StoredMailbox};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A message to submit: the SMTP envelope and the exact bytes, which also go to Sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingMail {
    pub envelope_from: String,
    pub recipients: Vec<String>,
    /// The RFC 5322 message. Composed mail is 7-bit ASCII, so a string holds it byte for byte.
    pub raw: String,
    /// Not kept in Sent once sent: an extra copy of a message, e.g. the S/MIME copy for a Bcc
    /// recipient (Sent keeps the copy for the visible recipients).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_sent_copy: bool,
}

/// What the outbox keeps beside the bytes of outgoing mail (its `envelope` column).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OutboxEnvelope {
    pub(crate) envelope_from: String,
    pub(crate) recipients: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) skip_sent_copy: bool,
    /// Marked once this copy is sent (only one copy of a message carries it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) original: Option<OriginalMark>,
    /// The saved draft the mail was written in: removed once a copy is sent, not before (so
    /// held, undone or refused mail keeps it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) draft: Option<i64>,
}

/// The flag a sent reply (`\\Answered`) or forward (`$Forwarded`) sets on its original.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OriginalMark {
    pub(crate) message: MessageId,
    pub(crate) flag: String,
    /// The original is local mail of a POP3 account (which need not be the sending account):
    /// the flag is only set in the store, nothing is queued for a server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) local: bool,
}

impl OriginalMark {
    /// What kind of draft set this mark, to edit the draft again.
    pub(crate) fn kind(&self) -> hermod_mime::ReplyKind {
        if self.flag == "$Forwarded" {
            hermod_mime::ReplyKind::Forward
        } else {
            hermod_mime::ReplyKind::Reply
        }
    }

    pub(crate) fn new(message: MessageId, kind: hermod_mime::ReplyKind, local: bool) -> Self {
        let flag = match kind {
            hermod_mime::ReplyKind::Reply | hermod_mime::ReplyKind::ReplyAll => "\\Answered",
            hermod_mime::ReplyKind::Forward => "$Forwarded",
        };
        Self {
            message,
            flag: flag.to_owned(),
            local,
        }
    }

    /// Sets the flag locally and queues it like a change by the user (only sets it on local
    /// mail of a POP3 account); nothing if the original is gone meanwhile.
    pub(crate) fn apply(&self, store: &Store) -> Result<(), Error> {
        let result = if self.local {
            crate::pop::set_flag(store, self.message, &self.flag, true)
        } else {
            store
                .new_batch()
                .map_err(Error::from)
                .and_then(|batch| change_flag(store, self.message, &self.flag, true, batch))
                .map(drop)
        };
        match result {
            Err(Error::Store(hermod_store::Error::UnknownMessage(_))) => Ok(()),
            other => other,
        }
    }
}

/// Which message a queued change is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MessageTarget {
    /// The stored row, to update locally.
    pub(crate) message: MessageId,
    /// The mailbox and UID, to address it on the server.
    pub(crate) mailbox: MailboxId,
    pub(crate) uid: Uid,
    /// The UIDs are void if the server changed this meanwhile.
    pub(crate) uid_validity: Option<UidValidity>,
}

/// Where the copy of a sent COPY can be: the destination's UIDNEXT and UIDVALIDITY when it was
/// sent. Only a message from `uid_next` on counts as the copy; one with the same Message-ID that
/// was there before (or any one, if the server renumbered or gave no UIDNEXT) does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SentCopy {
    pub(crate) uid_validity: Option<UidValidity>,
    pub(crate) uid_next: Option<Uid>,
}

/// One queued change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum Operation {
    /// Set (true) or clear (false) flags. Later changes of the same message merge into it.
    Flags {
        target: MessageTarget,
        changes: BTreeMap<String, bool>,
        /// The modseq the local flags were current at (CONDSTORE `UNCHANGEDSINCE`).
        unchanged_since: Option<ModSeq>,
    },
    Move {
        target: MessageTarget,
        destination: MailboxId,
        /// Without MOVE: the COPY was sent before, as for [`Operation::Copy`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sent: Option<SentCopy>,
    },
    /// A move by COPY whose copy is done (`new_uid` with UIDPLUS): deleting the original is
    /// left, so a retry never copies twice.
    CopiedMove {
        target: MessageTarget,
        destination: MailboxId,
        new_uid: Option<Uid>,
    },
    /// Delete without a Trash mailbox: `\Deleted`, then expunge.
    Delete { target: MessageTarget },
    /// Copy to `destination` (a mail rule); the destination's sync downloads the copy.
    Copy {
        target: MessageTarget,
        destination: MailboxId,
        /// A COPY was sent before: its answer may have been lost after the server copied, so
        /// a retry first looks for the message in `destination`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sent: Option<SentCopy>,
    },
    /// Put the latest saved state of draft `draft` into the Drafts mailbox and delete its older
    /// copy there. Coalesces: while one is queued, saving the draft again queues nothing.
    SaveDraft { draft: i64 },
    /// Delete a copy the server keeps that is no longer wanted (a sent or discarded draft).
    DeleteCopy {
        mailbox: MailboxId,
        uid: Uid,
        uid_validity: Option<UidValidity>,
    },
    /// Create the (stored) mailbox on the server, under its server name then.
    CreateMailbox { mailbox: MailboxId },
    /// Rename the mailbox (and the ones inside it) from `from` to `to`, server names as they
    /// were when queued.
    RenameMailbox {
        mailbox: MailboxId,
        from: String,
        to: String,
        delimiter: Option<char>,
    },
    /// Delete the mailbox on the server, then here (its messages were moved out before:
    /// `trashed` to Trash, so a refused delete can move them back).
    DeleteMailbox {
        mailbox: MailboxId,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        trashed: Vec<MessageId>,
    },
    /// APPEND an imported message to `mailbox` (see [`crate::import`]): its bytes are the blob
    /// `blob`, which the queue keeps until this is done.
    Import(Box<crate::import::ImportedMessage>),
}

impl Operation {
    /// The stored message a change of an existing message is about.
    pub(crate) fn message_target(&self) -> Option<&MessageTarget> {
        match self {
            Self::Flags { target, .. }
            | Self::Move { target, .. }
            | Self::CopiedMove { target, .. }
            | Self::Copy { target, .. }
            | Self::Delete { target } => Some(target),
            Self::SaveDraft { .. }
            | Self::DeleteCopy { .. }
            | Self::CreateMailbox { .. }
            | Self::RenameMailbox { .. }
            | Self::DeleteMailbox { .. }
            | Self::Import(_) => None,
        }
    }

    /// Where the copy of a COPY sent before can be (a rule's copy, or a move without MOVE).
    pub(crate) fn sent_copy(&self) -> Option<SentCopy> {
        match self {
            Self::Copy { sent, .. } | Self::Move { sent, .. } => *sent,
            _ => None,
        }
    }

    /// This copy or move by COPY, marked as sent with `sent`; None for other changes.
    pub(crate) fn marked_sent(&self, sent: SentCopy) -> Option<Self> {
        match self {
            Self::Copy {
                target,
                destination,
                ..
            } => Some(Self::Copy {
                target: target.clone(),
                destination: *destination,
                sent: Some(sent),
            }),
            Self::Move {
                target,
                destination,
                ..
            } => Some(Self::Move {
                target: target.clone(),
                destination: *destination,
                sent: Some(sent),
            }),
            _ => None,
        }
    }

    /// The `kind` column of the queue.
    fn kind(&self) -> &'static str {
        match self {
            Self::Flags { .. } => FLAGS,
            Self::Move { .. } | Self::CopiedMove { .. } => MOVE,
            Self::Delete { .. } => "delete",
            Self::Copy { .. } => COPY,
            Self::SaveDraft { .. } => SAVE_DRAFT,
            Self::DeleteCopy { .. } => "delete-copy",
            Self::CreateMailbox { .. } => crate::folders::CREATE_MAILBOX,
            Self::RenameMailbox { .. } => crate::folders::RENAME_MAILBOX,
            Self::DeleteMailbox { .. } => crate::folders::DELETE_MAILBOX,
            Self::Import(_) => crate::import::IMPORT,
        }
    }

    /// The `target` column: what the change is about, to merge and coalesce changes.
    fn target_key(&self) -> Option<String> {
        match self {
            Self::SaveDraft { draft } => Some(draft_key(*draft)),
            Self::DeleteCopy { .. } => None,
            Self::Import(imported) => Some(hermod_store::imported_blob_target(&imported.blob)),
            Self::CreateMailbox { mailbox }
            | Self::RenameMailbox { mailbox, .. }
            | Self::DeleteMailbox { mailbox, .. } => Some(crate::folders::mailbox_key(*mailbox)),
            _ => self
                .message_target()
                .map(|target| message_key(target.message)),
        }
    }

    pub(crate) fn parse(queued: &QueuedOperation) -> Result<Self, Error> {
        Ok(serde_json::from_str(&queued.payload)?)
    }

    /// Queues the change in `batch`, held until `not_before` (Unix milliseconds).
    pub(crate) fn enqueue(
        &self,
        store: &Store,
        account: &AccountId,
        batch: Batch,
        not_before: i64,
    ) -> Result<i64, Error> {
        let payload = serde_json::to_string(self)?;
        let target = self.target_key();
        Ok(store.enqueue_operation(
            account,
            batch,
            &NewOperation {
                kind: self.kind(),
                target: target.as_deref(),
                payload: &payload,
                not_before,
            },
        )?)
    }

    pub(crate) fn replace(&self, store: &Store, id: i64) -> Result<(), Error> {
        store.replace_operation(id, self.kind(), &serde_json::to_string(self)?)?;
        Ok(())
    }
}

const FLAGS: &str = "flags";
const MOVE: &str = "move";
const COPY: &str = "copy";
pub(crate) const SAVE_DRAFT: &str = "save-draft";

/// The `target` of the changes of a stored message.
pub(crate) fn message_key(message: MessageId) -> String {
    format!("message:{}", message.0)
}

/// The `target` of the changes of a draft.
pub(crate) fn draft_key(draft: i64) -> String {
    format!("draft:{draft}")
}

/// The current time as Unix milliseconds (the unit of holds).
pub(crate) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// The special use Hermod looks for, and the names it falls back to without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MailboxRole {
    Trash,
    Sent,
    Drafts,
    Archive,
    Junk,
}

impl MailboxRole {
    fn special_use(self) -> &'static str {
        match self {
            Self::Trash => "\\Trash",
            Self::Sent => "\\Sent",
            Self::Drafts => "\\Drafts",
            Self::Archive => "\\Archive",
            Self::Junk => "\\Junk",
        }
    }

    /// Names the mailbox has on servers that do not mark it (RFC 6154), most common first.
    fn fallback_names(self) -> &'static [&'static str] {
        match self {
            Self::Trash => &["Trash"],
            Self::Sent => &["Sent"],
            Self::Drafts => &["Drafts"],
            Self::Archive => &["Archive", "Archives", "Archiv"],
            // Outlook and Exchange say "Junk E-mail" (older versions "Junk Email").
            Self::Junk => &["Junk", "Spam", "Junk E-mail", "Junk Email"],
        }
    }

    /// The name the user knows the mailbox by.
    pub(crate) fn label(self) -> &'static str {
        self.fallback_names()[0]
    }

    /// The account's mailbox with this special use, else one named like it.
    pub(crate) fn find(
        self,
        store: &Store,
        account: &AccountId,
    ) -> Result<Option<StoredMailbox>, Error> {
        let mailboxes = store.mailboxes(account)?;
        let by_use = mailboxes.iter().position(|mailbox| {
            mailbox
                .special_use
                .as_deref()
                .is_some_and(|special_use| special_use.eq_ignore_ascii_case(self.special_use()))
        });
        let by_name = || {
            self.fallback_names().iter().find_map(|name| {
                let exact = mailboxes
                    .iter()
                    .position(|mailbox| mailbox.name.eq_ignore_ascii_case(name));
                exact.or_else(|| {
                    mailboxes
                        .iter()
                        .position(|mailbox| unprefixed(&mailbox.name).eq_ignore_ascii_case(name))
                })
            })
        };
        Ok(by_use
            .or_else(by_name)
            .map(|index| mailboxes[index].clone()))
    }
}

/// Prefixes servers put before the folders of a role: Courier and some Dovecot setups keep
/// every folder under INBOX, Gmail its own under `[Gmail]` (`[Google Mail]` in some countries).
const ROLE_PREFIXES: [&str; 4] = ["INBOX.", "INBOX/", "[Gmail]/", "[Google Mail]/"];

/// The name without one of [`ROLE_PREFIXES`] (`INBOX.Junk` is `Junk`).
pub(crate) fn unprefixed(name: &str) -> &str {
    ROLE_PREFIXES
        .iter()
        .find_map(|prefix| {
            name.get(..prefix.len())
                .filter(|head| head.eq_ignore_ascii_case(prefix))
                .map(|_| &name[prefix.len()..])
        })
        .unwrap_or(name)
}

/// Sets or clears `flag` locally and queues it in `batch`; merges into a queued flag change of
/// the same message, so toggling twice offline sends at most one STORE per direction.
pub(crate) fn change_flag(
    store: &Store,
    message: MessageId,
    flag: &str,
    set: bool,
    batch: Batch,
) -> Result<AccountId, Error> {
    let state = store.message_state(message)?;
    let location = &state.location;
    let mut flags = state.flags.clone();
    flags.set(flag, set);
    store.update_flags(location.mailbox, location.uid, &flags)?;
    let account = location.account.clone();
    if let Some(queued) = store.latest_operation_of(&message_key(message), FLAGS)?
        && let Ok(Operation::Flags {
            target,
            mut changes,
            unchanged_since,
        }) = Operation::parse(&queued)
    {
        changes.insert(flag.to_owned(), set);
        let merged = Operation::Flags {
            target,
            changes,
            unchanged_since,
        };
        merged.replace(store, queued.id)?;
        return Ok(account);
    }
    Operation::Flags {
        target: target_of(store, message)?,
        changes: BTreeMap::from([(flag.to_owned(), set)]),
        unchanged_since: state.known_modseq,
    }
    .enqueue(store, &account, batch, 0)?;
    Ok(account)
}

/// Where a change is replayed and when: its batch and hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Queueing {
    pub(crate) batch: Batch,
    /// Unix milliseconds before which it is not replayed.
    pub(crate) not_before: i64,
}

/// Lists the message in `destination` (a mailbox of the same account) at once and queues the
/// move; the replay moves the row there for good, or shows it in its mailbox again.
pub(crate) fn move_message(
    store: &Store,
    message: MessageId,
    destination: MailboxId,
    queueing: Queueing,
) -> Result<AccountId, Error> {
    let state = store.message_state(message)?;
    let account = state.location.account.clone();
    check_mailbox_of(store, &account, destination)?;
    let listed_in = state.pending_mailbox.unwrap_or(state.location.mailbox);
    if listed_in != destination {
        store.set_pending_mailbox(message, Some(destination))?;
        Operation::Move {
            target: target_of(store, message)?,
            destination,
            sent: None,
        }
        .enqueue(store, &account, queueing.batch, queueing.not_before)?;
    }
    Ok(account)
}

/// Queues a copy of the message to `destination` (a mailbox of the same account); nothing
/// changes here until the destination's sync downloads the copy.
pub(crate) fn copy_message(
    store: &Store,
    message: MessageId,
    destination: MailboxId,
    queueing: Queueing,
) -> Result<AccountId, Error> {
    let state = store.message_state(message)?;
    let account = state.location.account.clone();
    check_mailbox_of(store, &account, destination)?;
    if state.location.mailbox != destination {
        Operation::Copy {
            target: target_of(store, message)?,
            destination,
            sent: None,
        }
        .enqueue(store, &account, queueing.batch, queueing.not_before)?;
    }
    Ok(account)
}

/// Fails unless `mailbox` is a stored mailbox of `account`.
pub(crate) fn check_mailbox_of(
    store: &Store,
    account: &AccountId,
    mailbox: MailboxId,
) -> Result<(), Error> {
    match store.mailbox(mailbox)? {
        Some((owner, _)) if &owner == account => Ok(()),
        _ => Err(Error::UnknownMailbox {
            account: account.to_string(),
            mailbox: format!("#{}", mailbox.0),
        }),
    }
}

/// Moves the message to Trash, or deletes it for good when there is no Trash or it is in there.
pub(crate) fn delete_message(
    store: &Store,
    message: MessageId,
    queueing: Queueing,
) -> Result<AccountId, Error> {
    let state = store.message_state(message)?;
    let location = state.location;
    let listed_in = state.pending_mailbox.unwrap_or(location.mailbox);
    let trash = MailboxRole::Trash.find(store, &location.account)?;
    match trash {
        Some(trash) if trash.id != listed_in => move_message(store, message, trash.id, queueing),
        _ => {
            // In Trash (or moving there: that move replays first): delete for good.
            store.set_hidden(message, true)?;
            Operation::Delete {
                target: target_of(store, message)?,
            }
            .enqueue(
                store,
                &location.account,
                queueing.batch,
                queueing.not_before,
            )?;
            Ok(location.account)
        }
    }
}

/// Shows a message again whose move or delete `operation` (queued as `id`) was taken back
/// (undone, or refused).
pub(crate) fn revert_locally(store: &Store, id: i64, operation: &Operation) {
    // The row may be gone already; then there is nothing to show.
    match operation {
        Operation::Move { target, .. } | Operation::CopiedMove { target, .. } => {
            let pending = other_move(store, target.message, id);
            let _ = store.set_pending_mailbox(target.message, pending);
        }
        Operation::Delete { target } => {
            let _ = store.set_hidden(target.message, false);
        }
        Operation::CreateMailbox { .. }
        | Operation::RenameMailbox { .. }
        | Operation::DeleteMailbox { .. } => {
            crate::folders::revert(store, operation);
        }
        Operation::Import(imported) => {
            let _ = store.release_blob(&imported.blob);
        }
        _ => {}
    }
}

/// Where the newest queued move of `message` other than the change `id` puts it; None without
/// one (or if its destination is gone: that move will fail).
fn other_move(store: &Store, message: MessageId, id: i64) -> Option<MailboxId> {
    let queued = store
        .latest_operation_of(&message_key(message), MOVE)
        .ok()?
        .filter(|queued| queued.id != id)?;
    let (Operation::Move { destination, .. } | Operation::CopiedMove { destination, .. }) =
        Operation::parse(&queued).ok()?
    else {
        return None;
    };
    store.mailbox(destination).ok()?.map(|_| destination)
}

pub(crate) fn target_of(store: &Store, message: MessageId) -> Result<MessageTarget, Error> {
    let state = store.message_state(message)?;
    Ok(MessageTarget {
        message,
        mailbox: state.location.mailbox,
        uid: state.location.uid,
        uid_validity: state.uid_validity,
    })
}

/// The stored mailbox of `account` named `name`.
pub(crate) fn mailbox_named(
    store: &Store,
    account: &AccountId,
    name: &str,
) -> Result<Option<MailboxId>, Error> {
    Ok(store
        .mailboxes(account)?
        .into_iter()
        .find(|mailbox| mailbox.name == name)
        .map(|mailbox| mailbox.id))
}

/// The flags a merged change sets and clears, for one STORE each.
pub(crate) fn split_changes(changes: &BTreeMap<String, bool>) -> (Vec<String>, Vec<String>) {
    let (set, cleared): (Vec<_>, Vec<_>) = changes.iter().partition(|(_, set)| **set);
    let names = |entries: Vec<(&String, &bool)>| -> Vec<String> {
        entries.into_iter().map(|(flag, _)| flag.clone()).collect()
    };
    (names(set), names(cleared))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_split_into_set_and_cleared() {
        let changes =
            BTreeMap::from([("\\Seen".to_owned(), false), ("\\Flagged".to_owned(), true)]);
        assert_eq!(
            split_changes(&changes),
            (vec!["\\Flagged".to_owned()], vec!["\\Seen".to_owned()])
        );
    }

    #[test]
    fn operations_serialise_with_their_kind_and_mailbox_ids() {
        let operation = Operation::Move {
            target: MessageTarget {
                message: MessageId(4),
                mailbox: MailboxId(1),
                uid: Uid(9),
                uid_validity: None,
            },
            destination: MailboxId(2),
            sent: None,
        };
        let json = serde_json::to_string(&operation).unwrap();
        assert!(json.starts_with(r#"{"kind":"move""#), "{json}");
        assert!(json.contains(r#""destination":2"#), "{json}");
        let queued = QueuedOperation {
            id: 1,
            batch: Batch(1),
            kind: operation.kind().to_owned(),
            target: operation.target_key(),
            payload: json,
            not_before: 0,
        };
        assert_eq!(Operation::parse(&queued).unwrap(), operation);
        assert_eq!(queued.target.as_deref(), Some("message:4"));
    }
}
