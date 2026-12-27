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
use std::collections::{HashMap, HashSet};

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

/// The `downloaded_at` of a record of a message that was not downloaded (too large to download
/// by itself): no real download time (never negative). Its message, if any, is the stand-in
/// listed in the Inbox to download by hand; none: a skip recorded before schema version 4,
/// which the next poll lists.
const SKIPPED: i64 = -1;

/// The `downloaded_at` of a skipped message whose stand-in the user deleted here for good (the
/// trigger `pop_stand_in_dismissed`): not listed again, never deleted on the server.
#[cfg(test)]
const DISMISSED: i64 = -2;

impl PopRecord {
    /// Whether this records a message Hermod left on the server undownloaded, which no option
    /// may delete there.
    #[must_use]
    pub fn is_skipped(&self) -> bool {
        self.downloaded_at < 0
    }

    /// Whether this records a skipped message without its stand-in in the Inbox yet (skipped
    /// before stand-ins were listed, or while a poll could not fetch its header).
    #[must_use]
    pub fn needs_stand_in(&self) -> bool {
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

/// Where the stand-in of a POP3 message too large to download by itself comes from.
#[derive(Debug, Clone, Copy)]
pub struct PopSkip<'a> {
    pub uidl: &'a str,
    /// The message's size on the server (`LIST`), in bytes.
    pub server_size: u64,
}

/// A message to store in a local mailbox unless its account holds it already (an import).
#[derive(Debug, Clone)]
pub struct NewLocalMail<'a> {
    pub mailbox: MailboxId,
    /// `message.uid` is ignored.
    pub message: NewMessage<'a>,
    /// The blob hashes under which the account would hold this message already (that of
    /// `message.raw`, and of the same mail in other forms): a message stored under any of
    /// them, or an earlier mail of the same call that shares one, makes it a duplicate.
    pub known_as: &'a [String],
}

