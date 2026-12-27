//! Offline mail store of Hermod: raw RFC 822 messages as content-addressed blobs plus a SQLite
//! index.
//!
//! Layout of the data directory: `index.sqlite` (WAL mode) and `blobs/ab/cdef…`, named by the
//! BLAKE3 hash of the raw message. SQLite is the source of truth for flags and sync state.
//!
//! The API is synchronous (rusqlite); async callers run it via `spawn_blocking`.
//!
//! The full-text index sees exactly the body text the caller passes to [`Store::insert_messages`];
//! the store does not parse MIME. Callers must never pass decrypted plaintext of encrypted mail.
//!
//! # Schema changes after the v1 freeze are append-only migrations
//!
//! `schema_v1.sql` is the frozen baseline (since 2026-12-11) and is never edited again: every
//! schema change is a new step appended in `migrations.rs`, with a frozen dump and a fixture
//! store of each version under `tests/fixtures` (the module docs of `migrations.rs` say how).
//! [`Store::open`] refuses a database that is not a Hermod store ([`Error::ForeignDatabase`]),
//! one of a development build from before the freeze ([`Error::PreFreezeStore`]), one made by
//! a newer Hermod ([`Error::NewerSchema`]; never downgraded), and one whose schema
//! differs from what the steps build for its version ([`Error::SchemaMismatch`]), before it
//! writes anything to it.

mod autocrypt;
mod blobs;
mod calendar;
mod contacts;
mod dav_collections;
mod folders;
mod legacy;
mod local;
mod migrations;
mod outbox;
mod partial;
mod pins;
mod preferences;
mod private;
mod queue;
mod remote_images;
mod search;
mod sort;
mod transfer;

pub use autocrypt::{AutocryptKey, AutocryptPeer};
use blobs::BlobStore;
pub use blobs::{DOWNLOAD_SPACE_MARGIN, MAX_WHOLE_READ, blob_hash};
pub use calendar::{
    AgendaEntry, AgendaRange, EventChanges, NewEvent, Occurrence, StoredCalendar, StoredEvent,
};
pub use contacts::{
    ContactChanges, ContactEntry, ContactFields, ContactMatch, NewContact, StoredAddressBook,
    StoredContact,
};
pub use dav_collections::{CollectionKind, ListedCollection};
use hermod_core::{AccountId, Flags, MailboxId, MessageId, ModSeq, Uid, UidValidity};
pub use local::{NewLocalMail, PopOrigin, PopRecord, PopSkip};
pub use outbox::{
    DurableBlob, NewOutgoing, OutboxState, OutgoingEntry, ServerCopy, StoredDraft, TakenOutgoing,
};
pub use partial::{
    BodyCriteria, DroppableBody, FileBody, MissingBody, NewBody, PartialState, StorageUse,
};
pub use preferences::HtmlScope;
pub use queue::{Batch, NewOperation, NextOperation, QueuedOperation};
pub use remote_images::RemoteImageSender;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
pub use search::{SearchCriteria, SearchCursor, SearchHits, SearchOrder, SearchScope};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The condition on `blob_candidates.hash` that no message, outgoing mail, draft or queued
/// import refers to the blob any more.
macro_rules! unreferenced_candidate {
    () => {
        "NOT EXISTS (SELECT 1 FROM messages WHERE blob_hash = hash)
         AND NOT EXISTS (SELECT 1 FROM outbox WHERE blob_hash = hash)
         AND NOT EXISTS (SELECT 1 FROM drafts WHERE blob_hash = hash)
         AND NOT EXISTS (SELECT 1 FROM operations WHERE target = 'blob:' || hash)"
    };
}
pub use sort::KeptMessages;
pub use transfer::{ExportedMessage, imported_blob_target};

/// Everything that can go wrong in the store.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("schema migration failed: {0}")]
    Migration(#[from] rusqlite_migration::Error),
    /// Another process (a second app window, the CLI) has the store open.
    #[error("the mail store in {0} is in use by another Hermod process; close it first")]
    InUse(PathBuf),
    /// The store's schema differs from what this version builds for its schema version (it was
    /// changed by hand, or by a development build). It is left as it is.
    #[error(
        "the mail store in {0} has a schema this version of Hermod does not build (changed by \
         hand or by a development build); it was left unchanged. Restore a backup, or move \
         that directory away to start over: mail on the servers is fetched again, but local \
         mail, drafts and unsent mail in it are not"
    )]
    SchemaMismatch(PathBuf),
    /// The store was made by a newer version of Hermod; it is never downgraded.
    #[error(
        "the mail store in {path} was made by a newer version of Hermod (schema version \
         {found}; this version knows up to {supported}); it was left unchanged. Update Hermod"
    )]
    NewerSchema {
        path: PathBuf,
        found: usize,
        supported: usize,
    },
    /// `index.sqlite` in the data directory is not a Hermod store (another application's
    /// database, or no SQLite database at all).
    #[error(
        "{0} holds an index.sqlite that is not a Hermod mail store; it was left unchanged. \
         Move it away or choose another data directory"
    )]
    ForeignDatabase(PathBuf),
    /// The store was made by a development build from before the schema was frozen
    /// (2026-12-11): it has no `application_id`, and its schema is not migrated.
    #[error(
        "the mail store in {0} was made by a development build of Hermod from before its \
         schema was frozen, and this version cannot use it; it was left unchanged. Quit \
         Hermod, move that directory away (or delete it) and start Hermod again: mail on the \
         servers is fetched again, but local mail (POP3, local folders), drafts and unsent \
         mail in it are not"
    )]
    PreFreezeStore(PathBuf),
    /// A search the store refuses to run, and why (too long, too many terms).
    #[error("invalid search: {0}")]
    InvalidSearch(String),
    #[error("invalid blob hash {0:?}")]
    InvalidBlobHash(String),
    /// The blob is gone or damaged (it is not synced to disk); fetch the message again.
    #[error("blob {0} is missing or damaged")]
    MissingBlob(String),
    /// The blob is larger than [`MAX_WHOLE_READ`] (mail downloaded by hand): it is not read
    /// into memory whole; read its start ([`Store::raw_message_start`]) or stream it
    /// ([`Store::message_file`]).
    #[error("blob {0} is too large to read whole")]
    TooLargeToRead(String),
    /// The disk has too little free space for a download by hand ([`Store::download_file`]).
    #[error(
        "not enough free disk space to download the message: it needs {} MB, {} MB are free",
        .needed.div_ceil(1_000_000),
        .free / 1_000_000
    )]
    NotEnoughSpace { needed: u64, free: u64 },
    /// The disk has too little free space to compact the database ([`Store::compact`]).
    #[error(
        "not enough free disk space to compact the database: it needs about {} MB, {} MB are free",
        .needed.div_ceil(1_000_000),
        .free / 1_000_000
    )]
    CompactNeedsSpace { needed: u64, free: u64 },
    #[error("unknown mailbox {0}")]
    UnknownMailbox(MailboxId),
    #[error("unknown message {0}")]
    UnknownMessage(MessageId),
    #[error("no message with UID {uid} in mailbox {mailbox}")]
    UnknownUid { mailbox: MailboxId, uid: Uid },
    #[error("no queued change {0}")]
    UnknownOperation(i64),
    #[error("no outgoing message {0}")]
    UnknownOutgoing(i64),
    #[error("no draft {0}")]
    UnknownDraft(i64),
    #[error("unknown address book {0:?}")]
    UnknownAddressBook(hermod_core::contacts::AddressBookId),
    #[error("the store has no Local address book")]
    NoLocalAddressBook,
    #[error("unknown contact {0:?}")]
    UnknownContact(hermod_core::contacts::ContactId),
    #[error("unknown calendar {0:?}")]
    UnknownCalendar(hermod_core::calendar::CalendarId),
    #[error("unknown event {0:?}")]
    UnknownEvent(hermod_core::calendar::EventId),
}

