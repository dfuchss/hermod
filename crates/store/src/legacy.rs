//! Stand-ins of IMAP mail too large to download as Hermod stored them before schema version 4:
//! the message's header without its content fields, then a plain text note, marked by a last
//! header field `X-Hermod-Too-Large: <size on the server>`, stored like whole mail. The mark
//! was in the message, so a sender could forge it; since version 4 such mail is marked in the
//! store (`headers_only.manual`). Step 4 turns the stand-ins Hermod made into such rows.
//!
//! A stored message counts as one only if all of this holds: it lies in a mailbox synced from
//! an IMAP server (one with a UIDVALIDITY; POP3 and local mail never had stand-ins), it is no
//! POP3 download, its row's size is that of its bytes (a stand-in's row had the stand-in's
//! size), its header ends in exactly the four fields Hermod wrote with no other content field
//! or mark before them, the size in the mark is above the old limit, and the text after the
//! header is exactly the note Hermod wrote for that size. Should a sender have forged all of
//! that, the message becomes a row to download by hand, and downloading it fetches the
//! server's message under its UID (with the stored Message-ID): nothing is lost or made up.

use crate::blobs::BlobStore;
use hermod_core::MessageId;
use rusqlite::{Transaction, params};
use rusqlite_migration::{HookError, HookResult};
use std::path::Path;

/// The old download limit (`hermod_imap::MAX_MESSAGE_BYTES` then): every stand-in's size was
/// above it.
const OLD_LIMIT: u64 = 64 * 1024 * 1024;

/// A stand-in is a header and a short note: a larger row is none.
const MAX_STAND_IN: i64 = 1024 * 1024;

/// How every note of a stand-in ends ([`note`]).
const NOTE_END: &[u8] = b"open it in your provider's webmail or another mail app.\r\n";

/// The fields Hermod ended a stand-in's header with, before the mark.
const CONTENT_FIELDS: [&[u8]; 3] = [
    b"MIME-Version: 1.0\r\n",
    b"Content-Type: text/plain; charset=utf-8\r\n",
    b"Content-Transfer-Encoding: 8bit\r\n",
];

