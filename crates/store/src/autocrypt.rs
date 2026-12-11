//! Autocrypt peers (Autocrypt Level 1, "Peer State") and the stored DKIM/DMARC result of a
//! message. The store keeps the state and applies the spec's update rules; what a header says
//! and what a key holds is the engine's to find out.

use crate::{Error, Store};
use hermod_core::MessageId;
use rusqlite::{OptionalExtension, Row, params};

/// What Hermod knows about one address's Autocrypt key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocryptPeer {
    /// Lowercase.
    pub address: String,
    pub last_seen: i64,
    pub autocrypt_timestamp: Option<i64>,
    /// The key of the newest Autocrypt header (binary `OpenPGP`).
    pub keydata: Option<Vec<u8>>,
    pub prefer_encrypt_mutual: bool,
    pub gossip_timestamp: Option<i64>,
    pub gossip_keydata: Option<Vec<u8>>,
}

/// One `Autocrypt` header's content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutocryptKey<'a> {
    pub keydata: &'a [u8],
    pub prefer_encrypt_mutual: bool,
}

fn peer(row: &Row<'_>) -> rusqlite::Result<AutocryptPeer> {
    Ok(AutocryptPeer {
        address: row.get(0)?,
        last_seen: row.get(1)?,
        autocrypt_timestamp: row.get(2)?,
        keydata: row.get(3)?,
        prefer_encrypt_mutual: row.get(4)?,
        gossip_timestamp: row.get(5)?,
        gossip_keydata: row.get(6)?,
    })
}

fn normalized(address: &str) -> String {
    address.trim().to_lowercase()
}

