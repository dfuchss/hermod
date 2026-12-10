//! Mail that lives only on this machine: POP3 downloads (recorded by their UIDL) and the local
//! mailboxes of a POP3 account (Inbox, Sent, Drafts, Trash, Archive).
//!
//! Local mailboxes number their messages themselves (the `uid` column, one above the highest in
//! the mailbox). Their mail may exist nowhere else, so it is written durably: the blob is
//! synced before its row is committed, and the commit is synced too.

use crate::{Error, NewMessage, Store, insert_message_row};
use hermod_core::{AccountId, MailboxId, MessageId, Uid};
use rusqlite::{OptionalExtension, Transaction, params};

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
        self.durably(|transaction| {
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

    /// Stores a message in a local mailbox (e.g. the copy of sent mail), durably.
    /// `message.uid` is ignored.
    pub fn insert_local_message(
        &mut self,
        mailbox: MailboxId,
        message: &NewMessage<'_>,
    ) -> Result<MessageId, Error> {
        let hash = self.blobs.write_durable(message.raw)?;
        self.durably(|transaction| insert_local_row(transaction, mailbox, message, &hash))
    }

    /// Like [`Store::insert_local_message`], and removes the queued `operation` that asked
    /// for the message in the same transaction: a crash keeps either both or neither. None,
    /// and nothing stored, if the operation is gone (done before).
    pub fn insert_local_message_for_operation(
        &mut self,
        mailbox: MailboxId,
        message: &NewMessage<'_>,
        operation: i64,
    ) -> Result<Option<MessageId>, Error> {
        let hash = self.blobs.write_durable(message.raw)?;
        self.durably(|transaction| {
            let removed = transaction.execute("DELETE FROM op_queue WHERE id = ?1", [operation])?;
            if removed == 0 {
                return Ok(None);
            }
            insert_local_row(transaction, mailbox, message, &hash).map(Some)
        })
    }

    /// Moves a message to another local mailbox, at once and for good.
    pub fn move_local_message(
        &mut self,
        message: MessageId,
        mailbox: MailboxId,
    ) -> Result<(), Error> {
        self.durably(|transaction| {
            let uid = next_local_uid(transaction, mailbox)?;
            let updated = transaction.execute(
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
                "SELECT 1 FROM messages WHERE blob_hash = ?1 LIMIT 1",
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

    /// Runs `work` in a transaction whose commit is synced to disk (`synchronous = FULL`; the
    /// store otherwise runs with `NORMAL`, which may lose the last commits on power loss).
    /// `fullfsync` makes that sync reach the disk on macOS, where a plain `fsync` leaves the
    /// data in the drive's cache (other platforms ignore it).
    fn durably<Output>(
        &mut self,
        work: impl FnOnce(&Transaction<'_>) -> Result<Output, Error>,
    ) -> Result<Output, Error> {
        self.connection.pragma_update(None, "fullfsync", true)?;
        self.connection.pragma_update(None, "synchronous", "FULL")?;
        let result = self
            .connection
            .transaction()
            .map_err(Error::from)
            .and_then(|transaction| {
                let output = work(&transaction)?;
                transaction.commit()?;
                Ok(output)
            });
        self.connection
            .pragma_update(None, "synchronous", "NORMAL")?;
        self.connection.pragma_update(None, "fullfsync", false)?;
        result
    }
}

/// Inserts the row of a local message under the mailbox's next number.
fn insert_local_row(
    transaction: &Transaction<'_>,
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
fn next_local_uid(transaction: &Transaction<'_>, mailbox: MailboxId) -> Result<Uid, Error> {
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
    fn a_copy_for_an_operation_is_kept_once() {
        let (_directory, mut store, account, inbox, _) = setup();
        let operation = store
            .enqueue_operation(&account, "append-to-sent", "{}")
            .unwrap();
        let kept = store
            .insert_local_message_for_operation(inbox, &message(b"sent"), operation)
            .unwrap();
        assert!(kept.is_some());
        assert_eq!(store.count_operations(&account).unwrap(), 0);
        assert_eq!(
            store
                .insert_local_message_for_operation(inbox, &message(b"sent"), operation)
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
