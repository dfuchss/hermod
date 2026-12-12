//! Mail that lives only on this machine: POP3 downloads (recorded by their UIDL) and the local
//! mailboxes of a POP3 account (Inbox, Sent, Drafts, Trash, Archive).
//!
//! Local mailboxes number their messages themselves (the `uid` column, one above the highest in
//! the mailbox). Their mail may exist nowhere else, so it is written durably: the blob is
//! synced before its row is committed, and the commit is synced too.

use crate::{
    Error, MessageSummary, NewMessage, SUMMARY_COLUMNS, Store, insert_message_row, summary_from_row,
};
use hermod_core::{AccountId, MailboxId, MessageId, Uid};
use rusqlite::{Connection, OptionalExtension, params};

/// A message Hermod downloaded from a POP3 server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopRecord {
    /// The server's unique id of the message (`UIDL`).
    pub uidl: String,
    /// The stored message; None once it was deleted here for good.
    pub message: Option<MessageId>,
    /// Unix seconds of the download.
    pub downloaded_at: i64,
    /// The local mailbox the message is in; None once it was deleted here for good.
    pub mailbox: Option<MailboxId>,
}

/// The `downloaded_at` of a record of a message that was not downloaded (too large for Hermod):
/// no stored message, and no real download time (never negative). The table has a column for
/// neither, and the schema is frozen.
const SKIPPED: i64 = -1;

impl PopRecord {
    /// Whether this records a message Hermod left on the server undownloaded, which no option
    /// may delete there.
    #[must_use]
    pub fn is_skipped(&self) -> bool {
        self.downloaded_at == SKIPPED && self.message.is_none()
    }
}

/// Where a message to store came from: its UIDL on the POP3 server and when it was downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopOrigin<'a> {
    pub uidl: &'a str,
    /// Unix seconds.
    pub downloaded_at: i64,
}

