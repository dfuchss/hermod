//! The engine façade for contacts: the contacts list and search, the editor's fields, saving
//! and deleting contacts (here at once, on the server through the account's op queue, guarded
//! by the stored version), and the recipient suggestions of the compose window.

use crate::connector::Connector;
use crate::dav_queue::{self, Deletion, Item};
use crate::engine::Engine;
use crate::error::Error;
use crate::local_contacts;
use crate::vcard;
use hermod_core::AccountId;
use hermod_core::contacts::{AddressBookId, ContactId};
use hermod_protocol::{
    ContactCard, ContactDetails, ContactListEntry, RecipientSuggestion, SuggestionSource,
};
use hermod_store::{
    ContactEntry, ContactFields, NewContact, Store, StoredAddressBook, StoredContact,
};
use std::collections::HashSet;

/// Stored mail looked at for suggestions: the newest matching messages.
const MAIL_SUGGESTION_MESSAGES: usize = 200;
/// Addresses the contacts search looks at.
const MAX_FOUND_CONTACTS: usize = 500;

/// The address book of a DAV account (or Local), if the server lets the user change it.
fn writable_book(
    store: &Store,
    book: AddressBookId,
    accounts: &[AccountId],
) -> Result<StoredAddressBook, Error> {
    let book = store.address_book(book)?;
    if !accounts.contains(&book.account) {
        return Err(Error::UnknownAccount(book.account.to_string()));
    }
    if book.read_only {
        return Err(Error::DavChange(format!(
            "The address book “{}” is read-only on the server, so its contacts cannot be changed.",
            book.display_name.as_deref().unwrap_or(&book.remote_id)
        )));
    }
    Ok(book)
}

/// Saves the contact of a DAV address book here and queues the save for its server.
fn save_queued(
    store: &Store,
    book: &StoredAddressBook,
    contact: Option<ContactId>,
    vcard: String,
    fields: ContactFields,
) -> Result<ContactId, Error> {
    let title = fields
        .display_name
        .clone()
        .unwrap_or_else(|| "Contact".to_owned());
    store.atomically(|store| {
        let mut base = None;
        let id = if let Some(id) = contact {
            let stored = store.contact(id)?;
            if stored.address_book != book.id {
                return Err(Error::InvalidContact(
                    "the contact is in another address book".to_owned(),
                ));
            }
            let changed = NewContact {
                remote_id: stored.remote_id,
                version: stored.version,
                vcard,
                fields,
            };
            base = Some(stored.vcard);
            store.update_contact(id, &changed)?;
            id
        } else {
            let new = NewContact {
                remote_id: dav_queue::pending_id(store)?,
                version: String::new(),
                vcard,
                fields,
            };
            store.insert_contact(book.id, &new)?
        };
        dav_queue::queue_save(
            store,
            &book.account,
            Item::Contact(id),
            &title,
            base.as_deref(),
        )?;
        Ok(id)
    })
}

/// The largest image, in bytes, a row of the contacts list loads: there is no image decoder here
/// to shrink a bigger one, and hundreds of big photos would weigh on the list.
const MAX_LIST_PHOTO: usize = 256 * 1024;

fn list_entry(entry: ContactEntry) -> ContactListEntry {
    ContactListEntry {
        id: entry.id.0,
        address_book: entry.address_book.0,
        name: entry.display_name,
        email: entry.email,
        has_photo: entry.has_photo,
        version: entry.version,
    }
}

impl<C: Connector> Engine<C> {
    /// The stored contact.
    pub async fn contact(&self, contact: ContactId) -> Result<StoredContact, Error> {
        self.store.run(move |store| store.contact(contact)).await
    }

