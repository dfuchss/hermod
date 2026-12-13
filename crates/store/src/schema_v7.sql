-- Schema version 7: how a DAV account's server handles the events the user organizes.
--
-- FROZEN once committed (see migrations.rs): never edit this file; append a new step instead.
--
-- A server that schedules (RFC 6638 `calendar-auto-schedule`, or Google) delivers the
-- invitations, updates and cancellations of the events the user organizes, for an organizer
-- among the user's calendar addresses there; for any other Hermod mails them (iMIP). Kept from
-- the last discovery, so that an event saved offline is prepared the same way. No row: not
-- found out yet (Hermod mails them).
CREATE TABLE dav_scheduling (
    account_id TEXT PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
    server_schedules INTEGER NOT NULL CHECK (server_schedules IN (0, 1)),
    -- The user's calendar addresses on the server (`calendar-user-address-set`): lowercase
    -- email addresses, one per line.
    addresses TEXT NOT NULL DEFAULT ''
) STRICT;
