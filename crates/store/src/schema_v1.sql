-- Schema version 1: index of the offline mail store. Raw messages live in content-addressed blobs.
--
-- FROZEN since 2026-12-11: this is the v1 baseline that stores in use were built from. Never
-- edit this file; tests/fixtures/v1/schema.sql is its canonical dump, and the tests fail if
-- the two differ. Every schema change is a new step appended in migrations.rs.
--
-- Conventions: tables are STRICT; times are INTEGER Unix seconds, except not_before (Unix
-- milliseconds); blob hashes are the lowercase hex BLAKE3 hash of the blob (its file name);
-- booleans are INTEGER 0 or 1; addresses compared case-insensitively are stored lowercase.

-- 'Hrmd': marks the file as a Hermod store; Store::open refuses any other.
PRAGMA application_id = 1215458660;

CREATE TABLE accounts (
    id TEXT PRIMARY KEY NOT NULL
) STRICT;

-- AUTOINCREMENT: queued changes name mailboxes by id, so the id of a mailbox deleted on the
-- server must never come back as another mailbox's (a queued move would land there).
CREATE TABLE mailboxes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    delimiter TEXT,
    uidvalidity INTEGER,
    highestmodseq INTEGER,
    uidnext INTEGER,
    last_synced_at INTEGER,
    -- RFC 6154 special use from LIST, e.g. `\Trash` or `\Sent`.
    special_use TEXT,
    UNIQUE (account_id, name)
) STRICT;

-- AUTOINCREMENT here and in operations: an id is never reused, so a stale action of the UI
-- (or a queued change) cannot hit another message after the newest one was deleted.
CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    mailbox_id INTEGER NOT NULL REFERENCES mailboxes (id) ON DELETE CASCADE,
    uid INTEGER NOT NULL,
    blob_hash TEXT NOT NULL CHECK (length(blob_hash) = 64 AND blob_hash NOT GLOB '*[^0-9a-f]*'),
    flags TEXT NOT NULL,
    internal_date INTEGER NOT NULL,
    size INTEGER NOT NULL,
    subject TEXT,
    from_header TEXT,
    to_header TEXT,
    cc_header TEXT,
    sent_at INTEGER,
    message_id_header TEXT,
    in_reply_to TEXT,
    references_header TEXT,
    -- The message has attachments to show in the list (hermod-mime decides at insert time).
    has_attachments INTEGER NOT NULL DEFAULT 0 CHECK (has_attachments IN (0, 1)),
    -- The modseq the server reported for the last change Hermod stored itself (CONDSTORE); a
    -- conditional STORE starts from the larger of this and the mailbox's HIGHESTMODSEQ.
    modseq INTEGER,
    -- Deleted locally and not yet done on the server: no longer listed or found.
    hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
    -- Moved locally to this mailbox and not yet done on the server: listed there instead of in
    -- mailbox_id, where the server (and so the sync) still has it under uid.
    pending_mailbox_id INTEGER REFERENCES mailboxes (id) ON DELETE SET NULL,
    -- Derived from flags once per write, for the unread counts and later filters (flags are
    -- matched like IMAP does: case-insensitively).
    seen INTEGER GENERATED ALWAYS AS (' ' || flags || ' ' LIKE '% \Seen %') STORED,
    flagged INTEGER GENERATED ALWAYS AS (' ' || flags || ' ' LIKE '% \Flagged %') STORED,
    UNIQUE (mailbox_id, uid)
) STRICT;

-- The mailbox a message is listed in: where a pending move puts it, else where it is. Hidden
-- (locally deleted) messages are never listed or counted.
CREATE INDEX messages_by_date
    ON messages (coalesce(pending_mailbox_id, mailbox_id), internal_date DESC, id DESC)
    WHERE hidden = 0;
-- Whether a blob is still used (blob collection, purging local mail).
CREATE INDEX messages_by_blob ON messages (blob_hash);
CREATE INDEX messages_unread
    ON messages (coalesce(pending_mailbox_id, mailbox_id), internal_date DESC, id DESC)
    WHERE seen = 0 AND hidden = 0;
-- All mail newest first: searches beyond one mailbox walk it page by page (keyset).
CREATE INDEX messages_by_arrival ON messages (internal_date DESC, id DESC) WHERE hidden = 0;
-- Unread and flagged mail newest first, for is:unread and is:flagged beyond one mailbox: a
-- walk of messages_by_arrival would pass over all the read (unflagged) mail to fill a page.
CREATE INDEX messages_unread_by_arrival ON messages (internal_date DESC, id DESC)
    WHERE seen = 0 AND hidden = 0;
CREATE INDEX messages_flagged ON messages (internal_date DESC, id DESC)
    WHERE flagged = 1 AND hidden = 0;
