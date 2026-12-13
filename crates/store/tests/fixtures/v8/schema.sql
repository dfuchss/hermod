-- FROZEN. NEVER EDIT OR REWRITE THIS FILE.
--
-- The canonical dump of Hermod's store schema at this version, as the migration steps up to it
-- build it (crates/store/src/migrations.rs). Stores in use have exactly this schema. If a test
-- reports that the steps no longer build it, a frozen step was edited: undo that edit and
-- append a new step instead.

PRAGMA application_id = 1215458660;
PRAGMA user_version = 8;
CREATE INDEX contact_emails_by_contact ON contact_emails(contact_id);
CREATE INDEX drafts_by_account ON drafts(account_id);
CREATE INDEX drafts_by_server_mailbox ON drafts(server_mailbox_id)WHERE server_mailbox_id IS NOT NULL;
CREATE INDEX events_by_uid ON events(uid);
CREATE INDEX events_by_window_end ON events(window_end);
CREATE INDEX messages_by_arrival ON messages(internal_date DESC,id DESC)WHERE hidden = 0;
CREATE INDEX messages_by_blob ON messages(blob_hash);
CREATE INDEX messages_by_date ON messages(coalesce(pending_mailbox_id,mailbox_id),internal_date DESC,id DESC)WHERE hidden = 0;
CREATE INDEX messages_by_pending ON messages(pending_mailbox_id)WHERE pending_mailbox_id IS NOT NULL;
CREATE INDEX messages_flagged ON messages(internal_date DESC,id DESC)WHERE flagged = 1 AND hidden = 0;
CREATE INDEX messages_unread ON messages(coalesce(pending_mailbox_id,mailbox_id),internal_date DESC,id DESC)WHERE seen = 0 AND hidden = 0;
CREATE INDEX messages_unread_by_arrival ON messages(internal_date DESC,id DESC)WHERE seen = 0 AND hidden = 0;
CREATE INDEX occurrences_by_end ON occurrences(floating,end);
CREATE INDEX occurrences_by_event ON occurrences(event_id);
CREATE INDEX operations_by_batch ON operations(batch,kind,id);
CREATE INDEX operations_by_target ON operations(target,id)WHERE target IS NOT NULL;
CREATE INDEX operations_next ON operations(account_id,id);
CREATE INDEX outbox_by_batch ON outbox(batch);
CREATE INDEX outbox_by_state ON outbox(account_id,state,not_before,id);
CREATE INDEX pop_messages_by_message ON pop_messages(message_id);
-- index sqlite_autoindex_accounts_1 ON accounts, made by SQLite
-- index sqlite_autoindex_address_books_1 ON address_books, made by SQLite
-- index sqlite_autoindex_autocrypt_peers_1 ON autocrypt_peers, made by SQLite
-- index sqlite_autoindex_calendars_1 ON calendars, made by SQLite
-- index sqlite_autoindex_contacts_1 ON contacts, made by SQLite
-- index sqlite_autoindex_dav_collections_1 ON dav_collections, made by SQLite
-- index sqlite_autoindex_dav_scheduling_1 ON dav_scheduling, made by SQLite
-- index sqlite_autoindex_events_1 ON events, made by SQLite
-- index sqlite_autoindex_mailboxes_1 ON mailboxes, made by SQLite
-- index sqlite_autoindex_messages_1 ON messages, made by SQLite
-- index sqlite_autoindex_pop_messages_1 ON pop_messages, made by SQLite
-- index sqlite_autoindex_recipient_keys_1 ON recipient_keys, made by SQLite
CREATE TABLE accounts(id TEXT PRIMARY KEY NOT NULL)STRICT;
CREATE TABLE address_books(id INTEGER PRIMARY KEY AUTOINCREMENT,account_id TEXT NOT NULL REFERENCES accounts(id)ON DELETE CASCADE,remote_id TEXT NOT NULL,display_name TEXT,sync_token TEXT,read_only INTEGER NOT NULL DEFAULT 0 CHECK(read_only IN(0,1)),UNIQUE(account_id,remote_id))STRICT;
CREATE TABLE autocrypt_peers(address TEXT PRIMARY KEY NOT NULL,last_seen INTEGER NOT NULL,autocrypt_timestamp INTEGER,keydata BLOB,prefer_encrypt_mutual INTEGER NOT NULL DEFAULT 0 CHECK(prefer_encrypt_mutual IN(0,1)),gossip_timestamp INTEGER,gossip_keydata BLOB)STRICT;
CREATE TABLE batches(id INTEGER PRIMARY KEY AUTOINCREMENT)STRICT;
CREATE TABLE blob_candidates(hash TEXT PRIMARY KEY CHECK(length(hash)= 64 AND hash NOT GLOB '*[^0-9a-f]*'))STRICT,WITHOUT ROWID;
CREATE TABLE calendars(id INTEGER PRIMARY KEY AUTOINCREMENT,account_id TEXT NOT NULL REFERENCES accounts(id)ON DELETE CASCADE,remote_id TEXT NOT NULL,display_name TEXT,color TEXT CHECK(color IS NULL OR(length(color)= 7 AND color GLOB '#[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]')),sync_token TEXT,read_only INTEGER NOT NULL DEFAULT 0 CHECK(read_only IN(0,1)),UNIQUE(account_id,remote_id))STRICT;
CREATE TABLE contact_emails(id INTEGER PRIMARY KEY,contact_id INTEGER NOT NULL REFERENCES contacts(id)ON DELETE CASCADE,email TEXT NOT NULL)STRICT;
CREATE VIRTUAL TABLE contact_search USING fts5(name,email,content = '',contentless_delete = 1,tokenize = 'unicode61 remove_diacritics 2',prefix = '1 2 3');
CREATE TABLE contacts(id INTEGER PRIMARY KEY AUTOINCREMENT,address_book_id INTEGER NOT NULL REFERENCES address_books(id)ON DELETE CASCADE,remote_id TEXT NOT NULL,version TEXT NOT NULL,vcard TEXT NOT NULL,display_name TEXT,has_photo INTEGER NOT NULL DEFAULT 0 CHECK(has_photo IN(0,1)),UNIQUE(address_book_id,remote_id))STRICT;
CREATE TABLE dav_collections(account_id TEXT NOT NULL REFERENCES accounts(id)ON DELETE CASCADE,kind TEXT NOT NULL CHECK(kind IN('address-book','calendar')),remote_id TEXT NOT NULL,display_name TEXT,color TEXT CHECK(color IS NULL OR(length(color)= 7 AND color GLOB '#[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]')),read_only INTEGER NOT NULL DEFAULT 0 CHECK(read_only IN(0,1)),PRIMARY KEY(account_id,kind,remote_id))STRICT;
CREATE TABLE dav_scheduling(account_id TEXT PRIMARY KEY REFERENCES accounts(id)ON DELETE CASCADE,server_schedules INTEGER NOT NULL CHECK(server_schedules IN(0,1)),addresses TEXT NOT NULL DEFAULT '')STRICT;
CREATE TABLE drafts(id INTEGER PRIMARY KEY AUTOINCREMENT,account_id TEXT NOT NULL REFERENCES accounts(id)ON DELETE CASCADE,blob_hash TEXT NOT NULL CHECK(length(blob_hash)= 64 AND blob_hash NOT GLOB '*[^0-9a-f]*'),fields TEXT NOT NULL CHECK(json_valid(fields)),revision INTEGER NOT NULL,server_mailbox_id INTEGER REFERENCES mailboxes(id)ON DELETE SET NULL,server_uid INTEGER,server_uid_validity INTEGER,server_revision INTEGER,updated_at INTEGER NOT NULL DEFAULT(unixepoch()))STRICT;
CREATE TABLE events(id INTEGER PRIMARY KEY AUTOINCREMENT,calendar_id INTEGER NOT NULL REFERENCES calendars(id)ON DELETE CASCADE,remote_id TEXT NOT NULL,version TEXT NOT NULL,ical TEXT NOT NULL,uid TEXT,window_start INTEGER NOT NULL,window_end INTEGER NOT NULL,UNIQUE(calendar_id,remote_id))STRICT;
CREATE TABLE headers_only(message_id INTEGER PRIMARY KEY REFERENCES messages(id)ON DELETE CASCADE,stored_size INTEGER NOT NULL,dropped INTEGER NOT NULL DEFAULT 0 CHECK(dropped IN(0,1)),manual INTEGER NOT NULL DEFAULT 0 CHECK(manual IN(0,1)))STRICT;
CREATE TABLE html_preferences(sender TEXT PRIMARY KEY NOT NULL,show_html INTEGER NOT NULL CHECK(show_html IN(0,1)))STRICT,WITHOUT ROWID;
CREATE TABLE mailboxes(id INTEGER PRIMARY KEY AUTOINCREMENT,account_id TEXT NOT NULL REFERENCES accounts(id)ON DELETE CASCADE,name TEXT NOT NULL,delimiter TEXT,uidvalidity INTEGER,highestmodseq INTEGER,uidnext INTEGER,last_synced_at INTEGER,special_use TEXT,UNIQUE(account_id,name))STRICT;
CREATE TABLE message_authentication(blob_hash TEXT PRIMARY KEY NOT NULL CHECK(length(blob_hash)= 64 AND blob_hash NOT GLOB '*[^0-9a-f]*'),result TEXT NOT NULL CHECK(json_valid(result)),checked_at INTEGER NOT NULL DEFAULT(unixepoch()))STRICT,WITHOUT ROWID;
CREATE VIRTUAL TABLE message_search USING fts5(subject,sender,recipients,body,content = '',contentless_delete = 1,tokenize = 'unicode61 remove_diacritics 2',prefix = '2 3');
CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT,mailbox_id INTEGER NOT NULL REFERENCES mailboxes(id)ON DELETE CASCADE,uid INTEGER NOT NULL,blob_hash TEXT NOT NULL CHECK(length(blob_hash)= 64 AND blob_hash NOT GLOB '*[^0-9a-f]*'),flags TEXT NOT NULL,internal_date INTEGER NOT NULL,size INTEGER NOT NULL,subject TEXT,from_header TEXT,to_header TEXT,cc_header TEXT,sent_at INTEGER,message_id_header TEXT,in_reply_to TEXT,references_header TEXT,has_attachments INTEGER NOT NULL DEFAULT 0 CHECK(has_attachments IN(0,1)),modseq INTEGER,hidden INTEGER NOT NULL DEFAULT 0 CHECK(hidden IN(0,1)),pending_mailbox_id INTEGER REFERENCES mailboxes(id)ON DELETE SET NULL,seen INTEGER GENERATED ALWAYS AS(' ' || flags || ' ' LIKE '% \Seen %')STORED,flagged INTEGER GENERATED ALWAYS AS(' ' || flags || ' ' LIKE '% \Flagged %')STORED,UNIQUE(mailbox_id,uid))STRICT;
CREATE TABLE occurrences(id INTEGER PRIMARY KEY,event_id INTEGER NOT NULL REFERENCES events(id)ON DELETE CASCADE,start INTEGER NOT NULL,end INTEGER NOT NULL,floating INTEGER NOT NULL CHECK(floating IN(0,1)),all_day INTEGER NOT NULL CHECK(all_day IN(0,1)),summary TEXT,location TEXT,status TEXT)STRICT;
CREATE TABLE operations(id INTEGER PRIMARY KEY AUTOINCREMENT,account_id TEXT NOT NULL REFERENCES accounts(id)ON DELETE CASCADE,batch INTEGER NOT NULL,kind TEXT NOT NULL,target TEXT,payload TEXT NOT NULL CHECK(json_valid(payload)),not_before INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL DEFAULT(unixepoch()))STRICT;
CREATE TABLE outbox(id INTEGER PRIMARY KEY AUTOINCREMENT,account_id TEXT NOT NULL REFERENCES accounts(id)ON DELETE CASCADE,batch INTEGER NOT NULL,blob_hash TEXT NOT NULL CHECK(length(blob_hash)= 64 AND blob_hash NOT GLOB '*[^0-9a-f]*'),envelope TEXT NOT NULL CHECK(json_valid(envelope)),state TEXT NOT NULL CHECK(state IN('queued','sending','sent','failed')),error TEXT,not_before INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL DEFAULT(unixepoch()))STRICT;
CREATE TABLE pop_messages(account_id TEXT NOT NULL REFERENCES accounts(id)ON DELETE CASCADE,uidl TEXT NOT NULL,message_id INTEGER REFERENCES messages(id)ON DELETE SET NULL,downloaded_at INTEGER NOT NULL,PRIMARY KEY(account_id,uidl))STRICT;
CREATE TABLE recipient_keys(address TEXT NOT NULL,scheme TEXT NOT NULL CHECK(scheme IN('openpgp','smime')),fingerprint TEXT NOT NULL,pinned_at INTEGER NOT NULL DEFAULT(unixepoch()),PRIMARY KEY(address,scheme))STRICT;
CREATE TABLE remote_image_senders(sender TEXT PRIMARY KEY NOT NULL)STRICT,WITHOUT ROWID;
CREATE TABLE remote_image_settings(id INTEGER PRIMARY KEY CHECK(id = 1),allow_http INTEGER NOT NULL CHECK(allow_http IN(0,1)))STRICT;
CREATE TABLE sqlite_sequence(name,seq);
CREATE TRIGGER contact_emails_leave_search AFTER DELETE ON contact_emails BEGIN DELETE FROM contact_search WHERE rowid = old.id;END;
CREATE TRIGGER drafts_blob_candidate AFTER DELETE ON drafts BEGIN INSERT OR IGNORE INTO blob_candidates(hash)VALUES(old.blob_hash);END;
CREATE TRIGGER drafts_revision_blob_candidate AFTER UPDATE OF blob_hash ON drafts WHEN old.blob_hash IS NOT new.blob_hash BEGIN INSERT OR IGNORE INTO blob_candidates(hash)VALUES(old.blob_hash);END;
CREATE TRIGGER local_account_stays BEFORE DELETE ON accounts WHEN old.id = 'hermod:local' BEGIN SELECT RAISE(ABORT,'the Local address book cannot be removed');END;
CREATE TRIGGER local_address_book_stays BEFORE DELETE ON address_books WHEN old.account_id = 'hermod:local' BEGIN SELECT RAISE(ABORT,'the Local address book cannot be removed');END;
CREATE TRIGGER messages_blob_candidate AFTER DELETE ON messages BEGIN INSERT OR IGNORE INTO blob_candidates(hash)VALUES(old.blob_hash);END;
CREATE TRIGGER messages_leave_authentication AFTER DELETE ON messages WHEN NOT EXISTS(SELECT 1 FROM messages WHERE blob_hash = old.blob_hash)BEGIN DELETE FROM message_authentication WHERE blob_hash = old.blob_hash;END;
CREATE TRIGGER messages_leave_search AFTER DELETE ON messages BEGIN DELETE FROM message_search WHERE rowid = old.id;END;
CREATE TRIGGER messages_rewrite_blob_candidate AFTER UPDATE OF blob_hash ON messages WHEN old.blob_hash IS NOT new.blob_hash BEGIN INSERT OR IGNORE INTO blob_candidates(hash)VALUES(old.blob_hash);END;
CREATE TRIGGER outbox_blob_candidate AFTER DELETE ON outbox BEGIN INSERT OR IGNORE INTO blob_candidates(hash)VALUES(old.blob_hash);END;
CREATE TRIGGER pop_stand_in_dismissed BEFORE DELETE ON messages BEGIN UPDATE pop_messages SET downloaded_at = -2 WHERE message_id = old.id AND downloaded_at = -1;END;
