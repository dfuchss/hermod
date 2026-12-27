//! Core types of Hermod: IDs, configuration and errors.

pub mod calendar;
pub mod collections;
pub mod contacts;
pub mod loopback;
mod mail;
pub mod tcp;
#[cfg(feature = "test-roots")]
pub mod test_roots;

// The extra roots are for tests only: a build with optimizations and without debug assertions
// (a release build) must never carry them, whatever pulled the feature in.
#[cfg(all(feature = "test-roots", not(debug_assertions)))]
compile_error!("the test-only feature `test-roots` must not be enabled in a release build");

pub use mail::{Flags, MailboxId, MessageId, ModSeq, Uid, UidValidity};

use serde::{Deserialize, Serialize};
use std::fmt;

/// Everything that can go wrong in the core crates.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("an account id must not be empty")]
    EmptyAccountId,
}

/// Stable identifier of a configured mail account.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountId(String);

impl AccountId {
    pub fn new(value: impl Into<String>) -> Result<Self, Error> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(Error::EmptyAccountId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_id_displays_its_value() {
        let id = AccountId::new("private").unwrap();
        assert_eq!(id.to_string(), "private");
    }

    #[test]
    fn account_id_serializes_as_plain_string() {
        let id = AccountId::new("work").unwrap();
        assert_eq!(serde_json::to_string(&id).unwrap(), r#""work""#);
    }

    #[test]
    fn blank_account_id_is_rejected() {
        assert_eq!(AccountId::new("  "), Err(Error::EmptyAccountId));
    }
}