impl Store {
    /// Every message downloaded from the POP3 server of `account`, also those deleted here.
    pub fn pop_records(&self, account: &AccountId) -> Result<Vec<PopRecord>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT uidl, message_id, downloaded_at, messages.mailbox_id FROM pop_messages
             LEFT JOIN messages ON messages.id = pop_messages.message_id
             WHERE account_id = ?1",
        )?;
        let records = statement
            .query_map([account.to_string()], |row| {
                Ok(PopRecord {
                    uidl: row.get(0)?,
                    message: row.get::<_, Option<i64>>(1)?.map(MessageId),
                    downloaded_at: row.get(2)?,
                    mailbox: row.get::<_, Option<i64>>(3)?.map(MailboxId),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(records)
    }

    /// The POP3 downloads in the local `mailbox` (still there, not deleted locally) whose
    /// message id is above `after`, oldest first: what polls stored since the one that handled
    /// the message `after`. Local mail that was not downloaded (a rule's copy, a Sent copy)
    /// never counts, and a local move keeps a message's id.
    pub fn pop_downloads_after(
        &self,
        mailbox: MailboxId,
        after: MessageId,
    ) -> Result<Vec<MessageSummary>, Error> {
        // The id range (new mail only) is searched, not every message of the mailbox.
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM messages
             WHERE id > ?2 AND +mailbox_id = ?1 AND hidden = 0
             AND EXISTS (SELECT 1 FROM pop_messages WHERE message_id = messages.id)
             ORDER BY id"
        ))?;
        let summaries = statement
            .query_map(params![mailbox.0, after.0], summary_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(summaries)
    }

    /// The id of the newest stored message (of any account); 0 if there is none. Ids only
    /// grow, so every message stored later has a larger one.
    pub fn newest_message_id(&self) -> Result<MessageId, Error> {
        let newest =
            self.connection
                .query_row("SELECT coalesce(max(id), 0) FROM messages", [], |row| {
                    row.get(0)
                })?;
        Ok(MessageId(newest))
    }

    /// Forgets the download records of these UIDLs (messages gone from the server), so a server
    /// that hands out a UIDL again later gets its new message downloaded. The stored messages
    /// stay.
    pub fn forget_pop_records(
        &mut self,
        account: &AccountId,
        uidls: &[String],
    ) -> Result<(), Error> {
        let transaction = self.connection.transaction()?;
        {
            let mut statement = transaction
                .prepare_cached("DELETE FROM pop_messages WHERE account_id = ?1 AND uidl = ?2")?;
            for uidl in uidls {
                statement.execute(params![account.to_string(), uidl])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Stores a message downloaded from the POP3 server of `account` in the local `mailbox`,
    /// together with its UIDL, durably and in one transaction: once this returns, the
    /// message may be deleted on the server. `message.uid` is ignored (the mailbox numbers
    /// its messages itself). None, and nothing stored, if the UIDL is already known.
    pub fn insert_pop_message(
        &mut self,
        account: &AccountId,
        mailbox: MailboxId,
        origin: PopOrigin<'_>,
        message: &NewMessage<'_>,
    ) -> Result<Option<MessageId>, Error> {
        let PopOrigin {
            uidl,
            downloaded_at,
        } = origin;
        let hash = self.blobs.write_durable(message.raw)?;
        self.durably(|store| {
            let transaction = &store.connection;
            let known: Option<i64> = transaction
                .query_row(
                    "SELECT 1 FROM pop_messages WHERE account_id = ?1 AND uidl = ?2",
                    params![account.to_string(), uidl],
                    |row| row.get(0),
                )
                .optional()?;
            if known.is_some() {
                return Ok(None);
            }
            let id = insert_local_row(transaction, mailbox, message, &hash)?;
            transaction.execute(
                "INSERT INTO pop_messages (account_id, uidl, message_id, downloaded_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![account.to_string(), uidl, id.0, downloaded_at],
            )?;
            Ok(Some(id))
        })
    }

    /// Records that the message with this UIDL was skipped (see [`PopRecord::is_skipped`]), so
    /// later polls pass it by. False if the UIDL already has a record.
    pub fn record_pop_skipped(&mut self, account: &AccountId, uidl: &str) -> Result<bool, Error> {
        let added = self.connection.execute(
            "INSERT OR IGNORE INTO pop_messages (account_id, uidl, message_id, downloaded_at)
             VALUES (?1, ?2, NULL, ?3)",
            params![account.to_string(), uidl, SKIPPED],
        )?;
        Ok(added > 0)
    }

    /// Stores a message in a local mailbox (e.g. the copy of sent mail), durably.
    /// `message.uid` is ignored.
    pub fn insert_local_message(
        &mut self,
        mailbox: MailboxId,
        message: &NewMessage<'_>,
    ) -> Result<MessageId, Error> {
        let hash = self.blobs.write_durable(message.raw)?;
        self.durably(|store| insert_local_row(&store.connection, mailbox, message, &hash))
    }

    /// Like [`Store::insert_local_message`] for the Sent copy of outgoing mail `outgoing`
    /// (state sent), which is removed in the same transaction: a crash keeps either both or
    /// neither. None, and nothing stored, if it is gone (done before).
    pub fn insert_local_message_for_outgoing(
        &mut self,
        mailbox: MailboxId,
        message: &NewMessage<'_>,
        outgoing: i64,
    ) -> Result<Option<MessageId>, Error> {
        let hash = self.blobs.write_durable(message.raw)?;
        self.durably(|store| {
            if !store.remove_outgoing(outgoing, crate::OutboxState::Sent)? {
                return Ok(None);
            }
            insert_local_row(&store.connection, mailbox, message, &hash).map(Some)
        })
    }

    /// Moves a message to another local mailbox, at once and for good.
    pub fn move_local_message(
        &mut self,
        message: MessageId,
        mailbox: MailboxId,
    ) -> Result<(), Error> {
        self.durably(|store| {
            let uid = next_local_uid(&store.connection, mailbox)?;
            let updated = store.connection.execute(
                "UPDATE messages SET mailbox_id = ?2, uid = ?3, pending_mailbox_id = NULL
                 WHERE id = ?1",
                params![message.0, mailbox.0, uid.0],
            )?;
            if updated == 0 {
                return Err(Error::UnknownMessage(message));
            }
            Ok(())
        })
    }

    /// Deletes a message for good, with its search entry and (unless another message has the
    /// same bytes) its blob. Unknown ids are ignored.
    pub fn purge_message(&mut self, message: MessageId) -> Result<(), Error> {
        let transaction = self.connection.transaction()?;
        let hash: Option<String> = transaction
            .query_row(
                "DELETE FROM messages WHERE id = ?1 RETURNING blob_hash",
                [message.0],
                |row| row.get(0),
            )
            .optional()?;
        let Some(hash) = hash else {
            return Ok(());
        };
        let still_used: Option<i64> = transaction
            .query_row(
                "SELECT 1 FROM messages WHERE blob_hash = ?1 UNION ALL
                 SELECT 1 FROM outbox WHERE blob_hash = ?1 UNION ALL
                 SELECT 1 FROM drafts WHERE blob_hash = ?1 LIMIT 1",
                [&hash],
                |row| row.get(0),
            )
            .optional()?;
        transaction.commit()?;
        if still_used.is_none() {
            // A crash before this leaves the blob for the next `gc_blobs`.
            self.blobs.remove(&hash)?;
        }
        Ok(())
    }
}

/// Inserts the row of a local message under the mailbox's next number.
fn insert_local_row(
    transaction: &Connection,
    mailbox: MailboxId,
    message: &NewMessage<'_>,
    hash: &str,
) -> Result<MessageId, Error> {
    let numbered = NewMessage {
        uid: next_local_uid(transaction, mailbox)?,
        ..message.clone()
    };
    insert_message_row(transaction, mailbox, &numbered, hash)
}

/// One above the highest number in the local mailbox.
fn next_local_uid(transaction: &Connection, mailbox: MailboxId) -> Result<Uid, Error> {
    let highest: u32 = transaction.query_row(
        "SELECT coalesce(max(uid), 0) FROM messages WHERE mailbox_id = ?1",
        [mailbox.0],
        |row| row.get(0),
    )?;
    Ok(Uid(highest + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Envelope;
    use hermod_core::Flags;

    fn message(raw: &[u8]) -> NewMessage<'_> {
        NewMessage {
            uid: Uid(0),
            flags: Flags::default(),
            internal_date: 1_700_000_000,
            envelope: Envelope {
                subject: Some("Hello".to_owned()),
                ..Envelope::default()
            },
            raw,
            body_text: "greetings from afar",
            has_attachments: false,
        }
    }

    fn origin(uidl: &str, downloaded_at: i64) -> PopOrigin<'_> {
        PopOrigin {
            uidl,
            downloaded_at,
        }
    }

    fn setup() -> (tempfile::TempDir, Store, AccountId, MailboxId, MailboxId) {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let account = AccountId::new("pop").unwrap();
        store.upsert_account(&account).unwrap();
        let inbox = store.upsert_mailbox(&account, "INBOX", None).unwrap();
        let trash = store.upsert_mailbox(&account, "Trash", None).unwrap();
        (directory, store, account, inbox, trash)
    }

    #[test]
    fn a_uidl_is_stored_once_and_outlives_its_message() {
        let (_directory, mut store, account, inbox, _) = setup();
        let raw = b"Subject: Hello\r\n\r\nhi\r\n";
        let first = store
            .insert_pop_message(&account, inbox, origin("uid-1", 10), &message(raw))
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .insert_pop_message(&account, inbox, origin("uid-1", 11), &message(raw))
                .unwrap(),
            None
        );
        let second = store
            .insert_pop_message(&account, inbox, origin("uid-2", 12), &message(b"other"))
            .unwrap()
            .unwrap();
        assert_eq!(store.message_location(first).unwrap().uid, Uid(1));
        assert_eq!(store.message_location(second).unwrap().uid, Uid(2));
        assert_eq!(store.raw_message(first).unwrap(), raw);
        assert_eq!(store.search("greetings", 10).unwrap().len(), 2);

        store.purge_message(first).unwrap();
        let mut records = store.pop_records(&account).unwrap();
        records.sort_by(|a, b| a.uidl.cmp(&b.uidl));
        assert_eq!(
            records,
            [
                PopRecord {
                    uidl: "uid-1".to_owned(),
                    message: None,
                    downloaded_at: 10,
                    mailbox: None,
                },
                PopRecord {
                    uidl: "uid-2".to_owned(),
                    message: Some(second),
                    downloaded_at: 12,
                    mailbox: Some(inbox),
                }
            ]
        );
        assert!(matches!(
            store.raw_message(first),
            Err(Error::UnknownMessage(_))
        ));
    }

    #[test]
    fn a_forgotten_uidl_can_be_stored_again() {
        let (_directory, mut store, account, inbox, _) = setup();
        let first = store
            .insert_pop_message(&account, inbox, origin("x", 1), &message(b"one"))
            .unwrap()
            .unwrap();
        store
            .forget_pop_records(&account, &["x".to_owned(), "unknown".to_owned()])
            .unwrap();
        assert_eq!(store.pop_records(&account).unwrap(), []);
        let second = store
            .insert_pop_message(&account, inbox, origin("x", 2), &message(b"two"))
            .unwrap();
        assert!(second.is_some_and(|second| second != first));
        assert_eq!(store.raw_message(first).unwrap(), b"one");
    }

    #[test]
    fn a_sent_copy_is_kept_once() {
        let (_directory, mut store, account, inbox, _) = setup();
        let blob = store.write_durable_blob(b"sent").unwrap();
        let batch = store.new_batch().unwrap();
        let outgoing = store
            .durably(|store| {
                let mail = crate::NewOutgoing {
                    batch,
                    blob: &blob,
                    envelope: "{}",
                    not_before: 0,
                };
                store.add_outgoing(&account, &mail)
            })
            .unwrap();
        assert_eq!(
            store
                .insert_local_message_for_outgoing(inbox, &message(b"sent"), outgoing)
                .unwrap(),
            None,
            "not sent yet"
        );
        store
            .set_outgoing_state(
                outgoing,
                crate::OutboxState::Queued,
                crate::OutboxState::Sent,
                None,
            )
            .unwrap();
        let kept = store
            .insert_local_message_for_outgoing(inbox, &message(b"sent"), outgoing)
            .unwrap();
        assert!(kept.is_some());
        assert_eq!(store.count_operations(&account).unwrap(), 0);
        assert_eq!(
            store
                .insert_local_message_for_outgoing(inbox, &message(b"sent"), outgoing)
                .unwrap(),
            None
        );
        assert_eq!(store.list_messages(inbox, 0, 10).unwrap().len(), 1);
    }

    #[test]
    fn purging_keeps_a_blob_another_message_shares() {
        let (_directory, mut store, account, inbox, trash) = setup();
        let raw = b"Subject: same\r\n\r\nbytes\r\n";
        let first = store
            .insert_pop_message(&account, inbox, origin("a", 1), &message(raw))
            .unwrap()
            .unwrap();
        let copy = store.insert_local_message(trash, &message(raw)).unwrap();
        store.purge_message(first).unwrap();
        assert_eq!(store.raw_message(copy).unwrap(), raw);
        store.purge_message(copy).unwrap();
        assert_eq!(
            store.gc_blobs().unwrap(),
            0,
            "the blob went with the last message"
        );
    }

    #[test]
    fn local_moves_renumber_in_the_target() {
        let (_directory, mut store, _, inbox, trash) = setup();
        store.insert_local_message(trash, &message(b"old")).unwrap();
        let moved = store.insert_local_message(inbox, &message(b"new")).unwrap();
        store.move_local_message(moved, trash).unwrap();
        let location = store.message_location(moved).unwrap();
        assert_eq!((location.mailbox, location.uid), (trash, Uid(2)));
        assert_eq!(store.list_messages(inbox, 0, 10).unwrap().len(), 0);
        assert!(matches!(
            store.move_local_message(MessageId(999), inbox),
            Err(Error::UnknownMessage(_))
        ));
    }
}
