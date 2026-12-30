//! DAV accounts (e.g. Nextcloud): one login for address books and calendars.

use crate::{AddressBookSummary, CalendarSummary};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Who sends the invitations, updates and cancellations of the user's own events and the
/// user's answers to invitations, for the calendars of a DAV account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InvitationsBy {
    /// The calendar server if it schedules (RFC 6638 `calendar-auto-schedule`, or Google)
    /// for the user's address, else Hermod.
    #[default]
    Automatic,
    /// Hermod, by mail (iMIP); the server is told to keep out (SCHEDULE-AGENT=CLIENT).
    Hermod,
    /// The calendar server; Hermod mails nothing.
    Server,
}

impl InvitationsBy {
    /// Whether it is the default, [`Self::Automatic`].
    #[must_use]
    pub fn is_automatic(&self) -> bool {
        *self == Self::Automatic
    }
}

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
    /// Who sends invitations and answers for its calendars.
    #[serde(default)]
    pub invitations_by: InvitationsBy,
    /// Whether its server sends invitations itself, as the last sync found out; None: not
    /// known yet.
    #[serde(default)]
    pub server_schedules: Option<bool>,
    /// Every address book and calendar the server listed (for the kinds the account syncs),
    /// synced or not, so that one switched off can be switched on again.
    #[serde(default)]
    pub collections: Vec<DavCollection>,
}

/// Address book or calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DavCollectionKind {
    AddressBook,
    Calendar,
}

/// An address book or calendar of a DAV account, as its server listed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one collection: synced, default, and read-only as shown and as the server says"
)]
pub struct DavCollection {
    pub kind: DavCollectionKind,
    /// Its URL (href) as the server lists it: the key of the user's choices.
    pub href: String,
    pub name: String,
    /// `#rrggbb`, checked (calendars).
    pub color: Option<String>,
    /// The server lets the user read but not change it.
    pub read_only: bool,
    /// Hermod syncs it (else it keeps nothing of it).
    pub synced: bool,
    /// New contacts or events go here: chosen as the default, synced and writable.
    pub default: bool,
    /// The name as the server lists it (`name` is the one Hermod shows: the user's own, if
    /// set in `overrides`).
    #[serde(default)]
    pub server_name: String,
    /// The colour as the server lists it (`color` is the one Hermod shows).
    #[serde(default)]
    pub server_color: Option<String>,
    /// The server lets the user read but not change it (`read_only` also counts the user's
    /// own read-only setting).
    #[serde(default)]
    pub server_read_only: bool,
    /// The user's own settings of a calendar, kept in Hermod only (empty: none).
    #[serde(default)]
    pub overrides: CalendarOverride,
}

/// The user's own settings of a calendar, kept in the accounts file only and never sent to
/// the server (`[dav.collections.calendar_overrides."<href>"]`); no sync changes them. Empty
/// (the default): the calendar is as the server has it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarOverride {
    /// Hermod treats the calendar as read-only although the server would take changes: no
    /// new events, no changes, no moves and no invitations go into it, and it is no default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// `#rrggbb` shown instead of the server's colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Shown instead of the server's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl CalendarOverride {
    /// Nothing set: the calendar is as the server has it.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Sets the user's own settings of a calendar (empty ones: as the server has it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarOverrideChange {
    pub account: String,
    /// The calendar's URL as [`DavCollection::href`] has it.
    pub href: String,
    pub settings: CalendarOverride,
}

/// Switches the sync of an address book or calendar on or off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DavCollectionSync {
    pub account: String,
    pub kind: DavCollectionKind,
    pub href: String,
    pub synced: bool,
}

/// Chooses the default address book or calendar (`href` None: no default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DavCollectionDefault {
    pub account: String,
    pub kind: DavCollectionKind,
    pub href: Option<String>,
}

/// Part of the error that refuses switching off contacts or calendars of a DAV account while
/// changes of theirs wait for the server: the settings then offer to discard them.
pub const WAITING_CHANGES: &str = "has changes that have not reached the server yet";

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
    /// Who sends invitations and answers for its calendars.
    #[serde(default)]
    pub invitations_by: InvitationsBy,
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
            .field("invitations_by", &self.invitations_by)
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

/// What a waiting change is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DavItemKind {
    Contact,
    Event,
}

/// Why a change to a contact or event waits for the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind", content = "reason")]
pub enum DavProblem {
    /// Someone changed it on the server since the user's change was made.
    ChangedThere,
    /// Someone deleted it on the server.
    DeletedThere,
    /// The server refused the change.
    Refused(String),
}

/// A change to a contact or event the server did not take, waiting for the user's choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DavConflict {
    /// Names the change for [`ConflictChoice`].
    pub id: i64,
    pub account: String,
    pub kind: DavItemKind,
    /// The stored contact or event; None for a deletion.
    pub item: Option<i64>,
    pub title: String,
    /// The user deleted it (else changed or created it).
    pub deletion: bool,
    pub problem: DavProblem,
    /// Keeping the user's version also keeps the server's changes to what the user did not
    /// edit (a contact whose base version is known); else it replaces theirs as a whole.
    #[serde(default)]
    pub keeps_their_changes: bool,
    /// A deletion of a contact the user moved to Local: the Local copy stays either way.
    #[serde(default)]
    pub moved_to_local: bool,
}

/// How the user settles a [`DavConflict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConflictChoice {
    /// Save the user's version over the server's (or try a refused change again).
    KeepMine,
    /// Drop the user's change and take the server's version.
    TakeTheirs,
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
