//! The engine façade for contacts: saving and deleting contacts (on the server, guarded by the
//! stored version), and the recipient suggestions of the compose window.

use crate::connector::Connector;
use crate::dav_actor::DavCommand;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::contacts::{AddressBookId, ContactId};
use hermod_protocol::{RecipientSuggestion, SuggestionSource};
use hermod_store::StoredContact;
use std::collections::HashSet;
use tokio::sync::oneshot;

/// Stored mail looked at for suggestions: the newest matching messages.
const MAIL_SUGGESTION_MESSAGES: usize = 200;

impl<C: Connector> Engine<C> {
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
        let command = DavCommand::SaveContact {
            book,
            contact,
            vcard,
            reply,
        };
        self.send_dav_command(&account, command).await?;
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
        let command = DavCommand::DeleteContact {
            book,
            contact,
            reply,
        };
        self.send_dav_command(&account, command).await?;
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
