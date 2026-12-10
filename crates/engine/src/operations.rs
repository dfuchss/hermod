//! Local changes and the op queue: every change is applied to the store at once (so the UI
//! shows it), then queued and replayed on the server in order ([`crate::replay`]).

use crate::error::Error;
use hermod_core::{AccountId, Flags, MailboxId, MessageId, ModSeq, Uid, UidValidity};
use hermod_store::{QueuedOperation, Store, StoredMailbox};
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
    pub(crate) fn apply(&self, store: &mut Store) -> Result<(), Error> {
        let result = if self.local {
            crate::pop::set_flag(store, self.message, &self.flag, true)
        } else {
            change_flag(store, self.message, &self.flag, true).map(drop)
        };
        match result {
            Err(Error::Store(hermod_store::Error::UnknownMessage(_))) => Ok(()),
            other => other.map(drop),
        }
    }
}

/// Which message a queued change is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MessageTarget {
    /// The stored row, to update locally.
    pub(crate) message: MessageId,
    /// Server name of the mailbox and UID, to address it on the server.
    pub(crate) mailbox: String,
    pub(crate) uid: Uid,
    /// The UIDs are void if the server changed this meanwhile.
    pub(crate) uid_validity: Option<UidValidity>,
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
        destination: String,
    },
    /// A move by COPY whose copy is done (`new_uid` with UIDPLUS): deleting the original is
    /// left, so a retry never copies twice.
    CopiedMove {
        target: MessageTarget,
        destination: String,
        new_uid: Option<Uid>,
    },
    /// Delete without a Trash mailbox: `\Deleted`, then expunge.
    Delete {
        target: MessageTarget,
    },
    /// Submit by SMTP; becomes [`Operation::AppendToSent`] once the server accepted it, and
    /// then marks the message it answers or forwards.
    Send {
        mail: OutgoingMail,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        original: Option<OriginalMark>,
    },
    AppendToSent {
        mail: OutgoingMail,
    },
    /// Refused for good by the SMTP server: parked (never dropped) until the user retries
    /// (back to [`Operation::Send`]) or discards it.
    FailedSend {
        mail: OutgoingMail,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        original: Option<OriginalMark>,
        error: String,
    },
}

impl Operation {
    /// Outgoing mail not yet sent: the outbox handles it, without IMAP.
    pub(crate) fn is_unsent_mail(&self) -> bool {
        matches!(self, Self::Send { .. } | Self::FailedSend { .. })
    }

    /// The stored message a change of an existing message is about.
    pub(crate) fn message(&self) -> Option<MessageId> {
        match self {
            Self::Flags { target, .. }
            | Self::Move { target, .. }
            | Self::CopiedMove { target, .. }
            | Self::Delete { target } => Some(target.message),
            Self::Send { .. } | Self::AppendToSent { .. } | Self::FailedSend { .. } => None,
        }
    }

    /// The `kind` column of the queue.
    fn kind(&self) -> &'static str {
        match self {
            Self::Flags { .. } => "flags",
            Self::Move { .. } | Self::CopiedMove { .. } => "move",
            Self::Delete { .. } => "delete",
            Self::Send { .. } => "send",
            Self::AppendToSent { .. } => "append-to-sent",
            Self::FailedSend { .. } => FAILED_SEND,
        }
    }

    pub(crate) fn parse(queued: &QueuedOperation) -> Result<Self, Error> {
        Ok(serde_json::from_str(&queued.payload)?)
    }

    pub(crate) fn enqueue(&self, store: &Store, account: &AccountId) -> Result<(), Error> {
        store.enqueue_operation(account, self.kind(), &serde_json::to_string(self)?)?;
        Ok(())
    }

    pub(crate) fn replace(&self, store: &Store, id: i64) -> Result<(), Error> {
        store.replace_operation(id, self.kind(), &serde_json::to_string(self)?)?;
        Ok(())
    }

    /// Replaces the queued change `id` only while it is refused mail; false if it is not (any
    /// more).
    pub(crate) fn replace_failed_send(&self, store: &Store, id: i64) -> Result<bool, Error> {
        Ok(store.replace_operation_of_kind(
            id,
            FAILED_SEND,
            self.kind(),
            &serde_json::to_string(self)?,
        )?)
    }
}

/// The queue `kind` of [`Operation::FailedSend`].
pub(crate) const FAILED_SEND: &str = "failed-send";

/// The special use Hermod looks for, and the name it falls back to without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MailboxRole {
    Trash,
    Sent,
}

