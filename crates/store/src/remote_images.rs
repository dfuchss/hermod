//! Who may make the reader load remote images: senders by address and by domain (keys made
//! like the HTML preferences', lowercase), and whether plain `http` is allowed.

use crate::{Error, Store};
use rusqlite::{OptionalExtension, params};

/// A sender on the remote-image list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteImageSender {
    /// One address.
    Address(String),
    /// Every address of a domain.
    Domain(String),
}

impl RemoteImageSender {
    /// The row key: the address, or `@` and the domain; trimmed and lowercase.
    fn key(&self) -> String {
        match self {
            Self::Address(address) => address.trim().to_lowercase(),
            Self::Domain(domain) => {
                format!("@{}", domain.trim().trim_start_matches('@').to_lowercase())
            }
        }
    }

    fn from_key(key: String) -> Self {
        match key.strip_prefix('@') {
            Some(domain) => Self::Domain(domain.to_owned()),
            None => Self::Address(key),
        }
    }
}

impl Store {
    /// Every sender on the list, domains first, by name.
    pub fn remote_image_senders(&self) -> Result<Vec<RemoteImageSender>, Error> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT sender FROM remote_image_senders ORDER BY sender")?;
        let keys = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(keys.into_iter().map(RemoteImageSender::from_key).collect())
    }

    /// Puts `sender` on the list (`allow`) or takes it off.
    pub fn set_remote_image_sender(
        &self,
        sender: &RemoteImageSender,
        allow: bool,
    ) -> Result<(), Error> {
        let sql = if allow {
            "INSERT INTO remote_image_senders (sender) VALUES (?1) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM remote_image_senders WHERE sender = ?1"
        };
        self.connection.execute(sql, params![sender.key()])?;
        Ok(())
    }

    /// Whether the address `address` or its domain is on the list.
    pub fn remote_images_allowed(&self, address: &str) -> Result<bool, Error> {
        let address = RemoteImageSender::Address(address.to_owned()).key();
        let Some((_, domain)) = address.rsplit_once('@') else {
            return Ok(false);
        };
        let domain = RemoteImageSender::Domain(domain.to_owned()).key();
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM remote_image_senders WHERE sender IN (?1, ?2)",
                params![address, domain],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Whether remote images may also be fetched over plain `http`.
    pub fn remote_images_over_http(&self) -> Result<bool, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT allow_http FROM remote_image_settings WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    pub fn set_remote_images_over_http(&self, allow: bool) -> Result<(), Error> {
        self.connection.execute(
            "INSERT INTO remote_image_settings (id, allow_http) VALUES (1, ?1)
             ON CONFLICT (id) DO UPDATE SET allow_http = excluded.allow_http",
            params![allow],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::RemoteImageSender;
    use crate::Store;

    #[test]
    fn senders_and_domains_are_listed_case_insensitively() {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        assert!(!store.remote_images_allowed("news@shop.example").unwrap());
        let sender = RemoteImageSender::Address(" News@Shop.example".to_owned());
        store.set_remote_image_sender(&sender, true).unwrap();
        store.set_remote_image_sender(&sender, true).unwrap();
        assert!(store.remote_images_allowed("news@shop.EXAMPLE").unwrap());
        assert!(!store.remote_images_allowed("other@shop.example").unwrap());
        let domain = RemoteImageSender::Domain("@Club.example".to_owned());
        store.set_remote_image_sender(&domain, true).unwrap();
        assert!(store.remote_images_allowed("anyone@club.example").unwrap());
        // A subdomain or a look-alike is not the domain.
        assert!(
            !store
                .remote_images_allowed("anyone@mail.club.example")
                .unwrap()
        );
        assert!(!store.remote_images_allowed("club.example").unwrap());
        assert_eq!(
            store.remote_image_senders().unwrap(),
            [
                RemoteImageSender::Domain("club.example".to_owned()),
                RemoteImageSender::Address("news@shop.example".to_owned()),
            ]
        );
        store.set_remote_image_sender(&sender, false).unwrap();
        assert!(!store.remote_images_allowed("news@shop.example").unwrap());
    }

    #[test]
    fn plain_http_is_off_until_allowed() {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        assert!(!store.remote_images_over_http().unwrap());
        store.set_remote_images_over_http(true).unwrap();
        assert!(store.remote_images_over_http().unwrap());
        store.set_remote_images_over_http(false).unwrap();
        assert!(!store.remote_images_over_http().unwrap());
    }
}
