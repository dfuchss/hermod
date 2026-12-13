//! Address books and recipient suggestions.

use serde::{Deserialize, Serialize};

/// The account id of the Local address book: Hermod's own, kept only in its store and synced
/// nowhere. Mail and DAV accounts cannot take this id.
pub const LOCAL_ACCOUNT: &str = "hermod:local";

/// The remote id of the Local address book. No server produces it: a DAV collection's id is
/// the path of its URL (starting with `/`).
pub const LOCAL_ADDRESS_BOOK: &str = "hermod:local";

/// A synced address book, or the Local one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressBookSummary {
    pub id: i64,
    /// The DAV account.
    #[serde(default)]
    pub account: String,
    pub name: String,
    pub contact_count: u64,
    /// The server lets the user read but not change it.
    pub read_only: bool,
    /// New contacts go here (the default the user chose; it is synced and writable). Local is
    /// the default when chosen, and when no DAV address book can take new contacts.
    #[serde(default)]
    pub default: bool,
    /// The Local address book (account [`LOCAL_ACCOUNT`]): on this device only.
    #[serde(default)]
    pub local: bool,
}

/// A contact as the contacts list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactListEntry {
    pub id: i64,
    pub address_book: i64,
    /// The name to show; None if the vCard has none.
    pub name: Option<String>,
    /// The first email address, if any.
    pub email: Option<String>,
    /// The vCard has an inline photo: the list asks for it (`contact_photo`) row by row, so the
    /// list itself stays small. A photo above the list's size limit is still marked: the list
    /// then shows initials, and the contact's page the photo.
    #[serde(default)]
    pub has_photo: bool,
    /// The version of the contact on the server, which changes when its photo may have: a list
    /// that kept a photo asks again when it differs.
    #[serde(default)]
    pub version: String,
}

/// An email address or phone number with its label (`home`, `work`, `cell`, ...; None: none).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabeledValue {
    pub label: Option<String>,
    pub value: String,
}

/// A postal address (vCard ADR) with its label.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostalAddress {
    pub label: Option<String>,
    pub street: String,
    pub locality: String,
    pub region: String,
    pub postal_code: String,
    pub country: String,
}

/// The fields of a contact the app edits; everything else in the vCard is kept as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactCard {
    /// The name to show (FN).
    pub formatted_name: String,
    pub given_name: String,
    pub family_name: String,
    pub organization: String,
    pub emails: Vec<LabeledValue>,
    pub phones: Vec<LabeledValue>,
    pub addresses: Vec<PostalAddress>,
    /// `YYYY-MM-DD`, or `--MM-DD` without a year; None: none.
    pub birthday: Option<String>,
    pub note: String,
}

/// A stored contact with what the editor needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactDetails {
    pub id: i64,
    pub address_book: i64,
    pub address_book_name: String,
    /// The address book is read-only on the server: the contact cannot be changed.
    pub read_only: bool,
    pub card: ContactCard,
    /// The photo as a `data:` URL, if the vCard holds one inline (never fetched from a URL).
    pub photo: Option<String>,
    /// A change waits to be saved on the server (offline, or a conflict to resolve).
    pub pending: bool,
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
