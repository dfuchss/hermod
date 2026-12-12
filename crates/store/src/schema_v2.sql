-- Schema version 2: messages stored by their header only.
--
-- FROZEN once committed (see migrations.rs): never edit this file; append a new step instead.
--
-- Download options (headers only, bodies only for recent or small mail) and "free space" keep
-- some messages without their body: their blob is a stand-in (the header fields, then a short
-- note), and reading one downloads the body. Which messages are such stand-ins must be known
-- without reading every blob (counts per account, the bodies to fetch once the options allow
-- more), so it is a table of its own rather than a mark inside the blob only. A table, not a
-- column of messages: the messages table and its indexes stay as they are, and a deleted
-- message takes its row along.
CREATE TABLE headers_only (
    message_id INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
    -- Bytes of the stand-in blob, for the storage view; messages.size of such a message is its
    -- size on the server (RFC822.SIZE), which the list and the mail rules show and use.
    stored_size INTEGER NOT NULL
) STRICT;
