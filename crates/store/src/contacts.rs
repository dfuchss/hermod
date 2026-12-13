//! Address books and contacts of contacts accounts, and the search behind recipient
//! autocomplete. Remote ids, versions and sync tokens are the backend's opaque strings.
//!
//! The Local address book is one of them, made by schema step 7 and never removed: account
//! [`LOCAL_ACCOUNT`], remote id [`LOCAL_ADDRESS_BOOK`] (see `schema_v7.sql`).

use crate::{Error, Store, search};
use hermod_core::AccountId;
use hermod_core::contacts::{AddressBookId, ContactId};
use hermod_protocol::{LOCAL_ACCOUNT, LOCAL_ADDRESS_BOOK};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;

/// An address book as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAddressBook {
    pub id: AddressBookId,
    pub account: AccountId,
    pub remote_id: String,
    pub display_name: Option<String>,
    pub sync_token: Option<String>,
    pub contact_count: u64,
    /// The server lets the user read but not change its contacts.
    pub read_only: bool,
}

/// A contact as the contacts list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactEntry {
    pub id: ContactId,
    pub address_book: AddressBookId,
    pub display_name: Option<String>,
    /// The first address, if any.
    pub email: Option<String>,
    /// The vCard has an inline photo (read when the contact was stored, so the list never reads
    /// the vCards).
    pub has_photo: bool,
    /// The server's version of the contact.
    pub version: String,
}

/// What the caller read from a vCard; empty if it could not be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactFields {
    pub display_name: Option<String>,
    pub emails: Vec<String>,
    /// The vCard has an inline raster photo.
    pub has_photo: bool,
}

/// A contact to store (or to replace the stored one with the same remote id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewContact {
    pub remote_id: String,
    pub version: String,
    pub vcard: String,
    pub fields: ContactFields,
}

/// A stored contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredContact {
    pub id: ContactId,
    pub address_book: AddressBookId,
    pub remote_id: String,
    pub version: String,
    pub vcard: String,
    pub display_name: Option<String>,
    pub emails: Vec<String>,
}

/// One address of a contact that matches a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactMatch {
    pub contact: ContactId,
    pub name: Option<String>,
    pub email: String,
}

/// The changes of one address book from one sync step, stored in one transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactChanges {
    pub upserts: Vec<NewContact>,
    /// Remote ids of contacts gone on the server.
    pub removals: Vec<String>,
}

impl Store {
    /// Creates the address book `remote_id` of `account` or updates its name; returns its id.
    pub fn upsert_address_book(
        &self,
        account: &AccountId,
        remote_id: &str,
        display_name: Option<&str>,
    ) -> Result<AddressBookId, Error> {
        let id = self.connection.query_row(
            "INSERT INTO address_books (account_id, remote_id, display_name) VALUES (?1, ?2, ?3)
             ON CONFLICT (account_id, remote_id) DO UPDATE SET display_name = excluded.display_name
             RETURNING id",
            params![account.to_string(), remote_id, display_name],
            |row| row.get(0),
        )?;
        Ok(AddressBookId(id))
    }

    /// Whether the server lets the user change the address book's contacts.
    pub fn set_address_book_read_only(
        &self,
        book: AddressBookId,
        read_only: bool,
    ) -> Result<(), Error> {
        self.connection.execute(
            "UPDATE address_books SET read_only = ?2 WHERE id = ?1",
            params![book.0, read_only],
        )?;
        Ok(())
    }