/// Envelope fields of a message, as the caller parsed them from the headers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Envelope {
    pub subject: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub cc: Option<String>,
    /// `Date` header as Unix seconds.
    pub date: Option<i64>,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
}

/// A message fetched from the server, to be stored.
#[derive(Debug, Clone)]
pub struct NewMessage<'a> {
    pub uid: Uid,
    pub flags: Flags,
    /// IMAP INTERNALDATE as Unix seconds; messages are listed newest first by it.
    pub internal_date: i64,
    pub envelope: Envelope,
    /// The raw RFC 822 message.
    pub raw: &'a [u8],
    /// Plain body text for the full-text index. Never decrypted plaintext.
    pub body_text: &'a str,
    pub has_attachments: bool,
}

/// A stored message as listed in a mailbox (without the raw bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSummary {
    pub id: MessageId,
    pub uid: Uid,
    pub flags: Flags,
    pub internal_date: i64,
    pub size: u64,
    pub envelope: Envelope,
    pub has_attachments: bool,
    /// Where the message is listed: where a pending move puts it, else where it is.
    pub mailbox: MailboxId,
}

/// What the last sync of a mailbox knew about the server state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncState {
    pub uid_validity: Option<UidValidity>,
    /// The server's HIGHESTMODSEQ. A POP3 account's local Inbox has no server state; there it
    /// is the newest message id the last completed poll handled (see
    /// [`Store::pop_downloads_after`]). That is safe as local mail is never synced or replayed
    /// against an IMAP server (an account cannot change its protocol), and kept in this column
    /// rather than a new one (a migration for one cursor) or `downloaded_at` (clock based).
    /// Read it as a modseq only for IMAP mailboxes.
    pub highest_modseq: Option<ModSeq>,
    /// The first UID the last completed sync had not seen: messages stored from it on came
    /// later (see [`Store::messages_from_uid`]).
    pub uid_next: Option<Uid>,
    /// Unix seconds of the last completed sync.
    pub last_synced_at: Option<i64>,
}

/// A mailbox as stored, with the number of messages in the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMailbox {
    pub id: MailboxId,
    /// Name as the server sent it (modified UTF-7).
    pub name: String,
    pub delimiter: Option<String>,
    /// RFC 6154 special use as LIST announced it, e.g. `\\Trash`.
    pub special_use: Option<String>,
    /// Messages in the index, without the hidden ones.
    pub message_count: u64,
    /// Of those, the ones without `\\Seen`.
    pub unread_count: u64,
}

/// Where a stored message lives on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageLocation {
    pub account: AccountId,
    pub mailbox: MailboxId,
    pub mailbox_name: String,
    pub uid: Uid,
}

/// What a local change of a message needs to know about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageState {
    pub location: MessageLocation,
    pub flags: Flags,
    pub uid_validity: Option<UidValidity>,
    /// The modseq the stored flags are known to be current at: the larger of the message's own
    /// (after a change Hermod stored) and the mailbox's HIGHESTMODSEQ. The latter says nothing
    /// about a message the last completed sync did not cover (its UID is at or past the UIDNEXT
    /// recorded then: moved here or downloaded since), whose modseq on the server is higher.
    /// None if neither is known, as without CONDSTORE.
    /// Meaningless for local (POP3) mail, whose Inbox keeps a poll cursor in that column (see
    /// [`SyncState::highest_modseq`]): only changes queued for an IMAP server read it.
    pub known_modseq: Option<ModSeq>,
    /// Where a pending local move lists it (see [`Store::set_pending_mailbox`]).
    pub pending_mailbox: Option<MailboxId>,
}

/// What [`Store::compact`] did: the bytes the database files (`index.sqlite` and its WAL)
/// took before and after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Compacted {
    pub before_bytes: u64,
    pub after_bytes: u64,
}

/// The offline mail store of one data directory.
///
/// [`Store::open`] gives the one writing connection; [`Store::reader`] gives read-only
/// connections beside it (SQLite's WAL lets them read while it writes), so listing and
/// reading mail never waits for a long sync transaction. A reader's write methods fail.
pub struct Store {
    connection: Connection,
    blobs: BlobStore,
    /// The data directory, for [`Store::reader`].
    data_dir: PathBuf,
    /// Held while the store (or one of its readers) is open: one process at a time works on
    /// it (two would replay the same queued changes twice).
    lock: Arc<std::fs::File>,
}

/// The exclusive lock on a data directory (`hermod.lock`): one process works on it at a time.
/// Held by every [`Store`] on it; taken alone to keep other processes out of a folder while
/// it is prepared, then handed to [`Store::open_locked`].
#[derive(Debug, Clone)]
pub struct DataDirLock(Arc<std::fs::File>);

impl DataDirLock {
    /// Takes the lock on `data_dir` (made, for the user alone, if missing). A taken lock is
    /// tried again for two seconds; then [`Error::InUse`].
    pub fn take(data_dir: &Path) -> Result<Self, Error> {
        lock_data_dir(data_dir).map(|lock| Self(Arc::new(lock)))
    }
}