impl Store {
    pub fn autocrypt_peer(&self, address: &str) -> Result<Option<AutocryptPeer>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT address, last_seen, autocrypt_timestamp, keydata, prefer_encrypt_mutual,
                        gossip_timestamp, gossip_keydata
                 FROM autocrypt_peers WHERE address = ?1",
                [normalized(address)],
                peer,
            )
            .optional()?)
    }

    /// When `message` arrived (its internal date), unless it lies in a Junk mailbox: mail
    /// filed as spam changes nobody's Autocrypt state. None for such mail or an unknown id.
    pub fn autocrypt_arrival(&self, message: MessageId) -> Result<Option<i64>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT messages.internal_date FROM messages
                 JOIN mailboxes ON mailboxes.id = messages.mailbox_id
                 WHERE messages.id = ?1 AND coalesce(mailboxes.special_use, '') != '\\Junk'",
                [message.0],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Mail from `address` with the effective date `date` arrived, with or without a valid
    /// `Autocrypt` header (Level 1, "Updating Autocrypt Peer State"): mail older than the
    /// newest header changes nothing; newer mail moves `last_seen`, and a header in it
    /// replaces the key and its preference. An address is only tracked once it sent a header.
    pub fn observe_autocrypt(
        &self,
        address: &str,
        date: i64,
        header: Option<AutocryptKey<'_>>,
    ) -> Result<(), Error> {
        let address = normalized(address);
        match header {
            None => {
                self.connection.execute(
                    "UPDATE autocrypt_peers SET last_seen = ?2
                     WHERE address = ?1 AND last_seen < ?2
                         AND coalesce(autocrypt_timestamp, ?2) <= ?2",
                    params![address, date],
                )?;
            }
            Some(key) => {
                self.connection.execute(
                    "INSERT INTO autocrypt_peers
                         (address, last_seen, autocrypt_timestamp, keydata, prefer_encrypt_mutual)
                     VALUES (?1, ?2, ?2, ?3, ?4)
                     ON CONFLICT (address) DO UPDATE SET
                         last_seen = max(last_seen, excluded.last_seen),
                         autocrypt_timestamp = excluded.autocrypt_timestamp,
                         keydata = excluded.keydata,
                         prefer_encrypt_mutual = excluded.prefer_encrypt_mutual
                     WHERE coalesce(autocrypt_timestamp, -1) < excluded.autocrypt_timestamp",
                    params![address, date, key.keydata, key.prefer_encrypt_mutual],
                )?;
            }
        }
        Ok(())
    }

    /// An `Autocrypt-Gossip` header about `address` in verified encrypted mail of effective
    /// date `date`: kept if it is newer than the gossip known so far.
    pub fn observe_gossip(&self, address: &str, date: i64, keydata: &[u8]) -> Result<(), Error> {
        self.connection.execute(
            "INSERT INTO autocrypt_peers (address, last_seen, gossip_timestamp, gossip_keydata)
             VALUES (?1, 0, ?2, ?3)
             ON CONFLICT (address) DO UPDATE SET
                 gossip_timestamp = excluded.gossip_timestamp,
                 gossip_keydata = excluded.gossip_keydata
             WHERE coalesce(gossip_timestamp, -1) < excluded.gossip_timestamp",
            params![normalized(address), date, keydata],
        )?;
        Ok(())
    }

    /// The stored DKIM/DMARC result (the engine's JSON) of the message's bytes.
    pub fn message_authentication(&self, message: MessageId) -> Result<Option<String>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT result FROM message_authentication
                 WHERE blob_hash = (SELECT blob_hash FROM messages WHERE id = ?1)",
                [message.0],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Keeps `result` (JSON) as the DKIM/DMARC result of the message's bytes.
    pub fn set_message_authentication(
        &self,
        message: MessageId,
        result: &str,
    ) -> Result<(), Error> {
        let updated = self.connection.execute(
            "INSERT INTO message_authentication (blob_hash, result)
             SELECT blob_hash, ?2 FROM messages WHERE id = ?1
             ON CONFLICT (blob_hash) DO UPDATE SET result = excluded.result,
                 checked_at = unixepoch()",
            params![message.0, result],
        )?;
        if updated == 0 {
            return Err(Error::UnknownMessage(message));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        (directory, store)
    }

    fn key(keydata: &[u8], mutual: bool) -> AutocryptKey<'_> {
        AutocryptKey {
            keydata,
            prefer_encrypt_mutual: mutual,
        }
    }

    #[test]
    fn newer_headers_replace_the_key_and_older_ones_change_nothing() {
        let (_directory, store) = store();
        // Mail without a header from an unknown address is not tracked.
        store
            .observe_autocrypt("Bob@Example.org", 50, None)
            .unwrap();
        assert_eq!(store.autocrypt_peer("bob@example.org").unwrap(), None);

        store
            .observe_autocrypt("Bob@Example.org", 100, Some(key(b"one", true)))
            .unwrap();
        store
            .observe_autocrypt("bob@example.org", 90, Some(key(b"old", false)))
            .unwrap();
        let peer = store.autocrypt_peer("BOB@example.org").unwrap().unwrap();
        assert_eq!(peer.keydata.as_deref(), Some(&b"one"[..]));
        assert!(peer.prefer_encrypt_mutual);
        assert_eq!((peer.last_seen, peer.autocrypt_timestamp), (100, Some(100)));

        store
            .observe_autocrypt("bob@example.org", 200, None)
            .unwrap();
        store
            .observe_autocrypt("bob@example.org", 150, None)
            .unwrap();
        let peer = store.autocrypt_peer("bob@example.org").unwrap().unwrap();
        assert_eq!((peer.last_seen, peer.autocrypt_timestamp), (200, Some(100)));

        store
            .observe_autocrypt("bob@example.org", 300, Some(key(b"two", false)))
            .unwrap();
        let peer = store.autocrypt_peer("bob@example.org").unwrap().unwrap();
        assert_eq!(peer.keydata.as_deref(), Some(&b"two"[..]));
        assert!(!peer.prefer_encrypt_mutual);
        assert_eq!((peer.last_seen, peer.autocrypt_timestamp), (300, Some(300)));
    }

    #[test]
    fn gossip_is_kept_apart_and_only_newer_gossip_counts() {
        let (_directory, store) = store();
        store
            .observe_gossip("carol@example.org", 100, b"g1")
            .unwrap();
        store
            .observe_gossip("carol@example.org", 50, b"g0")
            .unwrap();
        let peer = store.autocrypt_peer("carol@example.org").unwrap().unwrap();
        assert_eq!(peer.gossip_keydata.as_deref(), Some(&b"g1"[..]));
        assert_eq!(peer.keydata, None);
        store
            .observe_autocrypt("carol@example.org", 120, Some(key(b"own", false)))
            .unwrap();
        let peer = store.autocrypt_peer("carol@example.org").unwrap().unwrap();
        assert_eq!(peer.keydata.as_deref(), Some(&b"own"[..]));
        assert_eq!(peer.gossip_keydata.as_deref(), Some(&b"g1"[..]));
    }
}