    /// Creates a contact from `vcard` in the address book (`contact` None; the vCard needs a
    /// UID) or replaces the stored contact: here at once, on the server when the account's
    /// waiting changes are replayed (guarded by the stored version; see `dav_queue.rs`).
    pub async fn save_contact(
        &self,
        book: AddressBookId,
        contact: Option<ContactId>,
        vcard: String,
    ) -> Result<ContactId, Error> {
        let fields = vcard::fields(&vcard)
            .ok_or_else(|| Error::InvalidContact("the contact is no valid vCard".to_owned()))?;
        if contact.is_none() && vcard::uid(&vcard).is_none() {
            return Err(Error::InvalidContact(
                "a new contact needs a UID in its vCard".to_owned(),
            ));
        }
        let accounts = self.contact_account_ids();
        let (account, id) = self
            .store
            .try_run(move |store| {
                let book = writable_book(store, book, &accounts)?;
                if local_contacts::is_local(&book.account) {
                    return Ok((None, local_contacts::save(store, book.id, contact, vcard)?));
                }
                let id = save_queued(store, &book, contact, vcard, fields)?;
                Ok((Some(book.account), id))
            })
            .await?;
        if let Some(account) = account {
            self.nudge_dav(&account).await;
        }
        Ok(id)
    }

    /// Deletes the contact here at once and on the server when the account's waiting changes
    /// are replayed (if the server still has the stored version; else the user chooses). A
    /// Local contact is simply deleted.
    pub async fn delete_contact(&self, contact: ContactId) -> Result<(), Error> {
        let accounts = self.contact_account_ids();
        let account = self
            .store
            .try_run(move |store| {
                let stored = store.contact(contact)?;
                let book = writable_book(store, stored.address_book, &accounts)?;
                if local_contacts::is_local(&book.account) {
                    store.remove_contact(contact)?;
                    return Ok(None);
                }
                let deletion = Deletion {
                    account: &book.account,
                    item: Item::Contact(contact),
                    collection: book.id.0,
                    remote_id: &stored.remote_id,
                    version: &stored.version,
                    title: stored.display_name.as_deref().unwrap_or("Contact"),
                    mail: Vec::new(),
                    marked: None,
                };
                dav_queue::queue_delete(store, &deletion)?;
                Ok(Some(book.account))
            })
            .await?;
        if let Some(account) = account {
            self.nudge_dav(&account).await;
        }
        Ok(())
    }

    /// Moves the contact into another address book, also one of another DAV account or Local:
    /// here at once; on the servers it is made in the target first, and only then deleted from
    /// the source (see `dav_move.rs`). Returns the contact's new id.
    pub async fn move_contact(
        &self,
        contact: ContactId,
        book: AddressBookId,
    ) -> Result<ContactId, Error> {
        let accounts = self.contact_account_ids();
        let moved = self
            .store
            .try_run(move |store| {
                // Address books have no settings of the user's own.
                let none = crate::calendar_overrides::Overrides::default();
                crate::dav_move::move_item(store, Item::Contact(contact), book.0, &accounts, &none)
            })
            .await?;
        self.nudge_after_move(&moved).await;
        match moved.copy {
            Item::Contact(id) => Ok(id),
            Item::Event(_) => Err(Error::InvalidContact("the move made no contact".to_owned())),
        }
    }

    /// The contacts of every address book of the DAV accounts and of Local, by address book and
    /// name; not the Local contacts moving to a DAV address book (see `local_contacts.rs`).
    pub async fn contact_list(&self) -> Result<Vec<ContactListEntry>, Error> {
        let accounts = self.contact_account_ids();
        self.store
            .try_run(move |store| {
                let moving = local_contacts::moving(store, &accounts)?;
                let mut entries = Vec::new();
                for account in &accounts {
                    for book in store.address_books(account)? {
                        entries.extend(
                            store
                                .contact_entries(book.id)?
                                .into_iter()
                                .filter(|entry| !moving.contains(&entry.id.0))
                                .map(list_entry),
                        );
                    }
                }
                Ok(entries)
            })
            .await
    }