/// Takes the exclusive lock on `data_dir` (std's advisory file lock: flock on Unix,
/// `LockFileEx` on Windows; released by the OS when the process ends, even on a crash).
fn lock_data_dir(data_dir: &Path) -> Result<std::fs::File, Error> {
    let io_error = |source| Error::Io {
        path: data_dir.to_owned(),
        source,
    };
    private::dir(data_dir).map_err(io_error)?;
    let lock = private::open_file(&data_dir.join("hermod.lock")).map_err(io_error)?;
    // A lock just released can look taken for a moment: a child process forked meanwhile (by
    // any thread, e.g. to run gpg) shares the lock until it executes its program. So a taken
    // lock is tried again for a while before the store counts as in use.
    for _ in 0..LOCK_ATTEMPTS {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(LOCK_RETRY_PAUSE),
            Err(std::fs::TryLockError::Error(source)) => return Err(io_error(source)),
        }
    }
    Err(Error::InUse(data_dir.to_owned()))
}

/// Whether `data_dir` holds a Hermod store: an `index.sqlite` whose header carries Hermod's
/// `application_id`. Reads only the file's first 100 bytes, so it neither locks nor changes
/// anything; [`Store::open`] is the full check. A store whose `application_id` is still only
/// in its WAL (a new one never closed) does not count.
pub fn holds_store(data_dir: &Path) -> bool {
    use std::io::Read;
    let mut header = [0_u8; 100];
    let read = std::fs::File::open(data_dir.join("index.sqlite"))
        .and_then(|mut file| file.read_exact(&mut header));
    read.is_ok()
        && header.starts_with(b"SQLite format 3\0")
        && header[68..72] == migrations::APPLICATION_ID.to_be_bytes()
}

/// Makes the directory `path` (and missing parents) for the user alone, as the data
/// directory is made (`0700` on Unix), and tightens it if it was there.
pub fn private_dir(path: &Path) -> std::io::Result<()> {
    private::dir(path)
}

/// Makes the database file private before SQLite opens it, and tightens its WAL and shared
/// memory files (SQLite gives new ones the database file's permissions).
fn private_database(data_dir: &Path) -> Result<(), Error> {
    let database = data_dir.join("index.sqlite");
    let io_error = |path: &Path| {
        let path = path.to_owned();
        move |source| Error::Io { path, source }
    };
    private::open_file(&database).map_err(io_error(&database))?;
    for companion in ["index.sqlite-wal", "index.sqlite-shm"] {
        let path = data_dir.join(companion);
        private::tighten_file(&path).map_err(io_error(&path))?;
    }
    Ok(())
}

/// The size (bytes) a checkpoint truncates the WAL to.
const WAL_SIZE_LIMIT: i64 = 32 * 1024 * 1024;

/// How often and how far apart a taken lock is tried (two seconds in all).
const LOCK_ATTEMPTS: u32 = 200;
const LOCK_RETRY_PAUSE: Duration = Duration::from_millis(10);

const SUMMARY_COLUMNS: &str = "id, uid, flags, internal_date, size, subject, from_header, \
     to_header, cc_header, sent_at, message_id_header, in_reply_to, references_header, has_attachments, \
     coalesce(pending_mailbox_id, mailbox_id)";

impl Store {
    /// Opens the store in `data_dir` (created if missing) and migrates its schema.
    pub fn open(data_dir: &Path) -> Result<Self, Error> {
        Self::open_locked(data_dir, DataDirLock::take(data_dir)?)
    }