    /// The address books of `account`, by name.
    pub fn address_books(&self, account: &AccountId) -> Result<Vec<StoredAddressBook>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT address_books.id, address_books.remote_id, address_books.display_name,
                 sync_token, COUNT(contacts.id), read_only
             FROM address_books LEFT JOIN contacts ON contacts.address_book_id = address_books.id
             WHERE account_id = ?1 GROUP BY address_books.id
             ORDER BY address_books.display_name COLLATE NOCASE, address_books.remote_id",
        )?;
        let books = statement
            .query_map([account.to_string()], |row| {
                Ok(StoredAddressBook {
                    id: AddressBookId(row.get(0)?),
                    account: account.clone(),
                    remote_id: row.get(1)?,
                    display_name: row.get(2)?,
                    sync_token: row.get(3)?,
                    contact_count: row.get(4)?,
                    read_only: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(books)
    }

    pub fn address_book(&self, id: AddressBookId) -> Result<StoredAddressBook, Error> {
        let account: String = self
            .connection
            .query_row(
                "SELECT account_id FROM address_books WHERE id = ?1",
                [id.0],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::UnknownAddressBook(id))?;
        let account = AccountId::new(account).map_err(|_| Error::UnknownAddressBook(id))?;
        self.address_books(&account)?
            .into_iter()
            .find(|book| book.id == id)
            .ok_or(Error::UnknownAddressBook(id))
    }

    /// The Local address book (Hermod's own, synced nowhere; always there).
    pub fn local_address_book(&self) -> Result<StoredAddressBook, Error> {
        let account = AccountId::new(LOCAL_ACCOUNT).map_err(|_| Error::NoLocalAddressBook)?;
        self.address_books(&account)?
            .into_iter()
            .find(|book| book.remote_id == LOCAL_ADDRESS_BOOK)
            .ok_or(Error::NoLocalAddressBook)
    }

    /// The contacts that have `email` among their addresses (compared without regard to the
    /// case of ASCII letters), in every address book.
    pub fn contacts_with_email(&self, email: &str) -> Result<Vec<ContactId>, Error> {
        let email = email.trim();
        // The word index finds the candidates; the address itself must be the same.
        let Some(fts_query) = search::fts_query(email) else {
            return Ok(Vec::new());
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT DISTINCT contact_emails.contact_id FROM contact_search
             JOIN contact_emails ON contact_emails.id = contact_search.rowid
             WHERE contact_search MATCH ?1 AND lower(contact_emails.email) = lower(?2)
             ORDER BY contact_emails.contact_id",
        )?;
        let found = statement
            .query_map(params![format!("email : ({fts_query})"), email], |row| {
                row.get(0).map(ContactId)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(found)
    }

    /// Deletes the address books of `account` whose remote ids are not in `kept` (gone on the
    /// server) with their contacts; returns how many.
    pub fn remove_address_books_except(
        &mut self,
        account: &AccountId,
        kept: &[String],
    ) -> Result<usize, Error> {
        let stored = self.address_books(account)?;
        let transaction = self.connection.transaction()?;
        let mut removed = 0;
        for book in stored.iter().filter(|book| !kept.contains(&book.remote_id)) {
            removed +=
                transaction.execute("DELETE FROM address_books WHERE id = ?1", [book.id.0])?;
        }
        transaction.commit()?;
        Ok(removed)
    }

    /// The stored version of each contact of the address book, by remote id.
    pub fn contact_versions(&self, book: AddressBookId) -> Result<HashMap<String, String>, Error> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT remote_id, version FROM contacts WHERE address_book_id = ?1")?;
        let versions = statement
            .query_map([book.0], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<HashMap<_, _>, _>>()?;
        Ok(versions)
    }

    /// Stores the changes in one transaction; returns the ids of the upserted contacts.
    pub fn apply_contact_changes(
        &mut self,
        book: AddressBookId,
        changes: &ContactChanges,
    ) -> Result<Vec<ContactId>, Error> {
        let transaction = self.connection.transaction()?;
        for remote_id in &changes.removals {
            transaction.execute(
                "DELETE FROM contacts WHERE address_book_id = ?1 AND remote_id = ?2",
                params![book.0, remote_id],
            )?;
        }
        let ids = changes
            .upserts
            .iter()
            .map(|contact| upsert_contact(&transaction, book, contact))
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit()?;
        Ok(ids)
    }

    /// Where the next sync of the address book continues (None: list everything again).
    pub fn set_sync_token(&self, book: AddressBookId, token: Option<&str>) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE address_books SET sync_token = ?2 WHERE id = ?1",
            params![book.0, token],
        )?;
        if updated == 0 {
            return Err(Error::UnknownAddressBook(book));
        }
        Ok(())
    }

    pub fn contact(&self, id: ContactId) -> Result<StoredContact, Error> {
        let mut contact = self
            .connection
            .query_row(
                "SELECT address_book_id, remote_id, version, vcard, display_name
                 FROM contacts WHERE id = ?1",
                [id.0],
                |row| {
                    Ok(StoredContact {
                        id,
                        address_book: AddressBookId(row.get(0)?),
                        remote_id: row.get(1)?,
                        version: row.get(2)?,
                        vcard: row.get(3)?,
                        display_name: row.get(4)?,
                        emails: Vec::new(),
                    })
                },
            )
            .optional()?
            .ok_or(Error::UnknownContact(id))?;
        contact.emails = self.contact_emails(id)?;
        Ok(contact)
    }

    /// The stored contact with this remote id in the address book.
    pub fn contact_by_remote_id(
        &self,
        book: AddressBookId,
        remote_id: &str,
    ) -> Result<Option<ContactId>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT id FROM contacts WHERE address_book_id = ?1 AND remote_id = ?2",
                params![book.0, remote_id],
                |row| row.get(0).map(ContactId),
            )
            .optional()?)
    }

    /// Stores a new contact in the address book (e.g. one made here, not yet on the server);
    /// runs in the caller's transaction if there is one.
    pub fn insert_contact(
        &self,
        book: AddressBookId,
        contact: &NewContact,
    ) -> Result<ContactId, Error> {
        self.in_transaction(|store| upsert_contact(&store.connection, book, contact))
    }

    /// Replaces the stored contact `id` in place (its id stays): its remote id, version,
    /// vCard and fields; runs in the caller's transaction if there is one.
    pub fn update_contact(&self, id: ContactId, contact: &NewContact) -> Result<(), Error> {
        self.in_transaction(|store| {
            let updated = store.connection.execute(
                "UPDATE contacts SET remote_id = ?2, version = ?3, vcard = ?4, display_name = ?5,
                     has_photo = ?6
                 WHERE id = ?1",
                params![
                    id.0,
                    contact.remote_id,
                    contact.version,
                    contact.vcard,
                    contact.fields.display_name,
                    contact.fields.has_photo
                ],
            )?;
            if updated == 0 {
                return Err(Error::UnknownContact(id));
            }
            write_emails(&store.connection, id.0, &contact.fields)
        })
    }

    /// The contacts of the address book, by name.
    pub fn contact_entries(&self, book: AddressBookId) -> Result<Vec<ContactEntry>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, display_name,
                 (SELECT email FROM contact_emails WHERE contact_id = contacts.id ORDER BY id
                  LIMIT 1),
                 has_photo, version
             FROM contacts WHERE address_book_id = ?1
             ORDER BY display_name IS NULL, display_name COLLATE NOCASE, id",
        )?;
        let entries = statement
            .query_map([book.0], |row| {
                Ok(ContactEntry {
                    id: ContactId(row.get(0)?),
                    address_book: book,
                    display_name: row.get(1)?,
                    email: row.get(2)?,
                    has_photo: row.get(3)?,
                    version: row.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(entries)
    }

    /// Takes back the photo mark of a contact that turned out to have no photo (a mark from
    /// before the mark was read from the parsed vCard, see `schema_v5.sql`), if the stored
    /// contact is still the one that was read, with this `version` and `vcard`: a sync, a local
    /// edit or the replay of a queued change that stored another since has set the mark from
    /// its own vCard. Returns whether the mark was cleared.
    pub fn clear_has_photo(
        &self,
        id: ContactId,
        version: &str,
        vcard: &str,
    ) -> Result<bool, Error> {
        let cleared = self.connection.execute(
            "UPDATE contacts SET has_photo = 0 WHERE id = ?1 AND version = ?2 AND vcard = ?3",
            params![id.0, version, vcard],
        )?;
        Ok(cleared > 0)
    }

    /// Deletes a contact (after it was deleted on the server).
    pub fn remove_contact(&self, id: ContactId) -> Result<(), Error> {
        self.connection
            .execute("DELETE FROM contacts WHERE id = ?1", [id.0])?;
        Ok(())
    }

    fn contact_emails(&self, id: ContactId) -> Result<Vec<String>, Error> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT email FROM contact_emails WHERE contact_id = ?1 ORDER BY id")?;
        let emails = statement
            .query_map([id.0], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(emails)
    }

    /// Addresses of contacts whose name or address has words starting with the words of
    /// `query`, best matches first.
    pub fn search_contacts(&self, query: &str, limit: usize) -> Result<Vec<ContactMatch>, Error> {
        let Some(fts_query) = search::fts_query(query) else {
            return Ok(Vec::new());
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT contact_emails.contact_id, contacts.display_name, contact_emails.email
             FROM contact_search
             JOIN contact_emails ON contact_emails.id = contact_search.rowid
             JOIN contacts ON contacts.id = contact_emails.contact_id
             WHERE contact_search MATCH ?1
             ORDER BY contact_search.rank, contacts.display_name COLLATE NOCASE LIMIT ?2",
        )?;
        let matches = statement
            .query_map(params![fts_query, limit], |row| {
                Ok(ContactMatch {
                    contact: ContactId(row.get(0)?),
                    name: row.get(1)?,
                    email: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(matches)
    }

    /// The From, To and Cc headers (as stored) of the newest messages whose senders or
    /// recipients have words starting with the words of `query`.
    pub fn correspondent_headers(&self, query: &str, limit: usize) -> Result<Vec<String>, Error> {
        let Some(fts_query) = search::fts_query(query) else {
            return Ok(Vec::new());
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT from_header, to_header, cc_header FROM messages
             WHERE hidden = 0 AND id IN (
                 SELECT rowid FROM message_search WHERE message_search MATCH ?1
             )
             ORDER BY internal_date DESC LIMIT ?2",
        )?;
        let rows = statement
            .query_map(
                params![format!("{{sender recipients}} : ({fts_query})"), limit],
                |row| Ok([row.get::<_, Option<String>>(0)?, row.get(1)?, row.get(2)?]),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().flatten().flatten().collect())
    }
}

/// Inserts or replaces the contact with its addresses and their search entries.
fn upsert_contact(
    transaction: &Connection,
    book: AddressBookId,
    contact: &NewContact,
) -> Result<ContactId, Error> {
    let id: i64 = transaction
        .prepare_cached(
            "INSERT INTO contacts (address_book_id, remote_id, version, vcard, display_name, has_photo)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (address_book_id, remote_id) DO UPDATE SET version = excluded.version,
                 vcard = excluded.vcard, display_name = excluded.display_name,
                 has_photo = excluded.has_photo
             RETURNING id",
        )?
        .query_row(
            params![
                book.0,
                contact.remote_id,
                contact.version,
                contact.vcard,
                contact.fields.display_name,
                contact.fields.has_photo
            ],
            |row| row.get(0),
        )?;
    write_emails(transaction, id, &contact.fields)?;
    Ok(ContactId(id))
}

/// Replaces the addresses of the contact `id` with their search entries.
fn write_emails(connection: &Connection, id: i64, fields: &ContactFields) -> Result<(), Error> {
    connection
        .prepare_cached("DELETE FROM contact_emails WHERE contact_id = ?1")?
        .execute([id])?;
    let name = fields.display_name.as_deref().unwrap_or_default();
    for email in &fields.emails {
        let row: i64 = connection
            .prepare_cached(
                "INSERT INTO contact_emails (contact_id, email) VALUES (?1, ?2) RETURNING id",
            )?
            .query_row(params![id, email], |row| row.get(0))?;
        connection
            .prepare_cached("INSERT INTO contact_search (rowid, name, email) VALUES (?1, ?2, ?3)")?
            .execute(params![row, name, email])?;
    }
    Ok(())
}