-- For ON DELETE SET NULL of pending_mailbox_id: deleting a mailbox must not scan every message.
CREATE INDEX messages_by_pending ON messages (pending_mailbox_id)
    WHERE pending_mailbox_id IS NOT NULL;

-- Contentless: the store keeps no second copy of the body text, only the index (rowid = messages.id).
CREATE VIRTUAL TABLE message_search USING fts5 (
    subject, sender, recipients, body,
    content = '',
    contentless_delete = 1,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '2 3'
);

-- No FTS5 'secure-delete' here or on contact_search: SQLite 3.55 refuses it on a
-- contentless_delete table, so setting it would make this step fail once the bundled SQLite is
-- updated. A deleted message's words stay in the index's segments until FTS5 merges them.

CREATE TRIGGER messages_leave_search AFTER DELETE ON messages BEGIN
    DELETE FROM message_search WHERE rowid = old.id;
END;

-- Ids of batches: the operations (or outgoing copies) of one user action share one, so the
-- replay sends them as one command (a UID set) and an undo takes them back together. Rows are
-- deleted at once; AUTOINCREMENT keeps the ids growing.
CREATE TABLE batches (
    id INTEGER PRIMARY KEY AUTOINCREMENT
) STRICT;

-- Local changes to replay on the server, per account strictly in id order (the head waits
-- while it is held). Kind and payload belong to the engine; mailboxes in payloads are
-- mailbox ids, so a renamed mailbox does not break them.
CREATE TABLE operations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    batch INTEGER NOT NULL,
    kind TEXT NOT NULL,
    -- What the change is about, e.g. `message:42` or `draft:7`: to merge, coalesce or drop
    -- the changes of one object. NULL: nothing to merge with.
    target TEXT,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    -- Unix milliseconds before which it is not replayed (the undo window); 0: at once.
    not_before INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

-- The next operation of an account, and the rest of its batch.
CREATE INDEX operations_next ON operations (account_id, id);
CREATE INDEX operations_by_batch ON operations (batch, kind, id);
CREATE INDEX operations_by_target ON operations (target, id) WHERE target IS NOT NULL;

-- Outgoing mail: queued (to submit by SMTP once not_before passed), sending (handed to SMTP
-- and not yet recorded as sent: after a crash it may or may not have gone out, so it is parked
-- as failed rather than sent again), sent (its copy for Sent is still due) or failed (refused
-- for good: parked until the user retries or discards it). The
-- bytes are a blob written durably, and every change here is committed durably: mail may exist
-- nowhere else. The copies of one message (S/MIME Bcc) share batch and Message-ID.
CREATE TABLE outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    batch INTEGER NOT NULL,
    blob_hash TEXT NOT NULL CHECK (length(blob_hash) = 64 AND blob_hash NOT GLOB '*[^0-9a-f]*'),
    -- SMTP envelope and what follows the sending, as the engine wrote it.
    envelope TEXT NOT NULL CHECK (json_valid(envelope)),
    state TEXT NOT NULL CHECK (state IN ('queued', 'sending', 'sent', 'failed')),
    -- Why the server refused it (state failed).
    error TEXT,
    -- Unix milliseconds before which it is not sent (undo send); 0: at once.
    not_before INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

CREATE INDEX outbox_by_state ON outbox (account_id, state, not_before, id);
CREATE INDEX outbox_by_batch ON outbox (batch);

-- Drafts being written: the latest saved state (composed bytes in a durable blob plus the
-- engine's fields that are not in them, such as Bcc), and where its copy on the server is.
CREATE TABLE drafts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    blob_hash TEXT NOT NULL CHECK (length(blob_hash) = 64 AND blob_hash NOT GLOB '*[^0-9a-f]*'),
    fields TEXT NOT NULL CHECK (json_valid(fields)),
    -- Grows with every save; the server copy is current when server_revision equals it.
    revision INTEGER NOT NULL,
    -- The copy APPENDed to the Drafts mailbox (UIDPLUS told the UID); NULL: none known.
    server_mailbox_id INTEGER REFERENCES mailboxes (id) ON DELETE SET NULL,
    server_uid INTEGER,
    -- The mailbox's UIDVALIDITY when the copy was made: the UID is void once it changes.
    server_uid_validity INTEGER,
    server_revision INTEGER,
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

CREATE INDEX drafts_by_account ON drafts (account_id);
-- For ON DELETE SET NULL of server_mailbox_id.
CREATE INDEX drafts_by_server_mailbox ON drafts (server_mailbox_id)
    WHERE server_mailbox_id IS NOT NULL;

-- The key (OpenPGP) or certificate (S/MIME) used for a recipient address, per protection
-- scheme (pinned when first used, confirmed by the user, or for S/MIME when a signature by it
-- was verified): a different one for the address is only used after the user confirmed it.
CREATE TABLE recipient_keys (
    address TEXT NOT NULL,
    scheme TEXT NOT NULL CHECK (scheme IN ('openpgp', 'smime')),
    fingerprint TEXT NOT NULL,
    pinned_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (address, scheme)
) STRICT;

-- POP3: every message Hermod stored from a POP3 server, by the server's unique id (UIDL). The
-- row is written in the same transaction as the message and outlives it, so no UIDL is ever
-- downloaded twice, and a message is only deleted on the server once it is stored here.
CREATE TABLE pop_messages (
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    uidl TEXT NOT NULL,
    -- The stored message; NULL once it was deleted here for good.
    message_id INTEGER REFERENCES messages (id) ON DELETE SET NULL,
    -- Unix seconds of the download, for "delete from the server after N days".
    downloaded_at INTEGER NOT NULL,
    PRIMARY KEY (account_id, uidl)
) STRICT;

-- For ON DELETE SET NULL above: deleting a message must not scan the whole table.
CREATE INDEX pop_messages_by_message ON pop_messages (message_id);

-- Contacts accounts (CardDAV now): their address books. Ids, versions and sync tokens come from
-- the contacts backend and are opaque here. AUTOINCREMENT: queued DAV changes name address
-- books by id, so the id of a removed one must never come back as another's.
CREATE TABLE address_books (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL,
    display_name TEXT,
    -- Where the next sync continues; NULL lists everything again.
    sync_token TEXT,
    -- The server lets the user read but not change its contacts.
    read_only INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1)),
    UNIQUE (account_id, remote_id)
) STRICT;

