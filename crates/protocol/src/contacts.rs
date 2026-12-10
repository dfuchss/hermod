//! Contacts accounts, their address books and recipient suggestions.

use serde::{Deserialize, Serialize};
use std::fmt;

/// A configured contacts account (e.g. a Nextcloud `CardDAV` server).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactsAccountSummary {
    pub id: String,
    pub url: String,
    pub username: String,
    /// The synced address books; empty before the first sync.
    pub address_books: Vec<AddressBookSummary>,
}

/// A synced address book.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressBookSummary {
    pub id: i64,
    pub name: String,
    pub contact_count: u64,
}

/// The add-contacts-account form of the UI. `Debug` leaves the password out.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewContactsAccount {
    /// Short name of the account, e.g. `cloud`.
    pub id: String,
    /// `https://` URL of the server (e.g. `https://cloud.example.org`) or its DAV root.
    pub url: String,
    pub username: String,
    /// For Nextcloud an app password.
    pub password: String,
}

impl fmt::Debug for NewContactsAccount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NewContactsAccount")
            .field("id", &self.id)
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Result of adding a contacts account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedContactsAccount {
    pub account: ContactsAccountSummary,
    /// Why the password could not be stored in the OS keyring; it is then kept for this
    /// session only.
    pub keyring_error: Option<String>,
}

/// What one sync of an address book changed in the offline store.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactCounts {
    /// New or changed contacts.
    pub changed: u32,
    pub removed: u32,
    /// Contacts that are no readable vCard; kept, but not suggested.
    pub skipped: u32,
    /// The server no longer knew the sync state: everything was compared again.
    pub reset: bool,
}

/// Where a suggested recipient comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SuggestionSource {
    Contact,
    /// An address seen in stored mail.
    Mail,
}

/// A recipient the compose window suggests while typing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientSuggestion {
    pub name: Option<String>,
    pub email: String,
    pub source: SuggestionSource,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_of_the_form_is_not_printed() {
        let form = NewContactsAccount {
            password: "hunter2".to_owned(),
            ..NewContactsAccount::default()
        };
        assert!(!format!("{form:?}").contains("hunter2"));
    }
}
