//! Pinned recipient keys: one `OpenPGP` fingerprint per address (lowercase), so a key that
//! changes is noticed instead of used silently.

use crate::{Error, Store};
use rusqlite::{OptionalExtension, params};

impl Store {
    /// The fingerprint pinned for `address` (compared case-insensitively).
    pub fn pinned_key(&self, address: &str) -> Result<Option<String>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT fingerprint FROM recipient_keys WHERE address = ?1",
                [address.trim().to_lowercase()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Pins `fingerprint` for `address`, replacing an earlier pin.
    pub fn pin_key(&self, address: &str, fingerprint: &str) -> Result<(), Error> {
        self.connection.execute(
            "INSERT INTO recipient_keys (address, fingerprint) VALUES (?1, ?2) \
             ON CONFLICT (address) DO UPDATE SET fingerprint = excluded.fingerprint, \
             pinned_at = unixepoch()",
            params![address.trim().to_lowercase(), fingerprint],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::Store;

    #[test]
    fn pins_are_per_address_case_insensitive_and_replaceable() {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.pinned_key("bob@example.org").unwrap(), None);
        store.pin_key("Bob@Example.org", "AAAA").unwrap();
        assert_eq!(
            store.pinned_key("bob@example.org").unwrap().as_deref(),
            Some("AAAA")
        );
        store.pin_key("bob@example.org", "BBBB").unwrap();
        assert_eq!(
            store.pinned_key(" BOB@example.org").unwrap().as_deref(),
            Some("BBBB")
        );
        assert_eq!(store.pinned_key("alice@example.org").unwrap(), None);
    }
}
