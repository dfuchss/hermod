//! Messages stored by their header only (schema v2, `headers_only`): the download options keep
//! some mail without its body, and "free space" drops the bodies of mail the server still has
//! (marked `dropped`, schema v3: the sync never downloads those again, reading one does).
//! The blob of such a message is a stand-in the engine builds (the header fields and a note);
//! `messages.size` stays the size of the whole message on the server. Reading one downloads the
//! body ([`Store::fill_body`]), which makes it a full message again.
//!
//! Mail too large to download by itself (schema v4, `manual`) is stored the same way, but only
//! the user's Download fetches its body, streamed to a file ([`Store::fill_body_from_file`]).

use crate::{Envelope, Error, NewMessage, Store, insert_message_row};
use hermod_core::{AccountId, MailboxId, MessageId, Uid};
use rusqlite::{Connection, OptionalExtension, params};

/// The body of a headers-only message, downloaded.
#[derive(Debug, Clone, Copy)]
pub struct NewBody<'a> {
    /// The whole raw message.
    pub raw: &'a [u8],
    /// Plain body text for the full-text index. Never decrypted plaintext.
    pub body_text: &'a str,
    pub has_attachments: bool,
}

/// How a message stored by its header only is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartialState {
    /// The whole message's size on the server.
    pub server_size: u64,
    /// Too large to download by itself: only the user's Download fetches its body.
    pub manual: bool,
}

/// What is stored with the body of a message downloaded into a file
/// ([`Store::fill_body_from_file`]).
#[derive(Debug, Clone, Default)]
pub struct FileBody {
    /// Plain body text for the full-text index (of the start of the message). Never decrypted
    /// plaintext.
    pub body_text: String,
    pub has_attachments: bool,
    /// The envelope of the downloaded message, to replace the stored one: for a stand-in
    /// that had no real header (a POP3 server without `TOP`). None keeps the stored one.
    pub envelope: Option<Envelope>,
}

/// A headers-only message whose body may be downloaded now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingBody {
    pub id: MessageId,
    pub uid: Uid,
    /// The message's size on the server.
    pub size: u64,
}

/// What an account's mail takes in the store.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageUse {
    /// Stored messages, with their body or not.
    pub messages: u64,
    /// Of those, the ones stored by their header only.
    pub headers_only: u64,
    /// Bytes of their blobs, each blob once (copies of a message share one).
    pub blob_bytes: u64,
}

/// Which bodies "free space" drops: those of mail older than a time or larger than a size
/// (either; at least one must be given, else nothing is dropped).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BodyCriteria {
    /// Unix seconds: mail that arrived before.
    pub arrived_before: Option<i64>,
    /// Bytes: mail larger than this.
    pub larger_than: Option<u64>,
    /// Bytes: mail this small or smaller is kept whatever else holds (its stand-in would
    /// save next to nothing).
    pub at_least: u64,
}

/// A message whose body "free space" may drop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppableBody {
    pub id: MessageId,
    /// Bytes of its blob now.
    pub size: u64,
    pub blob_hash: String,
}