-- AUTOINCREMENT: a stale id of the UI never hits another contact.
CREATE TABLE contacts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    address_book_id INTEGER NOT NULL REFERENCES address_books (id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL,
    version TEXT NOT NULL,
    -- The vCard as the server has it.
    vcard TEXT NOT NULL,
    -- From the vCard (FN, else N); NULL if the vCard could not be read.
    display_name TEXT,
    UNIQUE (address_book_id, remote_id)
) STRICT;

-- The email addresses of a contact, in the vCard's order, for recipient autocomplete.
CREATE TABLE contact_emails (
    id INTEGER PRIMARY KEY,
    contact_id INTEGER NOT NULL REFERENCES contacts (id) ON DELETE CASCADE,
    email TEXT NOT NULL
) STRICT;

CREATE INDEX contact_emails_by_contact ON contact_emails (contact_id);

-- Word-prefix search over the name and the address of each contact_emails row (same rowid).
CREATE VIRTUAL TABLE contact_search USING fts5 (
    name, email,
    content = '',
    contentless_delete = 1,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '1 2 3'
);

CREATE TRIGGER contact_emails_leave_search AFTER DELETE ON contact_emails BEGIN
    DELETE FROM contact_search WHERE rowid = old.id;
END;

-- Calendars of DAV accounts. Ids, versions and sync tokens come from the calendar backend and
-- are opaque here. AUTOINCREMENT: as for address books (queued DAV changes name them by id).
CREATE TABLE calendars (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL,
    display_name TEXT,
    -- `#rrggbb` (checked before it is stored, as it ends up in the UI's styles); NULL: none.
    color TEXT CHECK (color IS NULL OR (length(color) = 7 AND color GLOB '#[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]')),
    -- Where the next sync continues; NULL lists everything again.
    sync_token TEXT,
    -- The server lets the user read but not change its events.
    read_only INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1)),
    UNIQUE (account_id, remote_id)
) STRICT;

-- Calendar objects: one event with its overrides, as the server has it. AUTOINCREMENT: a stale
-- id of the UI never hits another event.
CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    calendar_id INTEGER NOT NULL REFERENCES calendars (id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL,
    version TEXT NOT NULL,
    -- The iCalendar text as the server has it.
    ical TEXT NOT NULL,
    -- The event's UID; NULL if the object could not be read.
    uid TEXT,
    -- The time range (UTC seconds) the occurrences below were expanded for.
    window_start INTEGER NOT NULL,
    window_end INTEGER NOT NULL,
    UNIQUE (calendar_id, remote_id)
) STRICT;

CREATE INDEX events_by_uid ON events (uid);
-- Every DAV sync expands again the events whose window ends soon (events_expanded_before).
CREATE INDEX events_by_window_end ON events (window_end);

-- The occurrences of each event inside its expansion window, for the agenda: recurrences
-- expanded, exceptions removed, overrides applied. start/end are seconds: UTC instants, or
-- (floating = 1) the wall-clock time of floating times and all-day dates read as if it were
-- UTC, so they stay at the same local time in every time zone.
CREATE TABLE occurrences (
    id INTEGER PRIMARY KEY,
    event_id INTEGER NOT NULL REFERENCES events (id) ON DELETE CASCADE,
    start INTEGER NOT NULL,
    end INTEGER NOT NULL,
    floating INTEGER NOT NULL CHECK (floating IN (0, 1)),
    all_day INTEGER NOT NULL CHECK (all_day IN (0, 1)),
    summary TEXT,
    location TEXT,
    -- STATUS of the occurrence, e.g. CANCELLED or TENTATIVE; NULL if not given.
    status TEXT
) STRICT;

