-- Schema version 4: mail too large to download by itself, downloaded only by hand.
--
-- FROZEN once committed (see migrations.rs): never edit this file; append a new step instead.
--
-- Mail above the automatic size limits (IMAP 64 MiB, POP3 256 MiB) is stored by its header
-- only, like the mail the download options leave without its body, but neither the sync's
-- fill-in nor reading it downloads its body: only the user's Download does. 1: such a message;
-- 0: its body is downloaded when it is read (or by the fill-in, unless dropped). The mark is
-- in the store, not in the message: a sender cannot set it.
--
-- Before this version, IMAP mail too large to download was stored whole as a stand-in marked
-- by a header field of its own (X-Hermod-Too-Large); the step's hook turns the stand-ins
-- Hermod made into rows of this kind (see migrations.rs).
ALTER TABLE headers_only ADD COLUMN manual INTEGER NOT NULL DEFAULT 0 CHECK (manual IN (0, 1));

-- A POP3 message left on the server for being too large is listed in the local Inbox by its
-- header (pop_messages.downloaded_at = -1 with the stand-in's message_id). Deleting that entry
-- here for good dismisses it (-2): it is not listed again, and still never deleted on the
-- server. -1 without a message is a skip recorded before this version: the next poll lists it.
-- Before the delete, while the row still names the message.
CREATE TRIGGER pop_stand_in_dismissed BEFORE DELETE ON messages BEGIN
    UPDATE pop_messages SET downloaded_at = -2 WHERE message_id = old.id AND downloaded_at = -1;
END;
