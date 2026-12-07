-- Initial schema: index of the offline mail store. Raw messages live in content-addressed blobs.

CREATE TABLE accounts (
    id TEXT PRIMARY KEY NOT NULL
) STRICT;

CREATE TABLE mailboxes (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    delimiter TEXT,
    uidvalidity INTEGER,
    highestmodseq INTEGER,
    uidnext INTEGER,
    last_synced_at INTEGER,
    UNIQUE (account_id, name)
) STRICT;

CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    mailbox_id INTEGER NOT NULL REFERENCES mailboxes (id) ON DELETE CASCADE,
    uid INTEGER NOT NULL,
    blob_hash TEXT NOT NULL,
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
    UNIQUE (mailbox_id, uid)
) STRICT;

CREATE INDEX messages_by_date ON messages (mailbox_id, internal_date DESC, id DESC);

-- Contentless: the store keeps no second copy of the body text, only the index (rowid = messages.id).
CREATE VIRTUAL TABLE message_search USING fts5 (
    subject, sender, recipients, body,
    content = '',
    contentless_delete = 1,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '2 3'
);

CREATE TRIGGER messages_leave_search AFTER DELETE ON messages BEGIN
    DELETE FROM message_search WHERE rowid = old.id;
END;

-- Offline operations to replay against the server (M2); schema only for now.
CREATE TABLE op_queue (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    attempts INTEGER NOT NULL DEFAULT 0
) STRICT;
