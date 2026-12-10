//! The engine façade for contacts accounts: adding, syncing and watching them, saving and
//! deleting contacts (on the server, guarded by the stored version), and the recipient
//! suggestions of the compose window.

use crate::config::ContactsAccountConfig;
use crate::connector::Connector;
use crate::contacts::{self, ContactsCommand, ContactsContext};
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::AccountId;
use hermod_core::contacts::{AddressBookId, ContactId};
use hermod_protocol::{
    AddressBookSummary, ContactsAccountSummary, RecipientSuggestion, SuggestionSource,
};
use hermod_store::{StoredAddressBook, StoredContact};
use std::collections::HashSet;
use std::sync::{Arc, PoisonError};
use tokio::sync::{mpsc, oneshot};

/// Stored mail looked at for suggestions: the newest matching messages.
const MAIL_SUGGESTION_MESSAGES: usize = 200;

impl<C: Connector> Engine<C> {
    /// Adds the contacts accounts of the accounts file; call once after [`Engine::open`].
    pub fn with_contacts_accounts(
        self,
        accounts: Vec<ContactsAccountConfig>,
    ) -> Result<Self, Error> {
        for account in accounts {
            // Ids are unique among mail and contacts accounts (one keyring entry each), also
            // in a hand-edited accounts file.
            if self.account(&account.id).is_ok() || self.contacts_account(&account.id).is_ok() {
                return Err(Error::DuplicateAccount(account.id.to_string()));
            }
            self.store
                .run_now(|store| store.upsert_account(&account.id))?;
            self.contacts_accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .push(account);
        }
        Ok(self)
    }

    /// Adds a contacts account while running; saving it to the accounts file is the caller's
    /// job.
    pub async fn add_contacts_account(&self, account: ContactsAccountConfig) -> Result<(), Error> {
        if self.account(&account.id).is_ok() || self.contacts_account(&account.id).is_ok() {
            return Err(Error::DuplicateAccount(account.id.to_string()));
        }
        let id = account.id.clone();
        self.store
            .run(move |store| store.upsert_account(&id))
            .await?;
        let mut accounts = self
            .contacts_accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if accounts.iter().any(|known| known.id == account.id) {
            return Err(Error::DuplicateAccount(account.id.to_string()));
        }
        accounts.push(account);
        Ok(())
    }

    /// The contacts accounts with their synced address books.
    pub async fn contacts_accounts(&self) -> Result<Vec<ContactsAccountSummary>, Error> {
        let accounts = self
            .contacts_accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut summaries = Vec::with_capacity(accounts.len());
        for account in accounts {
            let id = account.id.clone();
            let books = self
                .store
                .run(move |store| store.address_books(&id))
                .await?;
            summaries.push(ContactsAccountSummary {
                id: account.id.to_string(),
                url: account.url().to_owned(),
                username: account.username().to_owned(),
                address_books: books.into_iter().map(address_book_summary).collect(),
            });
        }
        Ok(summaries)
    }

    /// Syncs every address book of the contacts account once; progress also goes out as
    /// events.
    pub async fn sync_contacts(&self, account: &AccountId) -> Result<(), Error> {
        let (reply, response) = oneshot::channel();
        self.send_contacts_command(account, ContactsCommand::Sync { reply })
            .await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Syncs the contacts account on the poll interval until [`Engine::shutdown`].
    pub async fn watch_contacts(&self, account: &AccountId) -> Result<(), Error> {
        self.send_contacts_command(account, ContactsCommand::Watch)
            .await
    }

    /// The stored contact.
    pub async fn contact(&self, contact: ContactId) -> Result<StoredContact, Error> {
        self.store.run(move |store| store.contact(contact)).await
    }

    /// Creates a contact from `vcard` in the address book (`contact` None; the vCard needs a
    /// UID) or replaces the stored contact, on the server first. The server's copy must still
    /// be the stored version, else this fails with a conflict (sync, then try again).
    pub async fn save_contact(
        &self,
        book: AddressBookId,
        contact: Option<ContactId>,
        vcard: String,
    ) -> Result<ContactId, Error> {
        let (book, contact) = self
            .store
            .run(move |store| {
                let stored = contact.map(|id| store.contact(id)).transpose()?;
                Ok((store.address_book(book)?, stored))
            })
            .await?;
        if contact
            .as_ref()
            .is_some_and(|contact| contact.address_book != book.id)
        {
            return Err(Error::InvalidContact(
                "the contact is in another address book".to_owned(),
            ));
        }
        let account = book.account.clone();
        let (reply, response) = oneshot::channel();
        let command = ContactsCommand::Save {
            book,
            contact,
            vcard,
            reply,
        };
        self.send_contacts_command(&account, command).await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Deletes the contact on the server (if it is still the stored version, else this fails
    /// with a conflict) and here.
    pub async fn delete_contact(&self, contact: ContactId) -> Result<(), Error> {
        let (book, contact) = self
            .store
            .run(move |store| {
                let contact = store.contact(contact)?;
                Ok((store.address_book(contact.address_book)?, contact))
            })
            .await?;
        let account = book.account.clone();
        let (reply, response) = oneshot::channel();
        let command = ContactsCommand::Delete {
            book,
            contact,
            reply,
        };
        self.send_contacts_command(&account, command).await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Contacts whose name or address has words starting with the words of `query`.
    pub async fn search_contacts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RecipientSuggestion>, Error> {
        let query = query.to_owned();
        let found = self
            .store
            .run(move |store| store.search_contacts(&query, limit))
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

    /// The ids of the contacts accounts.
    pub fn contacts_account_ids(&self) -> Vec<AccountId> {
        self.contacts_accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|account| account.id.clone())
            .collect()
    }

    pub fn is_contacts_account(&self, id: &AccountId) -> bool {
        self.contacts_account(id).is_ok()
    }

    pub(crate) fn contacts_account(&self, id: &AccountId) -> Result<ContactsAccountConfig, Error> {
        self.contacts_accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|account| &account.id == id)
            .cloned()
            .ok_or_else(|| Error::UnknownAccount(id.to_string()))
    }

    async fn send_contacts_command(
        &self,
        account: &AccountId,
        command: ContactsCommand,
    ) -> Result<(), Error> {
        self.contacts_commands(account)
            .await?
            .send(command)
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))
    }

    /// The command channel of the contacts account's actor, starting it first if needed.
    async fn contacts_commands(
        &self,
        account: &AccountId,
    ) -> Result<mpsc::Sender<ContactsCommand>, Error> {
        let config = self.contacts_account(account)?;
        let mut actors = self.contacts_actors.lock().await;
        let actor = actors.entry(account.clone()).or_insert_with(|| {
            contacts::spawn(ContactsContext {
                account: config,
                connector: Arc::clone(&self.connector),
                store: self.store.clone(),
                events: self.events.clone(),
                settings: self.settings,
            })
        });
        Ok(actor.commands.clone())
    }
}

fn address_book_summary(book: StoredAddressBook) -> AddressBookSummary {
    AddressBookSummary {
        id: book.id.0,
        name: book.display_name.unwrap_or(book.remote_id),
        contact_count: book.contact_count,
    }
}

/// Whether `email` is one plain address, read back unchanged as the only address of an
/// address list, without spaces or characters that separate or quote addresses: else, put
/// into the To field as `Name <email>`, it could add recipients
/// (`a@example.org>, b@example.org`) or not be one at all.
pub(crate) fn is_single_address(email: &str) -> bool {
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