/// Turns the stand-ins Hermod stored before version 4 into rows stored by their header only,
/// to download by hand: the row's size becomes the size on the server, and the note leaves the
/// full-text index. A stand-in whose blob is missing or damaged stays as it is. Only the
/// blobs that end like a stand-in's note are read whole.
pub(crate) fn convert_stand_ins(transaction: &Transaction<'_>, blobs: Option<&Path>) -> HookResult {
    let Some(root) = blobs else {
        return Ok(());
    };
    let blobs = BlobStore::at(root.to_owned());
    let candidates: Vec<(i64, String, i64)> = transaction
        .prepare(
            "SELECT messages.id, blob_hash, size FROM messages
             JOIN mailboxes ON mailboxes.id = messages.mailbox_id
             WHERE mailboxes.uidvalidity IS NOT NULL AND has_attachments = 0 AND size <= ?1
                 AND NOT EXISTS (SELECT 1 FROM headers_only WHERE message_id = messages.id)
                 AND NOT EXISTS (SELECT 1 FROM pop_messages WHERE message_id = messages.id)",
        )?
        .query_map([MAX_STAND_IN], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    for (id, hash, size) in candidates {
        // Most candidates are ordinary mail: only their last bytes are read.
        if !blobs.ends_with(&hash, NOTE_END).unwrap_or(false) {
            continue;
        }
        let Ok(bytes) = blobs.read(&hash) else {
            continue;
        };
        if usize::try_from(size).ok() != Some(bytes.len()) {
            continue;
        }
        let Some(server_size) = stand_in_size(&bytes) else {
            continue;
        };
        let server_size = i64::try_from(server_size).map_err(|_| hook_error("size"))?;
        transaction.execute(
            "UPDATE messages SET size = ?2 WHERE id = ?1",
            params![id, server_size],
        )?;
        transaction.execute(
            "INSERT INTO headers_only (message_id, stored_size, manual) VALUES (?1, ?2, 1)",
            params![id, size],
        )?;
        crate::partial::reindex(transaction, MessageId(id), "")
            .map_err(|error| hook_error(&error.to_string()))?;
    }
    Ok(())
}

fn hook_error(reason: &str) -> HookError {
    HookError::Hook(format!(
        "turning old stand-ins into rows to download: {reason}"
    ))
}

/// The size on the server named in `stored` if it is a stand-in exactly as Hermod made it
/// (see the module docs); None otherwise.
pub(crate) fn stand_in_size(stored: &[u8]) -> Option<u64> {
    let (fields, body) = header_fields(stored)?;
    let [rest @ .., version, content_type, encoding, mark] = fields.as_slice() else {
        return None;
    };
    if [*version, *content_type, *encoding] != CONTENT_FIELDS {
        return None;
    }
    if rest.iter().any(|field| is_content_or_mark(field)) {
        return None;
    }
    let digits = mark
        .strip_prefix(b"X-Hermod-Too-Large: ")?
        .strip_suffix(b"\r\n")?;
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let size: u64 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    (size > OLD_LIMIT && body == note(size).as_bytes()).then_some(size)
}

/// The note Hermod wrote below the header of a stand-in of `size` bytes.
fn note(size: u64) -> String {
    let megabytes = size.div_ceil(1_000_000);
    let limit = OLD_LIMIT / 1_000_000;
    format!(
        "Too large to download ({megabytes} MB).\r\n\
         \r\n\
         Hermod downloads messages of up to {limit} MB. This one stays on the server: \
         open it in your provider's webmail or another mail app.\r\n"
    )
}

/// The header fields of `message` (folded lines joined, line ends kept) and what follows the
/// blank line after them; None without that blank line.
fn header_fields(message: &[u8]) -> Option<(Vec<&[u8]>, &[u8])> {
    let mut fields: Vec<&[u8]> = Vec::new();
    let mut start = 0;
    for line in message.split_inclusive(|byte| *byte == b'\n') {
        let end = start + line.len();
        if line == b"\r\n" {
            return Some((fields, &message[end..]));
        }
        match (line.first(), fields.last_mut()) {
            (Some(b' ' | b'\t'), Some(last)) => {
                *last = &message[end - line.len() - last.len()..end];
            }
            _ => fields.push(line),
        }
        start = end;
    }
    None
}

/// Whether `field` describes content or is one of Hermod's marks.
fn is_content_or_mark(field: &[u8]) -> bool {
    let name = field.split(|byte| *byte == b':').next().unwrap_or_default();
    let name = String::from_utf8_lossy(name).trim().to_ascii_lowercase();
    name.starts_with("content-")
        || name == "mime-version"
        || name == "x-hermod-too-large"
        || name == "x-hermod-headers-only"
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in as Hermod made it before schema version 4.
    pub(super) fn old_stand_in(header: &str, size: u64) -> Vec<u8> {
        format!(
            "{header}MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\
             Content-Transfer-Encoding: 8bit\r\nX-Hermod-Too-Large: {size}\r\n\r\n{}",
            note(size)
        )
        .into_bytes()
    }

    #[test]
    fn only_a_stand_in_as_hermod_made_it_counts() {
        let header = "From: Ann <ann@example.org>\r\nSubject: Holiday\r\n photos\r\n";
        let stand_in = old_stand_in(header, 150_000_000);
        assert_eq!(stand_in_size(&stand_in), Some(150_000_000));
        let text = String::from_utf8(stand_in).unwrap();

        // A mail that ends its header with the mark, but has a body of its own.
        let crafted = text.replace("Too large to download (150 MB)", "Hi, see attached");
        assert_eq!(stand_in_size(crafted.as_bytes()), None);
        // Another content field before the ones Hermod wrote.
        let typed = text.replace("Subject:", "Content-Type: text/html\r\nSubject:");
        assert_eq!(stand_in_size(typed.as_bytes()), None);
        // A size within the old limit, or one the note does not match.
        let small = String::from_utf8(old_stand_in(header, 1_000)).unwrap();
        assert_eq!(stand_in_size(small.as_bytes()), None);
        let other = text.replace(
            "X-Hermod-Too-Large: 150000000",
            "X-Hermod-Too-Large: 160000000",
        );
        assert_eq!(stand_in_size(other.as_bytes()), None);
        // The mark not last.
        let moved = text.replace("\r\n\r\nToo large", "\r\nX-Note: 1\r\n\r\nToo large");
        assert_eq!(stand_in_size(moved.as_bytes()), None);
        assert_eq!(stand_in_size(b"Subject: x\r\n\r\nbody"), None);
        assert!(note(150_000_000).as_bytes().ends_with(NOTE_END));
    }
}

#[cfg(test)]
mod migration_tests {
    use super::tests::old_stand_in;
    use super::*;
    use crate::{PartialState, Store};
    use hermod_core::AccountId;
    use rusqlite::Connection;

    /// Inserts a message row of `raw` (its blob too) into `mailbox`; returns its id.
    fn insert(
        connection: &Connection,
        blobs: &BlobStore,
        mailbox: i64,
        uid: u32,
        raw: &[u8],
    ) -> i64 {
        let hash = blobs.write(raw).unwrap();
        connection
            .query_row(
                "INSERT INTO messages (mailbox_id, uid, blob_hash, flags, internal_date, size,
                 subject) VALUES (?1, ?2, ?3, '', 1700000000, ?4, 'old') RETURNING id",
                params![mailbox, uid, hash, raw.len()],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// A store of version 3 with an old stand-in, a mail forging its mark, and the same
    /// stand-in bytes in a local (POP3) mailbox: only the first becomes a row to download.
    #[test]
    fn old_stand_ins_become_rows_to_download_by_hand() {
        let data_dir = tempfile::TempDir::new().unwrap();
        let blobs = BlobStore::open(data_dir.path().join("blobs")).unwrap();
        let mut connection = Connection::open(data_dir.path().join("index.sqlite")).unwrap();
        connection
            .pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .unwrap();
        crate::migrations::migrations()
            .to_version(&mut connection, 3)
            .unwrap();
        connection
            .execute_batch(
                "INSERT INTO accounts (id) VALUES ('work');
                 INSERT INTO mailboxes (id, account_id, name, uidvalidity) VALUES (1, 'work', 'INBOX', 7);
                 INSERT INTO mailboxes (id, account_id, name) VALUES (2, 'work', 'Local');",
            )
            .unwrap();
        let stand_in = old_stand_in("Subject: Holiday photos\r\n", 150_000_000);
        let crafted = String::from_utf8(stand_in.clone())
            .unwrap()
            .replace("Too large to download (150 MB).", "Hello there.");
        let converted = insert(&connection, &blobs, 1, 1, &stand_in);
        let forged = insert(&connection, &blobs, 1, 2, crafted.as_bytes());
        let local = insert(&connection, &blobs, 2, 1, &stand_in);
        drop(connection);

        let store = Store::open(data_dir.path()).unwrap();
        assert_eq!(
            store.partial_state(MessageId(converted)).unwrap(),
            Some(PartialState {
                server_size: 150_000_000,
                manual: true,
            })
        );
        assert_eq!(store.partial_state(MessageId(forged)).unwrap(), None);
        assert_eq!(store.partial_state(MessageId(local)).unwrap(), None);
        assert_eq!(
            store.message_summary(MessageId(converted)).unwrap().size,
            150_000_000
        );
        // Not missing for the fill-in, which never downloads it.
        assert_eq!(
            store
                .missing_bodies(hermod_core::MailboxId(1), 0, u64::MAX, 10)
                .unwrap()
                .len(),
            0
        );
        let account = AccountId::new("work").unwrap();
        assert_eq!(store.storage_use(&account).unwrap().headers_only, 1);
    }
}
