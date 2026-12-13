-- Schema version 7: the Local address book, Hermod's own, kept only in this store.
--
-- FROZEN once committed (see migrations.rs): never edit this file; append a new step instead.
--
-- Local is an address book like those of DAV accounts (contacts, addresses, search), owned by
-- the reserved account 'hermod:local' (hermod_protocol::LOCAL_ACCOUNT; mail and DAV accounts
-- cannot take that id) under the remote id 'hermod:local' (LOCAL_ADDRESS_BOOK), which no
-- server produces: a DAV collection's remote id is the path of its URL. No op queue names it
-- and no sync touches it; its contacts' remote ids start with 'local:'.
INSERT INTO accounts (id) VALUES ('hermod:local') ON CONFLICT DO NOTHING;
INSERT INTO address_books (account_id, remote_id, display_name)
    VALUES ('hermod:local', 'hermod:local', 'Local')
    ON CONFLICT (account_id, remote_id) DO NOTHING;

-- Always there: removing the account or the address book (and so every Local contact at once)
-- is refused. Its contacts come and go one by one.
CREATE TRIGGER local_account_stays BEFORE DELETE ON accounts
    WHEN old.id = 'hermod:local'
BEGIN
    SELECT RAISE(ABORT, 'the Local address book cannot be removed');
END;

CREATE TRIGGER local_address_book_stays BEFORE DELETE ON address_books
    WHEN old.account_id = 'hermod:local'
BEGIN
    SELECT RAISE(ABORT, 'the Local address book cannot be removed');
END;
