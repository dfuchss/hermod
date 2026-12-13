//! The address books and calendars a DAV server listed at its last discovery, synced or not:
//! the user switches them on and off by their URL (remote id), so one switched off is still
//! known. Only the synced ones have rows in `address_books` and `calendars`, with contents.

use crate::{Error, Store};
use hermod_core::AccountId;
use hermod_core::calendar::Scheduling;
use rusqlite::{OptionalExtension, params};

/// Address book or calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CollectionKind {
    AddressBook,
    Calendar,
}

impl CollectionKind {
    fn key(self) -> &'static str {
        match self {
            Self::AddressBook => "address-book",
            Self::Calendar => "calendar",
        }
    }
}

/// A collection as the server listed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedCollection {
    /// Its URL (href) as the server lists it: the key of the user's choices.
    pub remote_id: String,
    pub display_name: Option<String>,
    /// `#rrggbb`, checked by the caller (calendars only).
    pub color: Option<String>,
    /// The server lets the user read but not change its items.
    pub read_only: bool,
}

impl Store {
    /// How `account`'s server schedules (see `schema_v7.sql`); None if not found out yet.
    pub fn scheduling(&self, account: &AccountId) -> Result<Option<Scheduling>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT server_schedules, addresses FROM dav_scheduling WHERE account_id = ?1",
                params![account.as_str()],
                |row| {
                    let addresses: String = row.get(1)?;
                    Ok(Scheduling {
                        server: row.get(0)?,
                        addresses: addresses.lines().map(str::to_owned).collect(),
                    })
                },
            )
            .optional()?)
    }

    /// Keeps what the discovery of `account` found out about its server's scheduling.
    pub fn set_scheduling(
        &self,
        account: &AccountId,
        scheduling: &Scheduling,
    ) -> Result<(), Error> {
        self.connection.execute(
            "INSERT INTO dav_scheduling (account_id, server_schedules, addresses) VALUES (?1, ?2, ?3)
             ON CONFLICT (account_id) DO UPDATE SET server_schedules = excluded.server_schedules,
                 addresses = excluded.addresses",
            params![
                account.as_str(),
                scheduling.server,
                scheduling.addresses.join("\n")
            ],
        )?;
        Ok(())
    }

    /// Replaces what `account` lists of `kind` with `listed` (what the server listed now).
    pub fn set_listed_collections(
        &mut self,
        account: &AccountId,
        kind: CollectionKind,
        listed: &[ListedCollection],
    ) -> Result<(), Error> {
        let account = account.to_string();
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "DELETE FROM dav_collections WHERE account_id = ?1 AND kind = ?2",
            params![account, kind.key()],
        )?;
        {
            let mut insert = transaction.prepare_cached(
                "INSERT OR REPLACE INTO dav_collections
                     (account_id, kind, remote_id, display_name, color, read_only)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for collection in listed {
                insert.execute(params![
                    account,
                    kind.key(),
                    collection.remote_id,
                    collection.display_name,
                    collection.color,
                    collection.read_only,
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// What `account` listed of `kind` at its last discovery, by name.
    pub fn listed_collections(
        &self,
        account: &AccountId,
        kind: CollectionKind,
    ) -> Result<Vec<ListedCollection>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT remote_id, display_name, color, read_only FROM dav_collections
             WHERE account_id = ?1 AND kind = ?2
             ORDER BY display_name COLLATE NOCASE, remote_id",
        )?;
        let listed = statement
            .query_map(params![account.to_string(), kind.key()], |row| {
                Ok(ListedCollection {
                    remote_id: row.get(0)?,
                    display_name: row.get(1)?,
                    color: row.get(2)?,
                    read_only: row.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(listed)
    }

    /// Removes the stored address book or calendar `remote_id` of `account` with its contacts
    /// or events (it stays listed); false if none is stored.
    pub fn remove_collection(
        &self,
        account: &AccountId,
        kind: CollectionKind,
        remote_id: &str,
    ) -> Result<bool, Error> {
        let sql = match kind {
            CollectionKind::AddressBook => {
                "DELETE FROM address_books WHERE account_id = ?1 AND remote_id = ?2"
            }
            CollectionKind::Calendar => {
                "DELETE FROM calendars WHERE account_id = ?1 AND remote_id = ?2"
            }
        };
        let removed = self
            .connection
            .execute(sql, params![account.to_string(), remote_id])?;
        Ok(removed > 0)
    }
}