impl Store {
    /// Stores messages of which only the header was downloaded: `messages[i].raw` is the
    /// stand-in, `server_sizes[i]` the whole message's size on the server (the row's size);
    /// `manual`: too large to download by itself (only the user's Download fetches the
    /// bodies). Otherwise as [`Store::insert_messages`]: a UID already stored keeps its row.
    pub fn insert_headers_only(
        &mut self,
        mailbox: MailboxId,
        messages: &[NewMessage<'_>],
        server_sizes: &[u64],
        manual: bool,
    ) -> Result<Vec<MessageId>, Error> {
        let hashes = messages
            .iter()
            .map(|message| self.blobs.write(message.raw))
            .collect::<Result<Vec<_>, _>>()?;
        let transaction = self.connection.transaction()?;
        let mut ids = Vec::with_capacity(messages.len());
        for ((message, hash), server_size) in messages.iter().zip(&hashes).zip(server_sizes) {
            let known = message_at(&transaction, mailbox, message.uid)?;
            let id = insert_message_row(&transaction, mailbox, message, hash)?;
            if known.is_none() {
                transaction
                    .prepare_cached("UPDATE messages SET size = ?2 WHERE id = ?1")?
                    .execute(params![id.0, server_size])?;
                transaction
                    .prepare_cached(
                        "INSERT INTO headers_only (message_id, stored_size, manual)
                         VALUES (?1, ?2, ?3)",
                    )?
                    .execute(params![id.0, message.raw.len(), manual])?;
            }
            ids.push(id);
        }
        transaction.commit()?;
        Ok(ids)
    }

    /// The server size of a message stored by its header only; None if its body is stored.
    pub fn headers_only(&self, message: MessageId) -> Result<Option<u64>, Error> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT size FROM messages WHERE id = ?1
                     AND EXISTS (SELECT 1 FROM headers_only WHERE message_id = ?1)",
            )?
            .query_row([message.0], |row| row.get(0))
            .optional()?)
    }

    /// How the message is stored by its header only; None if its body is stored.
    pub fn partial_state(&self, message: MessageId) -> Result<Option<PartialState>, Error> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT messages.size, headers_only.manual FROM messages
                 JOIN headers_only ON headers_only.message_id = messages.id
                 WHERE messages.id = ?1",
            )?
            .query_row([message.0], |row| {
                Ok(PartialState {
                    server_size: row.get(0)?,
                    manual: row.get(1)?,
                })
            })
            .optional()?)
    }

    /// Marks a message stored by its header only as too large to download by itself (its
    /// body is fetched only by the user's Download). False if it is not stored so.
    pub fn mark_manual(&self, message: MessageId) -> Result<bool, Error> {
        let updated = self
            .connection
            .prepare_cached("UPDATE headers_only SET manual = 1 WHERE message_id = ?1")?
            .execute([message.0])?;
        Ok(updated > 0)
    }

    /// A new file in the store's blob directory for a message being downloaded (written by
    /// the caller, then handed to [`Store::fill_body_from_file`]); removed when dropped. For
    /// a message of `size` bytes (as the server gives it): refused
    /// ([`Error::NotEnoughSpace`]) unless the disk has room for it and
    /// [`crate::DOWNLOAD_SPACE_MARGIN`].
    pub fn download_file(&self, size: u64) -> Result<tempfile::NamedTempFile, Error> {
        self.blobs.download_file(size)
    }

    /// Stores the body of a message stored by its header only, downloaded whole into `file`
    /// ([`Store::download_file`]), without reading it into memory: the file becomes the blob,
    /// and the row, its index entry and attachment mark those of the whole message (its
    /// envelope too if `body` has one). Local mail (a POP3 download, `durable`) is written
    /// durably, and its POP3 record counts as downloaded now (`downloaded_at`, Unix seconds),
    /// so the account's deletion options apply to it. Returns the hashes of the old and the new
    /// blob; None (and nothing changed) if the message is gone or no longer stored by its
    /// header.
    pub fn fill_body_from_file(
        &mut self,
        message: MessageId,
        file: tempfile::NamedTempFile,
        body: &FileBody,
        downloaded_at: Option<i64>,
    ) -> Result<Option<(String, String)>, Error> {
        let durable = downloaded_at.is_some();
        let (hash, size) = self.blobs.write_from_file(file, durable)?;
        let fill_in = |store: &Self| -> Result<Option<(String, String)>, Error> {
            let connection = &store.connection;
            let Some(old) = partial_hash(connection, message)? else {
                unused_blob(connection, &hash)?;
                return Ok(None);
            };
            connection
                .prepare_cached(
                    "UPDATE messages SET blob_hash = ?2, size = ?3, has_attachments = ?4
                     WHERE id = ?1",
                )?
                .execute(params![message.0, hash, size, body.has_attachments])?;
            if let Some(envelope) = &body.envelope {
                replace_envelope(connection, message, envelope)?;
            }
            connection
                .prepare_cached("DELETE FROM headers_only WHERE message_id = ?1")?
                .execute([message.0])?;
            if let Some(now) = downloaded_at {
                connection
                    .prepare_cached(
                        "UPDATE pop_messages SET downloaded_at = ?2 WHERE message_id = ?1",
                    )?
                    .execute(params![message.0, now])?;
            }
            reindex(connection, message, &body.body_text)?;
            Ok(Some((old, hash.clone())))
        };
        if durable {
            self.durably(fill_in)
        } else {
            self.atomically(fill_in)
        }
    }

    /// Stores the downloaded body of a headers-only message: its blob, index entry and
    /// attachment mark become those of the whole message. Returns the hashes of the old and
    /// the new blob; the old one is collected with the next [`Store::gc_blobs`]. A message
    /// that is gone, or whose body is stored already, is left alone (None).
    pub fn fill_body(
        &mut self,
        message: MessageId,
        body: &NewBody<'_>,
    ) -> Result<Option<(String, String)>, Error> {
        let hash = self.blobs.write(body.raw)?;
        let transaction = self.connection.transaction()?;
        let Some(old) = partial_hash(&transaction, message)? else {
            unused_blob(&transaction, &hash)?;
            transaction.commit()?;
            return Ok(None);
        };
        transaction
            .prepare_cached(
                "UPDATE messages SET blob_hash = ?2, size = ?3, has_attachments = ?4 WHERE id = ?1",
            )?
            .execute(params![
                message.0,
                hash,
                body.raw.len(),
                body.has_attachments
            ])?;
        transaction
            .prepare_cached("DELETE FROM headers_only WHERE message_id = ?1")?
            .execute([message.0])?;
        reindex(&transaction, message, body.body_text)?;
        transaction.commit()?;
        Ok(Some((old, hash)))
    }

    /// The headers-only messages of `mailbox` that arrived at `since` or later and are at most
    /// `max_size` bytes (on the server), newest first, at most `limit`: whose bodies download
    /// options that allow more now want. Messages deleted locally are left out, and so are
    /// those whose bodies Free space dropped (they come back when read) and those too large to
    /// download by themselves.
    pub fn missing_bodies(
        &self,
        mailbox: MailboxId,
        since: i64,
        max_size: u64,
        limit: usize,
    ) -> Result<Vec<MissingBody>, Error> {
        // No `hidden = 0` in SQL: with it, SQLite would walk the partial index of all mail by
        // date to spare the sort, instead of searching this mailbox's rows.
        let mut statement = self.connection.prepare_cached(
            "SELECT id, uid, size, hidden FROM messages
             WHERE mailbox_id = ?1 AND internal_date >= ?2 AND size <= ?3
                 AND EXISTS (SELECT 1 FROM headers_only
                             WHERE message_id = messages.id AND dropped = 0 AND manual = 0)
             ORDER BY internal_date DESC, id DESC",
        )?;
        let mut rows = statement.query(params![
            mailbox.0,
            since,
            i64::try_from(max_size).unwrap_or(i64::MAX)
        ])?;
        let mut missing = Vec::new();
        while missing.len() < limit
            && let Some(row) = rows.next()?
        {
            if !row.get::<_, bool>(3)? {
                missing.push(MissingBody {
                    id: MessageId(row.get(0)?),
                    uid: Uid(row.get(1)?),
                    size: row.get(2)?,
                });
            }
        }
        Ok(missing)
    }

    /// How many messages of `account` are stored, how many by their header only, and the
    /// bytes of their blobs.
    pub fn storage_use(&self, account: &AccountId) -> Result<StorageUse, Error> {
        let (messages, headers_only) = self.connection.query_row(
            "SELECT count(*), count(headers_only.message_id) FROM messages
             LEFT JOIN headers_only ON headers_only.message_id = messages.id
             WHERE mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ?1)",
            [account.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let blob_bytes: Option<u64> = self.connection.query_row(
            "SELECT sum(bytes) FROM (
                 SELECT max(coalesce(
                     (SELECT stored_size FROM headers_only WHERE message_id = messages.id),
                     size)) AS bytes
                 FROM messages
                 WHERE mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ?1)
                 GROUP BY blob_hash)",
            [account.to_string()],
            |row| row.get(0),
        )?;
        Ok(StorageUse {
            messages,
            headers_only,
            blob_bytes: blob_bytes.unwrap_or(0),
        })
    }

    /// Bytes the database file uses (without its free pages and the WAL).
    pub fn database_bytes(&self) -> Result<u64, Error> {
        let pragma = |name: &str| -> Result<u64, Error> {
            Ok(self
                .connection
                .pragma_query_value(None, name, |row| row.get(0))?)
        };
        let pages = pragma("page_count")?.saturating_sub(pragma("freelist_count")?);
        Ok(pages.saturating_mul(pragma("page_size")?))
    }

    /// The messages of `mailbox` whose bodies `criteria` say to drop and that may be dropped:
    /// stored whole, neither deleted nor moved locally, and with no change queued for them
    /// (a queued change may still need the bytes, and the row must stay as it is until it
    /// is replayed). Which mailboxes qualify at all is the caller's choice: none of a POP3
    /// account, no drafts, no local folder.
    pub fn droppable_bodies(
        &self,
        mailbox: MailboxId,
        criteria: &BodyCriteria,
    ) -> Result<Vec<DroppableBody>, Error> {
        if criteria.arrived_before.is_none() && criteria.larger_than.is_none() {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare_cached(
            "SELECT id, size, blob_hash FROM messages
             WHERE mailbox_id = ?1 AND hidden = 0 AND pending_mailbox_id IS NULL AND size > ?4
                 AND (internal_date < ?2 OR size > ?3)
                 AND NOT EXISTS (SELECT 1 FROM headers_only WHERE message_id = messages.id)
                 AND NOT EXISTS (SELECT 1 FROM operations
                                 WHERE target = 'message:' || messages.id)",
        )?;
        let droppable = statement
            .query_map(
                params![
                    mailbox.0,
                    criteria.arrived_before.unwrap_or(i64::MIN),
                    criteria
                        .larger_than
                        .map_or(i64::MAX, |size| i64::try_from(size).unwrap_or(i64::MAX)),
                    i64::try_from(criteria.at_least).unwrap_or(i64::MAX),
                ],
                |row| {
                    Ok(DroppableBody {
                        id: MessageId(row.get(0)?),
                        size: row.get(1)?,
                        blob_hash: row.get(2)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(droppable)
    }

    /// Replaces the stored message `message` by `stand_in` (its header and a note; see the
    /// module docs): it becomes headers-only (marked dropped: the sync does not download its
    /// body again, reading it does), its body leaves the full-text index, and its old
    /// blob is collected with the next [`Store::gc_blobs`] once no other row uses it. Its size
    /// stays the whole message's. Returns the hashes of the old and the new blob; None (and
    /// nothing changed) if the message is gone, already headers-only, or `expected_hash` is no
    /// longer its blob (it changed meanwhile).
    pub fn drop_body(
        &mut self,
        message: MessageId,
        expected_hash: &str,
        stand_in: &[u8],
    ) -> Result<Option<(String, String)>, Error> {
        let hash = self.blobs.write(stand_in)?;
        let transaction = self.connection.transaction()?;
        let updated = transaction
            .prepare_cached(
                "UPDATE messages SET blob_hash = ?3, has_attachments = 0
                 WHERE id = ?1 AND blob_hash = ?2
                     AND NOT EXISTS (SELECT 1 FROM headers_only WHERE message_id = ?1)",
            )?
            .execute(params![message.0, expected_hash, hash])?;
        if updated == 0 {
            unused_blob(&transaction, &hash)?;
            transaction.commit()?;
            return Ok(None);
        }
        transaction
            .prepare_cached(
                "INSERT INTO headers_only (message_id, stored_size, dropped) VALUES (?1, ?2, 1)",
            )?
            .execute(params![message.0, stand_in.len()])?;
        reindex(&transaction, message, "")?;
        transaction.commit()?;
        Ok(Some((expected_hash.to_owned(), hash)))
    }
}

/// Makes a blob written for nothing a candidate for the next [`Store::gc_blobs`] (it may also
/// be another row's: the collection checks).
fn unused_blob(connection: &Connection, hash: &str) -> Result<(), Error> {
    connection
        .prepare_cached("INSERT OR IGNORE INTO blob_candidates (hash) VALUES (?1)")?
        .execute([hash])?;
    Ok(())
}

/// The id of the message stored under `uid` in `mailbox`, if any.
fn message_at(connection: &Connection, mailbox: MailboxId, uid: Uid) -> Result<Option<i64>, Error> {
    Ok(connection
        .prepare_cached("SELECT id FROM messages WHERE mailbox_id = ?1 AND uid = ?2")?
        .query_row(params![mailbox.0, uid.0], |row| row.get(0))
        .optional()?)
}

/// The blob hash of a headers-only message; None if it is gone or stored whole.
fn partial_hash(connection: &Connection, message: MessageId) -> Result<Option<String>, Error> {
    Ok(connection
        .prepare_cached(
            "SELECT blob_hash FROM messages WHERE id = ?1
                 AND EXISTS (SELECT 1 FROM headers_only WHERE message_id = ?1)",
        )?
        .query_row([message.0], |row| row.get(0))
        .optional()?)
}

/// Replaces the envelope columns of a message's row.
fn replace_envelope(
    connection: &Connection,
    message: MessageId,
    envelope: &Envelope,
) -> Result<(), Error> {
    connection
        .prepare_cached(
            "UPDATE messages SET subject = ?2, from_header = ?3, to_header = ?4, cc_header = ?5,
                 sent_at = ?6, message_id_header = ?7, in_reply_to = ?8, references_header = ?9
             WHERE id = ?1",
        )?
        .execute(params![
            message.0,
            envelope.subject,
            envelope.from,
            envelope.to,
            envelope.cc,
            envelope.date,
            envelope.message_id,
            envelope.in_reply_to,
            envelope.references,
        ])?;
    Ok(())
}

/// Writes the message's full-text entry again with `body` as its body text (the other columns
/// from its row).
pub(crate) fn reindex(
    connection: &Connection,
    message: MessageId,
    body: &str,
) -> Result<(), Error> {
    let (subject, from, to, cc): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = connection
        .prepare_cached(
            "SELECT subject, from_header, to_header, cc_header FROM messages WHERE id = ?1",
        )?
        .query_row([message.0], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
    let recipients = [to.as_deref(), cc.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    connection
        .prepare_cached("DELETE FROM message_search WHERE rowid = ?1")?
        .execute([message.0])?;
    connection
        .prepare_cached(
            "INSERT INTO message_search (rowid, subject, sender, recipients, body)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![message.0, subject, from, recipients, body])?;
    Ok(())
}
