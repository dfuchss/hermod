//! DAV accounts (e.g. Nextcloud): one login for address books and calendars.

use crate::{AddressBookSummary, CalendarSummary};
use serde::{Deserialize, Serialize};
use std::fmt;

/// A configured DAV account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DavAccountSummary {
    pub id: String,
    pub url: String,
    pub username: String,
    /// Whether its address books are synced.
    pub sync_contacts: bool,
    /// Whether its calendars are synced.
    pub sync_calendars: bool,
    /// The synced address books; empty before the first sync.
    pub address_books: Vec<AddressBookSummary>,
    /// The synced calendars; empty before the first sync.
    pub calendars: Vec<CalendarSummary>,
    /// Plain HTTP to this computer is allowed (set in the accounts file for local test
    /// servers): the UI marks the account as an insecure local test connection.
    #[serde(default)]
    pub insecure_local_test: bool,
}

/// The add-DAV-account form of the UI. `Debug` leaves the password out.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDavAccount {
    /// Short name of the account, e.g. `cloud`.
    pub id: String,
    /// `https://` URL of the server (e.g. `https://cloud.example.org`) or its DAV root.
    pub url: String,
    pub username: String,
    /// For Nextcloud an app password.
    pub password: String,
    /// Sync the address books.
    pub contacts: bool,
    /// Sync the calendars.
    pub calendars: bool,
}

impl fmt::Debug for NewDavAccount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NewDavAccount")
            .field("id", &self.id)
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("contacts", &self.contacts)
            .field("calendars", &self.calendars)
            .finish()
    }
}

/// Result of adding a DAV account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedDavAccount {
    pub account: DavAccountSummary,
    /// Why the password could not be stored in the OS keyring; it is then kept for this
    /// session only.
    pub keyring_error: Option<String>,
}

/// What one sync of an address book or calendar changed in the offline store.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemCounts {
    /// New or changed contacts or events.
    pub changed: u32,
    pub removed: u32,
    /// Items that are no readable vCard or iCalendar; kept, but not shown.
    pub skipped: u32,
    /// The server no longer knew the sync state: everything was compared again.
    pub reset: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_of_the_form_is_not_printed() {
        let form = NewDavAccount {
            password: "hunter2".to_owned(),
            ..NewDavAccount::default()
        };
        assert!(!format!("{form:?}").contains("hunter2"));
    }
}