    /// Opens the store in `data_dir` as [`Self::open`] does, under `lock`, taken on
    /// `data_dir` already (taking it again would find it taken).
    pub fn open_locked(data_dir: &Path, lock: DataDirLock) -> Result<Self, Error> {
        let blobs = BlobStore::open(data_dir.join("blobs"))?;
        blobs.make_private()?;
        private_database(data_dir)?;
        let mut connection = Connection::open(data_dir.join("index.sqlite"))?;
        connection.busy_timeout(Duration::from_secs(5))?;
        // Before anything below writes to the file.
        migrations::check_identity(&connection, data_dir)?;
        // These two only take effect before the first table is created (a new store); the
        // schema guard checks them.
        connection.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        connection.pragma_update(None, "encoding", "UTF-8")?;
        connection
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
        // WAL: a commit is safe from a crash of the process, and only the outbox's (see
        // `Store::durably`) is synced to disk at once.
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        // A large sync can grow the WAL far; a checkpoint truncates it back to this.
        connection.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT)?;
        // Deleted rows are overwritten, not left in free space: a plaintext draft replaced by
        // its sealed state must not stay readable in the file. (The full-text indexes cannot,
        // see `schema_v1.sql`.)
        connection.pragma_update(None, "secure_delete", true)?;
        // Turns foreign keys on once the schema is current.
        migrations::migrate(&mut connection, data_dir)?;
        Ok(Self {
            connection,
            blobs,
            data_dir: data_dir.to_owned(),
            lock: lock.0,
        })
    }

    /// The data directory of the store.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// A read-only connection to the same store, for queries that must not wait behind the
    /// writer (listing, reading, searching). It sees every transaction committed before each
    /// of its queries. Only open it from a store that [`Self::open`] migrated: it neither
    /// migrates nor checks the schema itself. Blob collection only deletes blobs no row
    /// references (all blob writes, row changes and collections run on the one writer), so the
    /// blob of a message that exists is never taken; only a reader racing the removal of the
    /// message itself can get [`Error::MissingBlob`], as for a damaged blob.
    pub fn reader(&self) -> Result<Self, Error> {
        let connection = Connection::open_with_flags(
            self.data_dir.join("index.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "query_only", true)?;
        // The writer's settings that also shape reads.
        connection.pragma_update(None, "foreign_keys", true)?;
        Ok(Self {
            connection,
            blobs: BlobStore::open(self.data_dir.join("blobs"))?,
            data_dir: self.data_dir.clone(),
            lock: Arc::clone(&self.lock),
        })
    }

    /// Copies the WAL into the database and empties it, so the old page images it keeps
    /// (rows deleted since, such as a plaintext draft) are gone; deleted content in the
    /// database itself is overwritten ([`Self::open`] turns `secure_delete` on).
    pub fn scrub_wal(&self) -> Result<(), Error> {
        // A reader that holds the WAL leaves it as it is; the next scrub empties it.
        self.connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    /// Merges the full-text index of mail into one segment, so the words of removed messages
    /// (which a contentless index otherwise keeps in its segments until FTS5 merges them) are
    /// gone; with `secure_delete` the freed pages are overwritten, and [`Self::scrub_wal`]
    /// then empties the WAL that holds their old images. Rewrites the whole index, so its cost
    /// grows with the mail stored (seconds for a large store): only for words that must not
    /// stay, such as those of a plaintext draft now sealed.
    pub fn purge_search_index(&self) -> Result<(), Error> {
        self.connection.execute(
            "INSERT INTO message_search (message_search) VALUES ('optimize')",
            [],
        )?;
        Ok(())
    }

    /// What `index.sqlite` and its WAL take on disk, in bytes.
    pub fn file_bytes(&self) -> Result<u64, Error> {
        let size = |name: &str| -> Result<u64, Error> {
            let path = self.data_dir.join(name);
            match std::fs::metadata(&path) {
                Ok(metadata) => Ok(metadata.len()),
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(0),
                Err(source) => Err(Error::Io { path, source }),
            }
        };
        Ok(size("index.sqlite")? + size("index.sqlite-wal")?)
    }

    /// Shrinks the database file and drops what deleted mail leaves in it: merges the
    /// full-text indexes (a contentless index keeps the words of deleted rows in its segments
    /// until they are merged), empties the WAL, rebuilds the file without its free pages
    /// (`VACUUM`) and empties the WAL again. The disk needs room for a second copy of the
    /// database ([`Error::CompactNeedsSpace`], checked first). Runs on this connection, so
    /// nothing else is open on it; the caller holds the writer, so no change waits half-done
    /// (readers may stay open: in WAL mode they neither block nor are blocked, and a reader
    /// that holds the WAL only leaves part of it for the next checkpoint). Cost grows with
    /// the store (a minute for a large one).
    pub fn compact(&self) -> Result<Compacted, Error> {
        let before_bytes = self.file_bytes()?;
        // The rebuilt copy is written to the WAL (and a temporary file) beside the old file.
        let needed = before_bytes.saturating_mul(2);
        let free = fs4::available_space(&self.data_dir).map_err(|source| Error::Io {
            path: self.data_dir.clone(),
            source,
        })?;
        if free < needed {
            return Err(Error::CompactNeedsSpace { needed, free });
        }
        for table in ["message_search", "contact_search"] {
            self.connection.execute(
                &format!("INSERT INTO {table} ({table}) VALUES ('optimize')"),
                [],
            )?;
        }
        self.scrub_wal()?;
        self.connection.execute_batch("VACUUM")?;
        self.scrub_wal()?;
        Ok(Compacted {
            before_bytes,
            after_bytes: self.file_bytes()?,
        })
    }

    /// A hash of the store's schema and its version (see [`Error::SchemaMismatch`]).
    pub fn schema_fingerprint(&self) -> Result<String, Error> {
        migrations::fingerprint(&self.connection)
    }

    /// Deletes the account and everything stored for it (mailboxes, messages, queued changes,
    /// outgoing mail, drafts, address books, calendars). Its blobs become candidates for
    /// [`Self::gc_blobs`].
    pub fn remove_account(&self, account: &AccountId) -> Result<(), Error> {
        self.connection
            .execute("DELETE FROM accounts WHERE id = ?1", [account.to_string()])?;
        Ok(())
    }

    /// How many messages the account has stored (also hidden ones).
    pub fn account_message_count(&self, account: &AccountId) -> Result<u64, Error> {
        Ok(self.connection.query_row(
            "SELECT count(*) FROM messages
             WHERE mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ?1)",
            [account.to_string()],
            |row| row.get(0),
        )?)
    }

    /// Deletes up to `limit` of the account's messages in one transaction and returns how many
    /// (0: none are left). Removing an account in such batches keeps the store free for other
    /// work between them; [`Self::remove_account`] then deletes the rest. The blobs become
    /// candidates for [`Self::gc_blobs`] as with any deleted message.
    pub fn remove_account_messages(
        &self,
        account: &AccountId,
        limit: usize,
    ) -> Result<usize, Error> {
        Ok(self.connection.execute(
            "DELETE FROM messages WHERE id IN (
                 SELECT messages.id FROM messages
                 JOIN mailboxes ON mailboxes.id = messages.mailbox_id
                 WHERE mailboxes.account_id = ?1 LIMIT ?2)",
            params![
                account.to_string(),
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
        )?)
    }

    /// Forgets what the account's server had, as it now points at another server or user: its
    /// mailboxes with their messages, where drafts were copied to, and the queued changes except
    /// those of `kept_kind` (changes tied to no mailbox, such as saving a draft). Outgoing mail
    /// and drafts stay, as they may exist nowhere else. Blobs stay until [`Self::gc_blobs`].
    pub fn forget_server_state(
        &mut self,
        account: &AccountId,
        kept_kind: &str,
    ) -> Result<(), Error> {
        let account = account.to_string();
        let transaction = self.connection.transaction()?;
        transaction.execute("DELETE FROM mailboxes WHERE account_id = ?1", [&account])?;
        transaction.execute(
            "DELETE FROM operations WHERE account_id = ?1 AND kind != ?2",
            params![account, kept_kind],
        )?;
        transaction.execute(
            "UPDATE drafts SET server_mailbox_id = NULL, server_uid = NULL,
                 server_uid_validity = NULL, server_revision = NULL
             WHERE account_id = ?1",
            [&account],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn upsert_account(&self, account: &AccountId) -> Result<(), Error> {
        self.connection.execute(
            "INSERT INTO accounts (id) VALUES (?1) ON CONFLICT DO NOTHING",
            [account.to_string()],
        )?;
        Ok(())
    }

    /// Creates the mailbox `name` of `account` or updates its delimiter; returns its id.
    pub fn upsert_mailbox(
        &self,
        account: &AccountId,
        name: &str,
        delimiter: Option<char>,
    ) -> Result<MailboxId, Error> {
        let id = self.connection.query_row(
            "INSERT INTO mailboxes (account_id, name, delimiter) VALUES (?1, ?2, ?3)
             ON CONFLICT (account_id, name) DO UPDATE SET delimiter = excluded.delimiter
             RETURNING id",
            params![account.to_string(), name, delimiter.map(String::from)],
            |row| row.get(0),
        )?;
        Ok(MailboxId(id))
    }

    /// The mailboxes of `account`, ordered by name.
    pub fn mailboxes(&self, account: &AccountId) -> Result<Vec<StoredMailbox>, Error> {
        let mut statement = self.connection.prepare_cached(MAILBOXES)?;
        let mailboxes = statement
            .query_map([account.to_string()], |row| {
                Ok(StoredMailbox {
                    id: MailboxId(row.get(0)?),
                    name: row.get(1)?,
                    delimiter: row.get(2)?,
                    special_use: row.get(3)?,
                    message_count: row.get(4)?,
                    unread_count: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(mailboxes)
    }

    /// The stored mailbox `id` (without its counts), None if there is none.
    pub fn mailbox(&self, id: MailboxId) -> Result<Option<(AccountId, String)>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT account_id, name FROM mailboxes WHERE id = ?1",
                [id.0],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
            .and_then(|(account, name)| Some((AccountId::new(account).ok()?, name))))
    }

    /// Records the RFC 6154 special use of a mailbox (`\\Trash`, `\\Sent`, ...).
    pub fn set_special_use(
        &self,
        mailbox: MailboxId,
        special_use: Option<&str>,
    ) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE mailboxes SET special_use = ?2 WHERE id = ?1",
            params![mailbox.0, special_use],
        )?;
        if updated == 0 {
            return Err(Error::UnknownMailbox(mailbox));
        }
        Ok(())
    }

    /// Deletes the mailboxes of `account` whose names are not in `kept_names` (deleted on the
    /// server) with their messages and search entries. Blobs stay until [`Store::gc_blobs`].
    /// Returns how many mailboxes were deleted.
    pub fn remove_mailboxes_except(
        &mut self,
        account: &AccountId,
        kept_names: &[String],
    ) -> Result<usize, Error> {
        let stored = self.mailboxes(account)?;
        let transaction = self.connection.transaction()?;
        let mut removed = 0;
        for mailbox in stored
            .iter()
            .filter(|mailbox| !kept_names.contains(&mailbox.name))
        {
            removed +=
                transaction.execute("DELETE FROM mailboxes WHERE id = ?1", [mailbox.id.0])?;
        }
        transaction.commit()?;
        Ok(removed)
    }

    pub fn sync_state(&self, mailbox: MailboxId) -> Result<SyncState, Error> {
        self.connection
            .query_row(
                "SELECT uidvalidity, highestmodseq, uidnext, last_synced_at
                 FROM mailboxes WHERE id = ?1",
                [mailbox.0],
                |row| {
                    Ok(SyncState {
                        uid_validity: row.get::<_, Option<u32>>(0)?.map(UidValidity),
                        highest_modseq: row.get::<_, Option<u64>>(1)?.map(ModSeq),
                        uid_next: row.get::<_, Option<u32>>(2)?.map(Uid),
                        last_synced_at: row.get(3)?,
                    })
                },
            )
            .optional()?
            .ok_or(Error::UnknownMailbox(mailbox))
    }

    pub fn record_sync_state(&self, mailbox: MailboxId, state: &SyncState) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE mailboxes SET uidvalidity = ?2, highestmodseq = ?3, uidnext = ?4,
             last_synced_at = ?5 WHERE id = ?1",
            params![
                mailbox.0,
                state.uid_validity.map(|validity| validity.0),
                state.highest_modseq.map(|modseq| modseq.0),
                state.uid_next.map(|uid| uid.0),
                state.last_synced_at,
            ],
        )?;
        if updated == 0 {
            return Err(Error::UnknownMailbox(mailbox));
        }
        Ok(())
    }

    /// The server changed UIDVALIDITY: drops the mailbox's message rows (and their search
    /// entries), keeps the blobs for re-use and starts its sync state over with `uid_validity`.
    /// Returns the number of dropped messages.
    pub fn reset_mailbox(
        &mut self,
        mailbox: MailboxId,
        uid_validity: UidValidity,
    ) -> Result<usize, Error> {
        let transaction = self.connection.transaction()?;
        let updated = transaction.execute(
            "UPDATE mailboxes SET uidvalidity = ?2, highestmodseq = NULL, uidnext = NULL
             WHERE id = ?1",
            params![mailbox.0, uid_validity.0],
        )?;
        if updated == 0 {
            return Err(Error::UnknownMailbox(mailbox));
        }
        let dropped =
            transaction.execute("DELETE FROM messages WHERE mailbox_id = ?1", [mailbox.0])?;
        transaction.commit()?;
        Ok(dropped)
    }

    /// Stores one message; see [`Store::insert_messages`].
    pub fn insert_message(
        &mut self,
        mailbox: MailboxId,
        message: &NewMessage<'_>,
    ) -> Result<MessageId, Error> {
        let ids = self.insert_messages(mailbox, std::slice::from_ref(message))?;
        Ok(ids[0])
    }

    /// Stores the messages (blobs first, then all rows in one transaction) and returns their ids
    /// in order. Idempotent: a UID already stored in the mailbox keeps its row and id.
    pub fn insert_messages(
        &mut self,
        mailbox: MailboxId,
        messages: &[NewMessage<'_>],
    ) -> Result<Vec<MessageId>, Error> {
        let hashes = messages
            .iter()
            .map(|message| self.blobs.write(message.raw))
            .collect::<Result<Vec<_>, _>>()?;
        let transaction = self.connection.transaction()?;
        let ids = messages
            .iter()
            .zip(&hashes)
            .map(|(message, hash)| insert_message_row(&transaction, mailbox, message, hash))
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit()?;
        Ok(ids)
    }

    pub fn update_flags(&self, mailbox: MailboxId, uid: Uid, flags: &Flags) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE messages SET flags = ?3 WHERE mailbox_id = ?1 AND uid = ?2",
            params![mailbox.0, uid.0, flags_to_text(flags)],
        )?;
        if updated == 0 {
            return Err(Error::UnknownUid { mailbox, uid });
        }
        Ok(())
    }

    /// Records flags the server confirmed for a change Hermod stored, with the modseq it
    /// reported (kept if None).
    pub fn record_stored_flags(
        &self,
        mailbox: MailboxId,
        uid: Uid,
        flags: &Flags,
        modseq: Option<ModSeq>,
    ) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE messages SET flags = ?3, modseq = coalesce(?4, modseq)
             WHERE mailbox_id = ?1 AND uid = ?2",
            params![
                mailbox.0,
                uid.0,
                flags_to_text(flags),
                modseq.map(|modseq| modseq.0)
            ],
        )?;
        if updated == 0 {
            return Err(Error::UnknownUid { mailbox, uid });
        }
        Ok(())
    }

    /// Records the modseq a sync saw a message's stored flags at. Not while a flag change of the
    /// message waits: it was made before the user saw those flags, so the server wins over it.
    pub fn record_seen_modseq(
        &self,
        mailbox: MailboxId,
        uid: Uid,
        modseq: ModSeq,
    ) -> Result<(), Error> {
        self.connection
            .prepare_cached(
                "UPDATE messages SET modseq = ?3 WHERE mailbox_id = ?1 AND uid = ?2
                 AND NOT EXISTS (SELECT 1 FROM operations
                     WHERE target = 'message:' || messages.id AND kind = 'flags')",
            )?
            .execute(params![mailbox.0, uid.0, modseq.0])?;
        Ok(())
    }

    /// Lists a message in `mailbox` until the server did the move ([`Store::relocate_message`]), or again
    /// where it is (None) if the move failed.
    pub fn set_pending_mailbox(
        &self,
        message: MessageId,
        mailbox: Option<MailboxId>,
    ) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE messages SET pending_mailbox_id = ?2 WHERE id = ?1",
            params![message.0, mailbox.map(|mailbox| mailbox.0)],
        )?;
        if updated == 0 {
            return Err(Error::UnknownMessage(message));
        }
        Ok(())
    }

    /// Hides a message deleted locally (or shows it again if that failed).
    pub fn set_hidden(&self, message: MessageId, hidden: bool) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE messages SET hidden = ?2 WHERE id = ?1",
            params![message.0, hidden],
        )?;
        if updated == 0 {
            return Err(Error::UnknownMessage(message));
        }
        Ok(())
    }

    /// The server moved the message to `mailbox` as `uid` (UIDPLUS told the new UID): the row
    /// moves along and is shown again, so the target need not download it. A row the target
    /// already has for that UID is the same message and gives way. A pending move to `mailbox`
    /// is done; one elsewhere (moved on meanwhile) stays.
    pub fn relocate_message(
        &mut self,
        message: MessageId,
        mailbox: MailboxId,
        uid: Uid,
    ) -> Result<(), Error> {
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "DELETE FROM messages WHERE mailbox_id = ?1 AND uid = ?2 AND id != ?3",
            params![mailbox.0, uid.0, message.0],
        )?;
        let updated = transaction.execute(
            "UPDATE messages SET mailbox_id = ?2, uid = ?3, hidden = 0, modseq = NULL,
                 pending_mailbox_id = nullif(pending_mailbox_id, ?2)
             WHERE id = ?1",
            params![message.0, mailbox.0, uid.0],
        )?;
        if updated == 0 {
            return Err(Error::UnknownMessage(message));
        }
        transaction.commit()?;
        Ok(())
    }

    /// Removes one message (and its search entry); unknown ids are ignored.
    pub fn remove_message(&self, message: MessageId) -> Result<(), Error> {
        self.connection
            .execute("DELETE FROM messages WHERE id = ?1", [message.0])?;
        Ok(())
    }

    /// Where a message is, its flags and the modseq they are current at.
    pub fn message_state(&self, message: MessageId) -> Result<MessageState, Error> {
        let location = self.message_location(message)?;
        let (flags, uid_validity, known_modseq, pending_mailbox) = self.connection.query_row(
            "SELECT flags, uidvalidity,
                    nullif(max(coalesce(modseq, 0),
                        CASE WHEN uid >= uidnext THEN 0 ELSE coalesce(highestmodseq, 0) END), 0),
                    pending_mailbox_id
             FROM messages JOIN mailboxes ON mailboxes.id = messages.mailbox_id
             WHERE messages.id = ?1",
            [message.0],
            |row| {
                Ok((
                    flags_from_text(&row.get::<_, String>(0)?),
                    row.get::<_, Option<u32>>(1)?.map(UidValidity),
                    row.get::<_, Option<u64>>(2)?.map(ModSeq),
                    row.get::<_, Option<i64>>(3)?.map(MailboxId),
                ))
            },
        )?;
        Ok(MessageState {
            location,
            flags,
            uid_validity,
            known_modseq,
            pending_mailbox,
        })
    }

    /// The stored id of the message with `uid` in the mailbox, if any.
    pub fn message_id_of(&self, mailbox: MailboxId, uid: Uid) -> Result<Option<MessageId>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT id FROM messages WHERE mailbox_id = ?1 AND uid = ?2",
                params![mailbox.0, uid.0],
                |row| row.get(0).map(MessageId),
            )
            .optional()?)
    }

    /// Up to `limit` messages listed in `mailbox`, received within `received` (internal dates,
    /// Unix seconds), whose `Message-ID` (without angle brackets) is `message_id`, newest
    /// first. The dates bound the search: the column has no index of its own, so the index
    /// walk passes over every message of the range.
    pub fn messages_with_message_id(
        &self,
        mailbox: MailboxId,
        message_id: &str,
        received: std::ops::RangeInclusive<i64>,
        limit: usize,
    ) -> Result<Vec<MessageId>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id FROM messages
             WHERE coalesce(pending_mailbox_id, mailbox_id) = ?1 AND hidden = 0
                 AND internal_date BETWEEN ?2 AND ?3 AND message_id_header = ?4
             ORDER BY internal_date DESC, id DESC LIMIT ?5",
        )?;
        let (from, to) = received.into_inner();
        let found = statement
            .query_map(params![mailbox.0, from, to, message_id, limit], |row| {
                row.get(0).map(MessageId)
            })?
            .collect::<Result<_, _>>()?;
        Ok(found)
    }

    /// UIDs and flags of every stored message of the mailbox, for diffing against the server.
    pub fn message_flags(&self, mailbox: MailboxId) -> Result<HashMap<Uid, Flags>, Error> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT uid, flags FROM messages WHERE mailbox_id = ?1")?;
        let flags = statement
            .query_map([mailbox.0], |row| {
                Ok((Uid(row.get(0)?), flags_from_text(&row.get::<_, String>(1)?)))
            })?
            .collect::<Result<HashMap<_, _>, _>>()?;
        Ok(flags)
    }

    /// The messages stored in the mailbox under `from` or a higher UID that are still there
    /// (not deleted or moved away locally), in UID order: what syncs stored since the server
    /// state last recorded, whose UIDNEXT was `from`.
    pub fn messages_from_uid(
        &self,
        mailbox: MailboxId,
        from: Uid,
    ) -> Result<Vec<MessageSummary>, Error> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM messages
             WHERE mailbox_id = ?1 AND uid >= ?2 AND hidden = 0 AND pending_mailbox_id IS NULL
             ORDER BY uid"
        ))?;
        let summaries = statement
            .query_map(params![mailbox.0, from.0], summary_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(summaries)
    }

    /// Removes the messages (expunged on the server) and their search entries; UIDs that are not
    /// stored are ignored. Blobs stay until [`Store::gc_blobs`]. Returns how many were removed.
    pub fn remove_messages(&mut self, mailbox: MailboxId, uids: &[Uid]) -> Result<usize, Error> {
        let transaction = self.connection.transaction()?;
        let mut removed = 0;
        {
            let mut statement = transaction
                .prepare_cached("DELETE FROM messages WHERE mailbox_id = ?1 AND uid = ?2")?;
            for uid in uids {
                removed += statement.execute(params![mailbox.0, uid.0])?;
            }
        }
        transaction.commit()?;
        Ok(removed)
    }

    /// One stored message without its raw bytes.
    pub fn message_summary(&self, message: MessageId) -> Result<MessageSummary, Error> {
        self.connection
            .prepare_cached(&format!(
                "SELECT {SUMMARY_COLUMNS} FROM messages WHERE id = ?1"
            ))?
            .query_row([message.0], summary_from_row)
            .optional()?
            .ok_or(Error::UnknownMessage(message))
    }

    /// The unread messages listed in `mailbox` (with those a pending move puts there).
    pub fn unread_message_ids(&self, mailbox: MailboxId) -> Result<Vec<MessageId>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id FROM messages
             WHERE coalesce(pending_mailbox_id, mailbox_id) = ?1 AND hidden = 0 AND seen = 0",
        )?;
        let ids = statement
            .query_map([mailbox.0], |row| Ok(MessageId(row.get(0)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    /// The mailbox a message is listed in (where a pending move puts it) and its flags; None
    /// once it is gone or hidden (deleted by a queued change).
    pub fn listed_place(&self, message: MessageId) -> Result<Option<(MailboxId, Flags)>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT coalesce(pending_mailbox_id, mailbox_id), flags FROM messages
                 WHERE id = ?1 AND hidden = 0",
                [message.0],
                |row| {
                    Ok((
                        MailboxId(row.get(0)?),
                        flags_from_text(&row.get::<_, String>(1)?),
                    ))
                },
            )
            .optional()?)
    }

    /// Account, mailbox and UID of a stored message, e.g. to fetch it again.
    pub fn message_location(&self, message: MessageId) -> Result<MessageLocation, Error> {
        self.connection
            .query_row(
                "SELECT account_id, mailbox_id, name, uid FROM messages
                 JOIN mailboxes ON mailboxes.id = messages.mailbox_id WHERE messages.id = ?1",
                [message.0],
                |row| {
                    let account = AccountId::new(row.get::<_, String>(0)?).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })?;
                    Ok(MessageLocation {
                        account,
                        mailbox: MailboxId(row.get(1)?),
                        mailbox_name: row.get(2)?,
                        uid: Uid(row.get(3)?),
                    })
                },
            )
            .optional()?
            .ok_or(Error::UnknownMessage(message))
    }

    /// Stores the raw bytes of a message again after [`Error::MissingBlob`], replacing a damaged
    /// blob.
    pub fn restore_blob(&self, message: MessageId, raw: &[u8]) -> Result<(), Error> {
        let hash = self.blobs.write_replacing(raw)?;
        let updated = self.connection.execute(
            "UPDATE messages SET blob_hash = ?2 WHERE id = ?1",
            params![message.0, hash],
        )?;
        if updated == 0 {
            return Err(Error::UnknownMessage(message));
        }
        Ok(())
    }

    /// One page of a mailbox's messages (without the hidden ones, with those a pending move
    /// puts there), newest (by internal date) first.
    pub fn list_messages(
        &self,
        mailbox: MailboxId,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<MessageSummary>, Error> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM messages
             WHERE coalesce(pending_mailbox_id, mailbox_id) = ?1 AND hidden = 0
             ORDER BY internal_date DESC, id DESC LIMIT ?2 OFFSET ?3"
        ))?;
        let summaries = statement
            .query_map(params![mailbox.0, limit, offset], summary_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(summaries)
    }

    /// The ids of the messages listed in `mailbox` (as [`Self::list_messages`] lists them)
    /// that pass `filter`, in `sort` order; equal keys newest first, then by id. Those of
    /// `keep` listed there stay whatever marks the filter asks for (a message just marked read
    /// stays in the list of the unread while it is selected), as long as they hold its text.
    /// The text matches as the search does, every word a prefix, but only in the subject,
    /// sender and recipients. Ids only: the list loads the summaries of the rows it shows with
    /// [`Self::message_summaries`].
    pub fn listed_message_ids(
        &self,
        mailbox: MailboxId,
        sort: hermod_protocol::MessageSort,
        filter: &hermod_protocol::MessageFilter,
        keep: &[MessageId],
    ) -> Result<Vec<MessageId>, Error> {
        sort::listed_ids(&self.connection, mailbox, sort, filter, keep)
    }

    /// The ids of the unread messages listed in any of `mailboxes` (of any account) that pass
    /// the other marks and the text of `filter`, in `sort` order across them, and the messages of
    /// `keep` listed there though they are read by now. Ids only, as [`Self::listed_message_ids`].
    pub fn unread_ids_across(
        &self,
        mailboxes: &[MailboxId],
        sort: hermod_protocol::MessageSort,
        filter: &hermod_protocol::MessageFilter,
        keep: KeptMessages<'_>,
    ) -> Result<Vec<MessageId>, Error> {
        sort::unread_ids(&self.connection, mailboxes, sort, filter, keep)
    }

    /// The summaries of those of `messages` still stored, in no particular order: a page of
    /// a list whose order is known.
    pub fn message_summaries(&self, messages: &[MessageId]) -> Result<Vec<MessageSummary>, Error> {
        let ids = format!(
            "[{}]",
            messages
                .iter()
                .map(|message| message.0.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM messages WHERE id IN (SELECT value FROM json_each(?1))"
        ))?;
        let summaries = statement
            .query_map([ids], summary_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(summaries)
    }

    /// The hash of a stored message's bytes: the same for every copy of it, wherever it is
    /// (mail rules remember the mail they handled by it).
    pub fn message_hash(&self, message: MessageId) -> Result<String, Error> {
        self.connection
            .query_row(
                "SELECT blob_hash FROM messages WHERE id = ?1",
                [message.0],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::UnknownMessage(message))
    }

    /// The raw RFC 822 bytes of a stored message; [`Error::TooLargeToRead`] above
    /// [`MAX_WHOLE_READ`].
    pub fn raw_message(&self, message: MessageId) -> Result<Vec<u8>, Error> {
        self.blobs.read(&self.blob_hash_of(message)?)
    }

    /// At most the first `max` bytes of a stored message, for one too large to read whole:
    /// not checked against its hash, which would mean reading all of it.
    pub fn raw_message_start(&self, message: MessageId, max: u64) -> Result<Vec<u8>, Error> {
        self.blobs.read_start(&self.blob_hash_of(message)?, max)
    }

    /// The stored message opened for reading, to stream it (not checked against its hash).
    pub fn message_file(&self, message: MessageId) -> Result<std::fs::File, Error> {
        self.blobs.open_blob(&self.blob_hash_of(message)?)
    }

    fn blob_hash_of(&self, message: MessageId) -> Result<String, Error> {
        self.connection
            .query_row(
                "SELECT blob_hash FROM messages WHERE id = ?1",
                [message.0],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::UnknownMessage(message))
    }

    /// Deletes blobs no message, outgoing mail, draft or queued import references any more;
    /// returns how many.
    /// Must not run while another store instance on the same directory inserts messages.
    pub fn gc_blobs(&self) -> Result<usize, Error> {
        let unreferenced: Vec<String> = self
            .connection
            .prepare_cached(concat!(
                "SELECT hash FROM blob_candidates WHERE ",
                unreferenced_candidate!()
            ))?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut removed = 0;
        for hash in &unreferenced {
            removed += usize::from(self.blobs.remove(hash)?);
        }
        self.connection.execute("DELETE FROM blob_candidates", [])?;
        Ok(removed)
    }

    /// How many blobs [`Self::gc_blobs`] would delete now.
    pub fn unreferenced_blob_count(&self) -> Result<u64, Error> {
        Ok(self.connection.query_row(
            concat!(
                "SELECT count(*) FROM blob_candidates WHERE ",
                unreferenced_candidate!()
            ),
            [],
            |row| row.get(0),
        )?)
    }

    /// [`Self::gc_blobs`] for at most `limit` blobs, so a large collection can be done in steps
    /// with other work between them; returns how many candidates it handled. 0 means none is
    /// left to delete: the candidates still referenced are forgotten then, as `gc_blobs` does.
    pub fn gc_blobs_batch(&self, limit: usize) -> Result<usize, Error> {
        let batch: Vec<String> = self
            .connection
            .prepare_cached(concat!(
                "SELECT hash FROM blob_candidates WHERE ",
                unreferenced_candidate!(),
                " LIMIT ?1"
            ))?
            .query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        if batch.is_empty() {
            self.connection.execute("DELETE FROM blob_candidates", [])?;
            return Ok(0);
        }
        for hash in &batch {
            self.blobs.remove(hash)?;
            self.connection
                .prepare_cached("DELETE FROM blob_candidates WHERE hash = ?1")?
                .execute([hash])?;
        }
        Ok(batch.len())
    }

    /// Deletes every blob nothing references (also those a crash orphaned between their write
    /// and their row, which [`Self::gc_blobs`] does not see) and returns freed database pages to
    /// the file system. For startup: it reads the whole blob directory.
    pub fn sweep_blobs(&self) -> Result<usize, Error> {
        let mut statement = self.connection.prepare(REFERENCES)?;
        let referenced = statement
            .query_map([], |row| row.get(0))?
            .collect::<Result<HashSet<String>, _>>()?;
        let removed = self.blobs.remove_unreferenced(&referenced)?;
        self.connection.execute("DELETE FROM blob_candidates", [])?;
        self.connection.execute_batch("PRAGMA incremental_vacuum")?;
        Ok(removed)
    }
}