impl Store {
    /// Stores the messages that their account does not hold yet in their local mailboxes,
    /// durably and in one transaction (see [`NewLocalMail::known_as`]); the id of each stored
    /// one, None for a duplicate. Each lookup goes by the blob index, so it does not grow with
    /// the account's mail.
    pub fn insert_new_local_mail(
        &mut self,
        account: &AccountId,
        mails: &[NewLocalMail<'_>],
    ) -> Result<Vec<Option<MessageId>>, Error> {
        let mut taken: HashSet<&str> = HashSet::new();
        let mut fresh = Vec::with_capacity(mails.len());
        for mail in mails {
            let known = mail
                .known_as
                .iter()
                .any(|hash| taken.contains(hash.as_str()))
                || self.account_holds_any(account, mail.known_as)?;
            if !known {
                taken.extend(mail.known_as.iter().map(String::as_str));
            }
            fresh.push(!known);
        }
        let raws: Vec<&[u8]> = mails
            .iter()
            .zip(&fresh)
            .filter(|(_, fresh)| **fresh)
            .map(|(mail, _)| mail.message.raw)
            .collect();
        let mut hashes = self.blobs.write_durable_all(&raws)?.into_iter();
        self.durably(|store| {
            let mut stored = Vec::with_capacity(mails.len());
            for (mail, fresh) in mails.iter().zip(fresh) {
                let Some(hash) = fresh.then(|| hashes.next()).flatten() else {
                    stored.push(None);
                    continue;
                };
                // A blob collection must not take it between its write and this row.
                store
                    .connection
                    .execute("DELETE FROM blob_candidates WHERE hash = ?1", [&hash])?;
                let id = insert_local_row(&store.connection, mail.mailbox, &mail.message, &hash)?;
                stored.push(Some(id));
            }
            Ok(stored)
        })
    }

    /// The Message-ID (without angle brackets) of every message of `account` that has a
    /// non-empty one, with the blob hashes of the messages stored under it; messages stored by
    /// their header only are left out. An import reads it once, to find the copies of a mail
    /// that another program changed (one pass over the account's messages, as the column has
    /// no index of its own).
    pub fn blobs_by_message_id(
        &self,
        account: &AccountId,
    ) -> Result<HashMap<String, Vec<String>>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT messages.message_id_header, messages.blob_hash FROM messages
             JOIN mailboxes ON mailboxes.id = messages.mailbox_id
             WHERE mailboxes.account_id = ?1 AND messages.message_id_header IS NOT NULL
                 AND messages.message_id_header != ''
                 AND NOT EXISTS (
                     SELECT 1 FROM headers_only WHERE headers_only.message_id = messages.id
                 )",
        )?;
        let rows = statement.query_map([account.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut found: HashMap<String, Vec<String>> = HashMap::new();
        for row in rows {
            let (message_id, hash) = row?;
            found.entry(message_id).or_default().push(hash);
        }
        Ok(found)
    }

    /// Whether a message of `account` is stored under one of the blob hashes.
    fn account_holds_any(&self, account: &AccountId, hashes: &[String]) -> Result<bool, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT 1 FROM messages INDEXED BY messages_by_blob
             JOIN mailboxes ON mailboxes.id = messages.mailbox_id
             WHERE messages.blob_hash = ?1 AND mailboxes.account_id = ?2 LIMIT 1",
        )?;
        for hash in hashes {
            if statement.exists(params![hash, account.to_string()])? {
                return Ok(true);
            }
        }
        Ok(false)
    }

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

    /// Lists a message left on the POP3 server of `account` for being too large in the local
    /// `mailbox` by its stand-in (`message.raw`; `skip` its UIDL and size on the server), stored by
    /// its header only and to be downloaded by hand, durably and with its record (UIDL, as
    /// skipped) in one transaction. A skip recorded without a stand-in gets it. None, and
    /// nothing stored, if the UIDL has a record otherwise.
    pub fn insert_pop_stand_in(
        &mut self,
        account: &AccountId,
        mailbox: MailboxId,
        skip: PopSkip<'_>,
        message: &NewMessage<'_>,
    ) -> Result<Option<MessageId>, Error> {
        let PopSkip { uidl, server_size } = skip;
        let hash = self.blobs.write_durable(message.raw)?;
        self.durably(|store| {
            let transaction = &store.connection;
            let known: Option<(Option<i64>, i64)> = transaction
                .query_row(
                    "SELECT message_id, downloaded_at FROM pop_messages
                     WHERE account_id = ?1 AND uidl = ?2",
                    params![account.to_string(), uidl],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if known.is_some_and(|known| known != (None, SKIPPED)) {
                return Ok(None);
            }
            let id = insert_local_row(transaction, mailbox, message, &hash)?;
            transaction.execute(
                "UPDATE messages SET size = ?2 WHERE id = ?1",
                params![id.0, server_size],
            )?;
            transaction.execute(
                "INSERT INTO headers_only (message_id, stored_size, manual) VALUES (?1, ?2, 1)",
                params![id.0, message.raw.len()],
            )?;
            transaction.execute(
                "INSERT INTO pop_messages (account_id, uidl, message_id, downloaded_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (account_id, uidl) DO UPDATE SET message_id = excluded.message_id",
                params![account.to_string(), uidl, id.0, SKIPPED],
            )?;
            Ok(Some(id))
        })
    }

    /// The POP3 record of a stored message (its UIDL), if it was downloaded or listed from a
    /// POP3 server.
    pub fn pop_record_of(&self, message: MessageId) -> Result<Option<PopRecord>, Error> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT uidl, downloaded_at, messages.mailbox_id FROM pop_messages
                 JOIN messages ON messages.id = pop_messages.message_id
                 WHERE pop_messages.message_id = ?1",
            )?
            .query_row([message.0], |row| {
                Ok(PopRecord {
                    uidl: row.get(0)?,
                    message: Some(message),
                    downloaded_at: row.get(1)?,
                    mailbox: row.get::<_, Option<i64>>(2)?.map(MailboxId),
                })
            })
            .optional()?)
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

    /// Deletes a message for good, with its search entry and (unless another message, outgoing
    /// mail, a draft or a queued import has the same bytes) its blob. Unknown ids are ignored.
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
                 SELECT 1 FROM drafts WHERE blob_hash = ?1 UNION ALL
                 SELECT 1 FROM operations WHERE target = 'blob:' || ?1 LIMIT 1",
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

    fn skip(uidl: &str, server_size: u64) -> PopSkip<'_> {
        PopSkip { uidl, server_size }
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

    /// A message left on the server is listed by its stand-in, to download by hand: filled
    /// from a file it counts as downloaded; deleted here for good it is dismissed, never
    /// listed again and never deleted on the server.
    #[test]
    fn a_skipped_message_is_listed_filled_or_dismissed() {
        let (_directory, mut store, account, inbox, _) = setup();
        let stand_in = b"Subject: Big\r\n\r\nnote\r\n";
        // Skipped before stand-ins were listed: the next poll lists it.
        assert!(store.record_pop_skipped(&account, "old").unwrap());
        assert!(store.pop_records(&account).unwrap()[0].needs_stand_in());
        let listed = store
            .insert_pop_stand_in(
                &account,
                inbox,
                skip("old", 300_000_000),
                &message(stand_in),
            )
            .unwrap()
            .unwrap();
        let fresh = store
            .insert_pop_stand_in(
                &account,
                inbox,
                skip("new", 400_000_000),
                &message(stand_in),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .insert_pop_stand_in(&account, inbox, skip("new", 1), &message(stand_in))
                .unwrap(),
            None
        );
        let record = store.pop_record_of(listed).unwrap().unwrap();
        assert_eq!(record.uidl, "old");
        assert!(record.is_skipped() && !record.needs_stand_in());
        let state = store.partial_state(fresh).unwrap();
        assert_eq!(
            state,
            Some(crate::PartialState {
                server_size: 400_000_000,
                manual: true
            })
        );
        fill_listed(&mut store, listed);

        store.purge_message(fresh).unwrap();
        let dismissed = store
            .pop_records(&account)
            .unwrap()
            .into_iter()
            .find(|record| record.uidl == "new")
            .unwrap();
        assert_eq!(dismissed.downloaded_at, DISMISSED);
        assert!(dismissed.is_skipped() && !dismissed.needs_stand_in());
    }

    /// Fills the listed stand-in `listed` from a file: it counts as downloaded.
    fn fill_listed(store: &mut Store, listed: MessageId) {
        let mut file = store.download_file(1024).unwrap();
        std::io::Write::write_all(&mut file, b"Subject: Big\r\n\r\nthe whole thing\r\n").unwrap();
        let body = crate::FileBody {
            body_text: "the whole thing".to_owned(),
            ..crate::FileBody::default()
        };
        assert!(
            store
                .fill_body_from_file(listed, file, &body, Some(50))
                .unwrap()
                .is_some()
        );
        assert_eq!(store.partial_state(listed).unwrap(), None);
        assert_eq!(store.message_summary(listed).unwrap().size, 33);
        let record = store.pop_record_of(listed).unwrap().unwrap();
        assert_eq!(record.downloaded_at, 50);
        assert!(!record.is_skipped());
        assert_eq!(store.search("whole", 10).unwrap(), [listed]);
    }

    /// An import stores what its account holds nowhere yet: not mail in another of its
    /// folders, not one stored under another form's hash, not twice in one call, and nothing
    /// on a second run; another account's mail does not count.
    #[test]
    fn an_import_skips_what_the_account_holds_anywhere() {
        let (_directory, mut store, account, inbox, trash) = setup();
        let other = AccountId::new("other").unwrap();
        store.upsert_account(&other).unwrap();
        let elsewhere = store.upsert_mailbox(&other, "INBOX", None).unwrap();
        store
            .insert_local_message(trash, &message(b"held"))
            .unwrap();
        store
            .insert_local_message(elsewhere, &message(b"theirs"))
            .unwrap();
        let hashes = |forms: &[&[u8]]| -> Vec<String> {
            forms.iter().map(|form| crate::blob_hash(form)).collect()
        };
        let held = hashes(&[b"held"]);
        let fresh = hashes(&[b"fresh"]);
        let theirs = hashes(&[b"theirs"]);
        let other_form = hashes(&[b"held in another form", b"held"]);
        let batch = [
            (&b"held"[..], &held),
            (&b"fresh"[..], &fresh),
            (&b"fresh"[..], &fresh),
            (&b"theirs"[..], &theirs),
            (&b"held in another form"[..], &other_form),
        ];
        let mails: Vec<NewLocalMail<'_>> = batch
            .iter()
            .map(|(raw, known_as)| NewLocalMail {
                mailbox: inbox,
                message: message(raw),
                known_as,
            })
            .collect();
        let stored = store.insert_new_local_mail(&account, &mails).unwrap();
        let kept: Vec<bool> = stored.iter().map(Option::is_some).collect();
        assert_eq!(kept, [false, true, false, true, false]);
        assert_eq!(store.list_messages(inbox, 0, 10).unwrap().len(), 2);
        assert_eq!(
            store.raw_message(stored[1].unwrap()).unwrap(),
            b"fresh".as_slice()
        );
        assert_eq!(store.search("greetings", 10).unwrap().len(), 4);
        let again = store.insert_new_local_mail(&account, &mails).unwrap();
        assert!(again.iter().all(Option::is_none));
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
    fn purging_keeps_the_bytes_a_queued_import_needs() {
        let (_directory, mut store, account, inbox, _) = setup();
        let raw = b"Subject: imported\r\n\r\nbytes\r\n";
        let message = store.insert_local_message(inbox, &message(raw)).unwrap();
        let blob = store.write_durable_blob(raw).unwrap();
        let target = crate::imported_blob_target(blob.hash());
        let import = crate::NewOperation {
            kind: "import",
            target: Some(&target),
            payload: "{}",
            not_before: 0,
        };
        let batch = store.new_batch().unwrap();
        let import = store.enqueue_operation(&account, batch, &import).unwrap();
        store.purge_message(message).unwrap();
        assert_eq!(store.blob(blob.hash()).unwrap(), raw);
        // Once the import is done, nothing needs them any more.
        store.remove_operation(import).unwrap();
        store.release_blob(blob.hash()).unwrap();
        assert_eq!(store.gc_blobs().unwrap(), 1);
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