CREATE INDEX occurrences_by_event ON occurrences (event_id);
CREATE INDEX occurrences_by_end ON occurrences (floating, end);

-- Blobs that may have lost their last reference (a deleted message, outbox entry or draft, or
-- a replaced draft revision): the routine blob collection checks only these. A full sweep at
-- startup also finds the ones orphaned by a crash between a blob write and its row.
CREATE TABLE blob_candidates (
    hash TEXT PRIMARY KEY CHECK (length(hash) = 64 AND hash NOT GLOB '*[^0-9a-f]*')
) STRICT, WITHOUT ROWID;

CREATE TRIGGER messages_blob_candidate AFTER DELETE ON messages BEGIN
    INSERT OR IGNORE INTO blob_candidates (hash) VALUES (old.blob_hash);
END;

-- A damaged blob replaced by the bytes fetched again (Store::restore_blob).
CREATE TRIGGER messages_rewrite_blob_candidate AFTER UPDATE OF blob_hash ON messages
WHEN old.blob_hash IS NOT new.blob_hash BEGIN
    INSERT OR IGNORE INTO blob_candidates (hash) VALUES (old.blob_hash);
END;

CREATE TRIGGER outbox_blob_candidate AFTER DELETE ON outbox BEGIN
    INSERT OR IGNORE INTO blob_candidates (hash) VALUES (old.blob_hash);
END;

CREATE TRIGGER drafts_blob_candidate AFTER DELETE ON drafts BEGIN
    INSERT OR IGNORE INTO blob_candidates (hash) VALUES (old.blob_hash);
END;

CREATE TRIGGER drafts_revision_blob_candidate AFTER UPDATE OF blob_hash ON drafts
WHEN old.blob_hash IS NOT new.blob_hash BEGIN
    INSERT OR IGNORE INTO blob_candidates (hash) VALUES (old.blob_hash);
END;

-- Autocrypt Level 1 peers: what the mail of each address (lowercase) said about its OpenPGP key.
-- The keys stay here (public keydata, an opportunistic key source), never in a keyring.
-- Timestamps are Unix seconds (a message's effective date: its Date, never in the future).
CREATE TABLE autocrypt_peers (
    address TEXT PRIMARY KEY NOT NULL,
    -- The newest mail from the address, with or without an Autocrypt header.
    last_seen INTEGER NOT NULL,
    -- The newest mail with a valid Autocrypt header, and what that header said.
    autocrypt_timestamp INTEGER,
    keydata BLOB,
    prefer_encrypt_mutual INTEGER NOT NULL DEFAULT 0 CHECK (prefer_encrypt_mutual IN (0, 1)),
    -- The newest Autocrypt-Gossip about the address in verified encrypted mail.
    gossip_timestamp INTEGER,
    gossip_keydata BLOB
) STRICT;

-- DKIM and DMARC results of received mail (the engine's JSON), checked once with DNS and kept
-- per stored message bytes: a key rotated later must not turn an old pass into a fail. Never
-- anything decrypted.
CREATE TABLE message_authentication (
    blob_hash TEXT PRIMARY KEY NOT NULL CHECK (length(blob_hash) = 64 AND blob_hash NOT GLOB '*[^0-9a-f]*'),
    result TEXT NOT NULL CHECK (json_valid(result)),
    checked_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT, WITHOUT ROWID;

CREATE TRIGGER messages_leave_authentication AFTER DELETE ON messages
WHEN NOT EXISTS (SELECT 1 FROM messages WHERE blob_hash = old.blob_hash) BEGIN
    DELETE FROM message_authentication WHERE blob_hash = old.blob_hash;
END;

-- Whether the reader opens a sender's mail as (sanitised) HTML instead of text: per address
-- (lowercase), per domain ('@' and the lowercase domain) or for all mail ('*').
CREATE TABLE html_preferences (
    sender TEXT PRIMARY KEY NOT NULL,
    show_html INTEGER NOT NULL CHECK (show_html IN (0, 1))
) STRICT, WITHOUT ROWID;

-- Senders whose mail loads remote images on its own (the engine fetches them, never the
-- webview): per address (lowercase) or per domain ('@' and the lowercase domain).
CREATE TABLE remote_image_senders (
    sender TEXT PRIMARY KEY NOT NULL
) STRICT, WITHOUT ROWID;

-- How remote images are fetched: one row at most; without it, https only.
CREATE TABLE remote_image_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    allow_http INTEGER NOT NULL CHECK (allow_http IN (0, 1))
) STRICT;
