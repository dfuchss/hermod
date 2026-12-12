//! Imported mail on its way to an IMAP server, and reading a mailbox for an export.
//!
//! An import queues one operation per message whose `target` names the message's blob
//! (`blob:<hash>`, [`imported_blob_target`]): the blob is written durably before, and blob
//! collection keeps every blob a queued operation names that way (see [`crate::Store::gc_blobs`]
//! and [`crate::Store::sweep_blobs`]), as no message row names it until the server has the
//! message and a sync downloads it. Once the operation is done, [`Store::release_blob`] makes
//! the blob a collection candidate again.

use crate::{DurableBlob, Error, Store};
use hermod_core::{Flags, MailboxId, MessageId};
use rusqlite::params;
use std::collections::HashSet;

/// What starts the `target` of a queued operation that keeps a blob.
pub(crate) const BLOB_TARGET: &str = "blob:";

/// The `target` of a queued operation that needs the blob `hash` until it is done.
pub fn imported_blob_target(hash: &str) -> String {
    format!("{BLOB_TARGET}{hash}")
}

impl DurableBlob {
    /// The blob's hash (its name in the blob store).
    pub fn hash(&self) -> &str {
        &self.0
    }
}

/// A message of a mailbox as an export reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedMessage {
    pub id: MessageId,
    pub flags: Flags,
    /// Unix seconds.
    pub internal_date: i64,
    /// The `From` field as stored, for the separator line.
    pub from: Option<String>,
    pub subject: Option<String>,
}

impl Store {
    /// The Message-IDs (without angle brackets) of the messages listed in `mailbox`, to find
    /// mail an import would add a second time.
    pub fn message_ids_in(&self, mailbox: MailboxId) -> Result<HashSet<String>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT message_id_header FROM messages
             WHERE coalesce(pending_mailbox_id, mailbox_id) = ?1 AND hidden = 0
                 AND message_id_header IS NOT NULL",
        )?;
        let found = statement
            .query_map([mailbox.0], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(found)
    }

    /// Up to `limit` messages listed in `mailbox` after the message `after` (by id; None:
    /// from the first), oldest id first.
    pub fn messages_to_export(
        &self,
        mailbox: MailboxId,
        after: Option<MessageId>,
        limit: usize,
    ) -> Result<Vec<ExportedMessage>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, flags, internal_date, from_header, subject FROM messages
             WHERE coalesce(pending_mailbox_id, mailbox_id) = ?1 AND hidden = 0 AND id > ?2
             ORDER BY id LIMIT ?3",
        )?;
        let messages = statement
            .query_map(
                params![mailbox.0, after.map_or(0, |id| id.0), limit],
                |row| {
                    let flags: String = row.get(1)?;
                    Ok(ExportedMessage {
                        id: MessageId(row.get(0)?),
                        flags: crate::flags_from_text(&flags),
                        internal_date: row.get(2)?,
                        from: row.get(3)?,
                        subject: row.get(4)?,
                    })
                },
            )?
            .collect::<Result<_, _>>()?;
        Ok(messages)
    }

    /// The bytes of the blob `hash` (checked against it).
    pub fn blob(&self, hash: &str) -> Result<Vec<u8>, Error> {
        self.blobs.read(hash)
    }

    /// Makes the blob `hash` a candidate for [`Store::gc_blobs`] again: the operation that kept
    /// it is done or dropped.
    pub fn release_blob(&self, hash: &str) -> Result<(), Error> {
        self.connection.execute(
            "INSERT OR IGNORE INTO blob_candidates (hash) VALUES (?1)",
            [hash],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Envelope, NewMessage, NewOperation};
    use hermod_core::{AccountId, Uid};

    fn setup() -> (tempfile::TempDir, Store, AccountId, MailboxId) {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let account = AccountId::new("imap").unwrap();
        store.upsert_account(&account).unwrap();
        let inbox = store.upsert_mailbox(&account, "INBOX", None).unwrap();
        (directory, store, account, inbox)
    }

    fn message<'a>(uid: u32, raw: &'a [u8], message_id: Option<&str>) -> NewMessage<'a> {
        NewMessage {
            uid: Uid(uid),
            flags: ["\\Seen"].into_iter().collect(),
            internal_date: i64::from(uid),
            envelope: Envelope {
                message_id: message_id.map(str::to_owned),
                ..Envelope::default()
            },
            raw,
            body_text: "",
            has_attachments: false,
        }
    }

    #[test]
    fn a_queued_import_keeps_its_blob_until_released() {
        let (_directory, store, account, _) = setup();
        let blob = store
            .write_durable_blob(b"Subject: imported\r\n\r\n")
            .unwrap();
        let hash = blob.hash().to_owned();
        let batch = store.new_batch().unwrap();
        let target = imported_blob_target(&hash);
        let operation = NewOperation {
            kind: "import",
            target: Some(&target),
            payload: "{}",
            not_before: 0,
        };
        let id = store
            .enqueue_operation(&account, batch, &operation)
            .unwrap();
        store.release_blob(&hash).unwrap();
        assert_eq!(store.gc_blobs().unwrap(), 0);
        assert_eq!(store.sweep_blobs().unwrap(), 0);
        assert!(store.blob(&hash).is_ok());
        store.remove_operation(id).unwrap();
        store.release_blob(&hash).unwrap();
        assert_eq!(store.gc_blobs().unwrap(), 1);
        assert!(store.blob(&hash).is_err());
    }

    #[test]
    fn exports_page_through_a_mailbox_by_id() {
        let (_directory, mut store, _, inbox) = setup();
        let first = store
            .insert_message(inbox, &message(1, b"one", Some("a@x")))
            .unwrap();
        let second = store
            .insert_message(inbox, &message(2, b"two", None))
            .unwrap();
        let page = store.messages_to_export(inbox, None, 1).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].id, first);
        assert!(page[0].flags.contains("\\Seen"));
        let next = store.messages_to_export(inbox, Some(first), 10).unwrap();
        assert_eq!(next.iter().map(|m| m.id).collect::<Vec<_>>(), [second]);
        assert_eq!(
            store.message_ids_in(inbox).unwrap(),
            HashSet::from(["a@x".to_owned()])
        );
    }
}