impl MailboxRole {
    fn special_use(self) -> &'static str {
        match self {
            Self::Trash => "\\Trash",
            Self::Sent => "\\Sent",
        }
    }

    fn fallback_name(self) -> &'static str {
        match self {
            Self::Trash => "Trash",
            Self::Sent => "Sent",
        }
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
            mailboxes
                .iter()
                .position(|mailbox| mailbox.name.eq_ignore_ascii_case(self.fallback_name()))
        };
        Ok(by_use
            .or_else(by_name)
            .map(|index| mailboxes[index].clone()))
    }
}

/// Sets or clears `flag` locally and queues it; merges into a queued flag change of the same
/// message, so toggling twice offline sends at most one STORE per direction.
pub(crate) fn change_flag(
    store: &mut Store,
    message: MessageId,
    flag: &str,
    set: bool,
) -> Result<AccountId, Error> {
    let state = store.message_state(message)?;
    let location = &state.location;
    let mut flags = state.flags.clone();
    flags.set(flag, set);
    store.update_flags(location.mailbox, location.uid, &flags)?;
    let account = location.account.clone();
    for queued in store.queued_operations(&account)? {
        if let Ok(Operation::Flags {
            target,
            mut changes,
            unchanged_since,
        }) = Operation::parse(&queued)
            && target.message == message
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
    }
    Operation::Flags {
        target: target_of(store, message)?,
        changes: BTreeMap::from([(flag.to_owned(), set)]),
        unchanged_since: state.known_modseq,
    }
    .enqueue(store, &account)?;
    Ok(account)
}

/// Lists the message in `destination` (a mailbox of the same account) at once and queues the
/// move; the replay moves the row there for good, or shows it in its mailbox again.
pub(crate) fn move_message(
    store: &mut Store,
    message: MessageId,
    destination: &str,
) -> Result<AccountId, Error> {
    let target = target_of(store, message)?;
    let state = store.message_state(message)?;
    let account = state.location.account;
    let Some(destination_id) = mailbox_named(store, &account, destination)? else {
        return Err(Error::UnknownMailbox {
            account: account.to_string(),
            mailbox: destination.to_owned(),
        });
    };
    let listed_in = state.pending_mailbox.unwrap_or(state.location.mailbox);
    if listed_in != destination_id {
        store.set_pending_mailbox(message, Some(destination_id))?;
        Operation::Move {
            target,
            destination: destination.to_owned(),
        }
        .enqueue(store, &account)?;
    }
    Ok(account)
}

/// Moves the message to Trash, or deletes it for good when there is no Trash or it is in there.
pub(crate) fn delete_message(store: &mut Store, message: MessageId) -> Result<AccountId, Error> {
    let state = store.message_state(message)?;
    let location = state.location;
    let listed_in = state.pending_mailbox.unwrap_or(location.mailbox);
    let trash = MailboxRole::Trash.find(store, &location.account)?;
    match trash {
        Some(trash) if trash.id != listed_in => move_message(store, message, &trash.name),
        _ => {
            // In Trash (or moving there: that move replays first): delete for good.
            store.set_hidden(message, true)?;
            Operation::Delete {
                target: target_of(store, message)?,
            }
            .enqueue(store, &location.account)?;
            Ok(location.account)
        }
    }
}

fn target_of(store: &Store, message: MessageId) -> Result<MessageTarget, Error> {
    let state = store.message_state(message)?;
    Ok(MessageTarget {
        message,
        mailbox: state.location.mailbox_name,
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

/// Flags after a STORE: the server's answer if it sent one for `uid`.
pub(crate) fn reported_flags(
    updated: &[hermod_imap::MessageFlags],
    uid: Uid,
) -> Option<(Flags, Option<ModSeq>)> {
    updated
        .iter()
        .find(|message| message.uid == uid)
        .map(|message| (message.flags.clone(), message.modseq))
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
    fn operations_serialise_with_their_kind() {
        let operation = Operation::Send {
            mail: OutgoingMail {
                envelope_from: "me@example.org".to_owned(),
                recipients: vec!["you@example.org".to_owned()],
                raw: "Subject: x\r\n\r\ny\r\n".to_owned(),
                skip_sent_copy: false,
            },
            original: None,
        };
        let json = serde_json::to_string(&operation).unwrap();
        assert!(json.starts_with(r#"{"kind":"send""#), "{json}");
        let queued = QueuedOperation {
            id: 1,
            kind: operation.kind().to_owned(),
            payload: json,
        };
        assert_eq!(Operation::parse(&queued).unwrap(), operation);
    }
}
