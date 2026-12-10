//! Address books and recipient suggestions.

use serde::{Deserialize, Serialize};

/// A synced address book.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressBookSummary {
    pub id: i64,
    pub name: String,
    pub contact_count: u64,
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
