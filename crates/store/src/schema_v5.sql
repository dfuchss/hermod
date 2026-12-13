-- Schema version 5: the address books and calendars a DAV server lists, synced or not.
--
-- FROZEN once committed (see migrations.rs): never edit this file; append a new step instead.
--
-- The user chooses which collections of a DAV account are synced (the accounts file keeps the
-- choice, by URL). address_books and calendars hold only the synced ones, with their contents;
-- this table keeps what the last discovery listed, so that a collection switched off is still
-- shown and can be switched on again, also offline. remote_id is the collection's URL (href)
-- as the server lists it, like address_books.remote_id and calendars.remote_id.
CREATE TABLE dav_collections (
    account_id TEXT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('address-book', 'calendar')),
    remote_id TEXT NOT NULL,
    display_name TEXT,
    -- `#rrggbb` (checked, as calendars.color); NULL: none, and always for address books.
    color TEXT CHECK (color IS NULL OR (length(color) = 7 AND color GLOB '#[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]')),
    -- The server lets the user read but not change its items.
    read_only INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1)),
    PRIMARY KEY (account_id, kind, remote_id)
) STRICT;

-- Before this version every listed collection was synced: the stored ones are what was listed.
INSERT INTO dav_collections (account_id, kind, remote_id, display_name, read_only)
    SELECT account_id, 'address-book', remote_id, display_name, read_only FROM address_books;
INSERT INTO dav_collections (account_id, kind, remote_id, display_name, color, read_only)
    SELECT account_id, 'calendar', remote_id, display_name, color, read_only FROM calendars;
