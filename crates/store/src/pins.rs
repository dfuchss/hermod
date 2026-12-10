//! Pinned recipient keys: one fingerprint per address (lowercase) and protection scheme (an
//! `OpenPGP` key, an S/MIME certificate), so a key that changes is noticed instead of used
//! silently.

use crate::{Error, Store};
use hermod_protocol::{PinnedKey, ProtectionScheme};
use rusqlite::{OptionalExtension, params};

impl Store {
    /// The fingerprint pinned for `address` (compared case-insensitively) in `scheme`.
    pub fn pinned_key(
        &self,
        scheme: ProtectionScheme,
        address: &str,
    ) -> Result<Option<String>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT fingerprint FROM recipient_keys WHERE address = ?1 AND scheme = ?2",
                params![address.trim().to_lowercase(), scheme.id()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Pins `fingerprint` for `address` in `scheme`, replacing an earlier pin of that scheme.
    pub fn pin_key(
        &self,
        scheme: ProtectionScheme,
        address: &str,
        fingerprint: &str,
    ) -> Result<(), Error> {
        self.connection.execute(
            "INSERT INTO recipient_keys (address, scheme, fingerprint) VALUES (?1, ?2, ?3) \
             ON CONFLICT (address, scheme) DO UPDATE SET fingerprint = excluded.fingerprint, \
             pinned_at = unixepoch()",
            params![address.trim().to_lowercase(), scheme.id(), fingerprint],
        )?;
        Ok(())
    }

    /// Every pinned key, by address.
    pub fn pinned_keys(&self) -> Result<Vec<PinnedKey>, Error> {
        let mut statement = self.connection.prepare(
            "SELECT address, scheme, fingerprint, pinned_at FROM recipient_keys \
             ORDER BY address, scheme",
        )?;
        let rows = statement.query_map([], |row| {
            let scheme: String = row.get(1)?;
            Ok((row.get(0)?, scheme, row.get(2)?, row.get(3)?))
        })?;
        let mut pins = Vec::new();
        for row in rows {
            let (address, scheme, fingerprint, pinned_at) = row?;
            let scheme = match scheme.as_str() {
                "smime" => ProtectionScheme::Smime,
                _ => ProtectionScheme::OpenPgp,
            };
            pins.push(PinnedKey {
                address,
                scheme,
                fingerprint,
                pinned_at,
            });
        }
        Ok(pins)
    }

    /// Forgets the pin of `address` in `scheme`: the next key used for it is pinned anew.
    pub fn forget_pin(&self, scheme: ProtectionScheme, address: &str) -> Result<(), Error> {
        self.connection.execute(
            "DELETE FROM recipient_keys WHERE address = ?1 AND scheme = ?2",
            params![address.trim().to_lowercase(), scheme.id()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::Store;
    use hermod_protocol::ProtectionScheme::{OpenPgp, Smime};

    #[test]
    fn pins_are_per_address_and_scheme_case_insensitive_and_replaceable() {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.pinned_key(OpenPgp, "bob@example.org").unwrap(), None);
        store.pin_key(OpenPgp, "Bob@Example.org", "AAAA").unwrap();
        assert_eq!(
            store
                .pinned_key(OpenPgp, "bob@example.org")
                .unwrap()
                .as_deref(),
            Some("AAAA")
        );
        // An S/MIME certificate for the same address is pinned on its own.
        assert_eq!(store.pinned_key(Smime, "bob@example.org").unwrap(), None);
        store.pin_key(Smime, "bob@example.org", "CCCC").unwrap();
        store.pin_key(OpenPgp, "bob@example.org", "BBBB").unwrap();
        assert_eq!(
            store
                .pinned_key(OpenPgp, " BOB@example.org")
                .unwrap()
                .as_deref(),
            Some("BBBB")
        );
        assert_eq!(
            store
                .pinned_key(Smime, "bob@example.org")
                .unwrap()
                .as_deref(),
            Some("CCCC")
        );
        assert_eq!(
            store.pinned_key(OpenPgp, "alice@example.org").unwrap(),
            None
        );
    }

    #[test]
    fn pins_are_listed_and_forgotten_per_scheme() {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        store.pin_key(OpenPgp, "bob@example.org", "AAAA").unwrap();
        store.pin_key(Smime, "bob@example.org", "CCCC").unwrap();
        let pins = store.pinned_keys().unwrap();
        assert_eq!(pins.len(), 2);
        assert_eq!(
            (pins[1].scheme, pins[1].fingerprint.as_str()),
            (Smime, "CCCC")
        );
        store.forget_pin(OpenPgp, "BOB@example.org").unwrap();
        assert_eq!(store.pinned_key(OpenPgp, "bob@example.org").unwrap(), None);
        assert!(
            store
                .pinned_key(Smime, "bob@example.org")
                .unwrap()
                .is_some()
        );
    }
}
