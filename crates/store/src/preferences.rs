//! The reader's remembered choice to show a sender's mail as HTML: per address, per domain and
//! for all mail. Keys are made by the caller ([`HtmlScope`]), lowercase.

use crate::{Error, Store};
use rusqlite::{OptionalExtension, params};

/// Whom an HTML preference is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlScope {
    /// One address.
    Sender(String),
    /// Every address of a domain.
    Domain(String),
    /// All mail without a preference of its own.
    All,
}

impl HtmlScope {
    /// The row key: the address, `@` and the domain, or `*`; trimmed and lowercase.
    fn key(&self) -> String {
        match self {
            Self::Sender(address) => address.trim().to_lowercase(),
            Self::Domain(domain) => {
                format!("@{}", domain.trim().trim_start_matches('@').to_lowercase())
            }
            Self::All => "*".to_owned(),
        }
    }
}

impl Store {
    /// The preference stored for `scope`, if any.
    pub fn html_preference(&self, scope: &HtmlScope) -> Result<Option<bool>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT show_html FROM html_preferences WHERE sender = ?1",
                params![scope.key()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Stores (`Some`) or forgets (`None`) the preference for `scope`.
    pub fn set_html_preference(&self, scope: &HtmlScope, show: Option<bool>) -> Result<(), Error> {
        match show {
            Some(show) => self.connection.execute(
                "INSERT INTO html_preferences (sender, show_html) VALUES (?1, ?2) \
                 ON CONFLICT (sender) DO UPDATE SET show_html = excluded.show_html",
                params![scope.key(), show],
            )?,
            None => self.connection.execute(
                "DELETE FROM html_preferences WHERE sender = ?1",
                params![scope.key()],
            )?,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::HtmlScope;
    use crate::Store;

    #[test]
    fn preferences_are_per_scope_and_case_insensitive() {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let alice = HtmlScope::Sender("Alice@Example.org ".to_owned());
        let domain = HtmlScope::Domain("EXAMPLE.org".to_owned());
        assert_eq!(store.html_preference(&alice).unwrap(), None);
        store.set_html_preference(&alice, Some(true)).unwrap();
        store.set_html_preference(&domain, Some(false)).unwrap();
        let lower = HtmlScope::Sender("alice@example.org".to_owned());
        assert_eq!(store.html_preference(&lower).unwrap(), Some(true));
        assert_eq!(
            store
                .html_preference(&HtmlScope::Domain("@example.org".to_owned()))
                .unwrap(),
            Some(false)
        );
        assert_eq!(store.html_preference(&HtmlScope::All).unwrap(), None);
        store.set_html_preference(&alice, None).unwrap();
        assert_eq!(store.html_preference(&lower).unwrap(), None);
    }
}