    /// The contacts whose name or address has words starting with the words of `query` (the
    /// address search of the recipient suggestions, and the names of contacts without one).
    pub async fn find_contacts(&self, query: &str) -> Result<Vec<ContactListEntry>, Error> {
        let words = query_words(query);
        if words.is_empty() {
            return self.contact_list().await;
        }
        let owned = query.to_owned();
        let found: HashSet<i64> = self
            .store
            .run(move |store| store.search_contacts(&owned, MAX_FOUND_CONTACTS))
            .await?
            .into_iter()
            .map(|found| found.contact.0)
            .collect();
        let mut entries = self.contact_list().await?;
        entries.retain(|entry| {
            found.contains(&entry.id)
                || matches_words(
                    &words,
                    entry.name.as_deref(),
                    entry.email.as_deref().unwrap_or_default(),
                )
        });
        Ok(entries)
    }

    /// The contact with the fields the editor shows.
    pub async fn contact_details(&self, contact: ContactId) -> Result<ContactDetails, Error> {
        let (stored, book, pending) = self
            .store
            .try_run(move |store| {
                let stored = store.contact(contact)?;
                let book = store.address_book(stored.address_book)?;
                let pending = dav_queue::is_pending(store, Item::Contact(contact))?;
                Ok((stored, book, pending))
            })
            .await?;
        let (card, photo) = vcard::card(&stored.vcard)
            .ok_or_else(|| Error::InvalidContact("the contact is no readable vCard".to_owned()))?;
        Ok(ContactDetails {
            id: stored.id.0,
            address_book: book.id.0,
            address_book_name: book.display_name.unwrap_or(book.remote_id),
            read_only: book.read_only,
            card,
            photo,
            pending,
        })
    }

    /// The contact's inline photo as a `data:` URL for its row of the list (a raster image only;
    /// a photo given as a link is never fetched, and one whose bytes are no raster image is
    /// refused); None if it has none, or it is above [`MAX_LIST_PHOTO`]: the list shows initials
    /// then, and the contact's page the photo. A contact found to have no photo loses its mark
    /// in the list (stores of before the mark was exact may carry a false one); one with a
    /// photo too big for the list keeps it.
    pub async fn contact_photo(&self, contact: ContactId) -> Result<Option<String>, Error> {
        let stored = self.store.run(move |store| store.contact(contact)).await?;
        match vcard::list_photo(&stored.vcard, MAX_LIST_PHOTO) {
            vcard::ListPhoto::Shown(photo) => Ok(Some(photo)),
            vcard::ListPhoto::TooLarge => Ok(None),
            vcard::ListPhoto::Missing => {
                let (version, vcard) = (stored.version, stored.vcard);
                self.store
                    .run(move |store| store.clear_has_photo(contact, &version, &vcard))
                    .await?;
                Ok(None)
            }
        }
    }

    /// Creates a contact with the editor's fields in the address book.
    pub async fn create_contact(
        &self,
        book: AddressBookId,
        card: &ContactCard,
    ) -> Result<ContactId, Error> {
        let text = vcard::new_card(card).map_err(Error::InvalidContact)?;
        self.save_contact(book, None, text).await
    }

    /// Writes the editor's fields into the stored contact; everything else in its vCard stays.
    pub async fn update_contact(
        &self,
        contact: ContactId,
        card: &ContactCard,
    ) -> Result<(), Error> {
        let stored = self.contact(contact).await?;
        let text = vcard::edit_card(&stored.vcard, card).map_err(Error::InvalidContact)?;
        if text == stored.vcard {
            return Ok(());
        }
        self.save_contact(stored.address_book, Some(contact), text)
            .await
            .map(drop)
    }

    /// Contacts whose name or address has words starting with the words of `query`; not the
    /// Local contacts hidden while they move to a DAV address book (their copies are found).
    pub async fn search_contacts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RecipientSuggestion>, Error> {
        let query = query.to_owned();
        let accounts = self.contact_account_ids();
        let found = self
            .store
            .try_read(move |store| {
                let moving = local_contacts::moving(store, &accounts)?;
                let mut found = store.search_contacts(&query, limit + moving.len())?;
                found.retain(|found| !moving.contains(&found.contact.0));
                found.truncate(limit);
                Ok::<_, Error>(found)
            })
            .await?;
        Ok(found
            .into_iter()
            .map(|found| RecipientSuggestion {
                name: found.name,
                email: found.email,
                source: SuggestionSource::Contact,
            })
            .collect())
    }