/// The mailboxes of an account with their counts. `+mailboxes.id` drops the column's affinity:
/// with it, SQLite could not look the listed mailbox up in the expression indexes
/// `messages_by_date` and `messages_unread`, and would scan them whole for every mailbox.
const MAILBOXES: &str = "SELECT id, name, delimiter, special_use,
         (SELECT count(*) FROM messages
          WHERE coalesce(pending_mailbox_id, mailbox_id) = +mailboxes.id AND hidden = 0),
         (SELECT count(*) FROM messages
          WHERE coalesce(pending_mailbox_id, mailbox_id) = +mailboxes.id
              AND seen = 0 AND hidden = 0)
     FROM mailboxes WHERE account_id = ?1 ORDER BY name";

/// Every referenced blob hash (as the `blob_hash` column).
/// Queued imports keep their blobs (see [`transfer`]).
const REFERENCES: &str = "SELECT blob_hash FROM messages UNION SELECT blob_hash FROM outbox UNION SELECT blob_hash FROM drafts UNION SELECT substr(target, 6) FROM operations WHERE target GLOB 'blob:*'";

/// Inserts the row and its search entry unless the UID is already stored; returns the row id.
pub(crate) fn insert_message_row(
    transaction: &Connection,
    mailbox: MailboxId,
    message: &NewMessage<'_>,
    blob_hash: &str,
) -> Result<MessageId, Error> {
    let envelope = &message.envelope;
    let inserted: Option<i64> = transaction
        .prepare_cached(
            "INSERT INTO messages (mailbox_id, uid, blob_hash, flags, internal_date, size, subject,
             from_header, to_header, cc_header, sent_at, message_id_header, in_reply_to,
             references_header, has_attachments)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT (mailbox_id, uid) DO NOTHING RETURNING id",
        )?
        .query_row(
            params![
                mailbox.0,
                message.uid.0,
                blob_hash,
                flags_to_text(&message.flags),
                message.internal_date,
                message.raw.len(),
                envelope.subject,
                envelope.from,
                envelope.to,
                envelope.cc,
                envelope.date,
                envelope.message_id,
                envelope.in_reply_to,
                envelope.references,
                message.has_attachments,
            ],
            |row| row.get(0),
        )
        .optional()?;
    let Some(id) = inserted else {
        let existing = transaction
            .prepare_cached("SELECT id FROM messages WHERE mailbox_id = ?1 AND uid = ?2")?
            .query_row(params![mailbox.0, message.uid.0], |row| row.get(0))?;
        return Ok(MessageId(existing));
    };
    let recipients = [envelope.to.as_deref(), envelope.cc.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    transaction
        .prepare_cached(
            "INSERT INTO message_search (rowid, subject, sender, recipients, body)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![
            id,
            envelope.subject,
            envelope.from,
            recipients,
            message.body_text
        ])?;
    Ok(MessageId(id))
}

fn summary_from_row(row: &Row<'_>) -> rusqlite::Result<MessageSummary> {
    Ok(MessageSummary {
        id: MessageId(row.get(0)?),
        uid: Uid(row.get(1)?),
        flags: flags_from_text(&row.get::<_, String>(2)?),
        internal_date: row.get(3)?,
        size: row.get(4)?,
        envelope: Envelope {
            subject: row.get(5)?,
            from: row.get(6)?,
            to: row.get(7)?,
            cc: row.get(8)?,
            date: row.get(9)?,
            message_id: row.get(10)?,
            in_reply_to: row.get(11)?,
            references: row.get(12)?,
        },
        has_attachments: row.get(13)?,
        mailbox: MailboxId(row.get(14)?),
    })
}

/// Flags are stored space-separated; IMAP flags never contain spaces.
fn flags_to_text(flags: &Flags) -> String {
    flags.iter().collect::<Vec<_>>().join(" ")
}

pub(crate) fn flags_from_text(text: &str) -> Flags {
    text.split_whitespace().collect()
}

#[cfg(test)]
mod query_plans;