    /// Recipients for what the user typed: contacts first, then addresses from stored mail
    /// (senders and recipients of the newest matching messages), each address once.
    pub async fn recipient_suggestions(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RecipientSuggestion>, Error> {
        // The same address may be in several contacts or address books: shown once.
        let mut seen: HashSet<String> = HashSet::new();
        let mut suggestions: Vec<RecipientSuggestion> = self
            .search_contacts(query, limit)
            .await?
            .into_iter()
            .filter(|suggestion| seen.insert(suggestion.email.to_lowercase()))
            .collect();
        if suggestions.len() >= limit {
            return Ok(suggestions);
        }
        let words = query_words(query);
        let owned_query = query.to_owned();
        let headers = self
            .store
            .run(move |store| store.correspondent_headers(&owned_query, MAIL_SUGGESTION_MESSAGES))
            .await?;
        for mailbox in headers
            .iter()
            .flat_map(|header| hermod_mime::parse_mailboxes(header))
        {
            if suggestions.len() >= limit {
                break;
            }
            if matches_words(&words, mailbox.name.as_deref(), &mailbox.email)
                && is_single_address(&mailbox.email)
                && seen.insert(mailbox.email.to_lowercase())
            {
                suggestions.push(RecipientSuggestion {
                    name: mailbox.name,
                    email: mailbox.email,
                    source: SuggestionSource::Mail,
                });
            }
        }
        Ok(suggestions)
    }
}

/// Whether `email` is one plain address, read back unchanged as the only address of an
/// address list, without spaces or characters that separate or quote addresses: else, put
/// into the To field as `Name <email>`, it could add recipients
/// (`a@example.org>, b@example.org`) or not be one at all.
pub fn is_single_address(email: &str) -> bool {
    !email.chars().any(|character| {
        character.is_control() || character.is_whitespace() || "<>,;\"()[]\\".contains(character)
    }) && matches!(
        hermod_mime::parse_mailboxes(&format!("<{email}>")).as_slice(),
        [only] if only.email == email && only.name.is_none()
    )
}

/// The lowercased words of the query, split like the search splits them (at anything that is
/// not a letter or digit).
fn query_words(query: &str) -> Vec<String> {
    query
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether every word starts a word of the name or the address (the search matched the
/// message, not necessarily this address of it).
fn matches_words(words: &[String], name: Option<&str>, email: &str) -> bool {
    let text = format!("{} {email}", name.unwrap_or_default()).to_lowercase();
    let candidates = query_words(&text);
    !words.is_empty()
        && words.iter().all(|word| {
            candidates
                .iter()
                .any(|candidate| candidate.starts_with(word.as_str()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_single_plain_address_is_suggested() {
        assert!(is_single_address("ada@example.invalid"));
        assert!(is_single_address("ada+tag@sub.example.invalid"));
        assert!(!is_single_address(
            "ada@example.invalid>, eve@example.invalid"
        ));
        assert!(!is_single_address(
            "ada@example.invalid, eve@example.invalid"
        ));
        assert!(!is_single_address("Eve <eve@example.invalid"));
        assert!(!is_single_address(
            "ada@example.invalid\r\nBcc: eve@example.invalid"
        ));
        assert!(!is_single_address("ada @example.invalid"));
        assert!(!is_single_address(""));
    }

    #[test]
    fn every_query_word_must_start_a_word_of_name_or_address() {
        let words = query_words("gra hop");
        assert!(matches_words(
            &words,
            Some("Grace Hopper"),
            "g@navy.example"
        ));
        assert!(!matches_words(&words, Some("Grace"), "grace@navy.example"));
        assert!(matches_words(
            &query_words("navy"),
            None,
            "grace@navy.example"
        ));
        assert!(!matches_words(
            &query_words("avy"),
            None,
            "grace@navy.example"
        ));
        assert!(!matches_words(
            &query_words(" "),
            None,
            "grace@navy.example"
        ));
    }
}
