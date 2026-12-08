//! The op queue: local changes (flags, moves, deletes, outgoing mail) waiting to be replayed on
//! the server, oldest first. The store keeps kind and JSON payload as the engine wrote them.

use crate::{Error, Store};
use hermod_core::AccountId;
use rusqlite::params;

/// One queued change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedOperation {
    pub id: i64,
    /// Short name of the change, e.g. `flags`; for people reading the database.
    pub kind: String,
    /// The change as JSON, written and read by the engine.
    pub payload: String,
}

impl Store {
    /// Appends a change to the account's queue; returns its id.
    pub fn enqueue_operation(
        &self,
        account: &AccountId,
        kind: &str,
        payload: &str,
    ) -> Result<i64, Error> {
        Ok(self.connection.query_row(
            "INSERT INTO op_queue (account_id, kind, payload) VALUES (?1, ?2, ?3) RETURNING id",
            params![account.to_string(), kind, payload],
            |row| row.get(0),
        )?)
    }

    /// The account's queued changes, oldest first.
    pub fn queued_operations(&self, account: &AccountId) -> Result<Vec<QueuedOperation>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, kind, payload FROM op_queue WHERE account_id = ?1 ORDER BY id",
        )?;
        let operations = statement
            .query_map([account.to_string()], |row| {
                Ok(QueuedOperation {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    payload: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(operations)
    }

    /// Replaces a queued change in place, keeping its position (e.g. after merging into it).
    pub fn replace_operation(&self, id: i64, kind: &str, payload: &str) -> Result<(), Error> {
        self.connection.execute(
            "UPDATE op_queue SET kind = ?2, payload = ?3 WHERE id = ?1",
            params![id, kind, payload],
        )?;
        Ok(())
    }

    /// Removes a change that is done (or dropped).
    pub fn remove_operation(&self, id: i64) -> Result<(), Error> {
        self.connection
            .execute("DELETE FROM op_queue WHERE id = ?1", [id])?;
        Ok(())
    }

    /// How many changes of the account wait for the server.
    pub fn count_operations(&self, account: &AccountId) -> Result<usize, Error> {
        Ok(self.connection.query_row(
            "SELECT COUNT(*) FROM op_queue WHERE account_id = ?1",
            [account.to_string()],
            |row| row.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_queue_in_order_and_are_replaced_in_place() {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let account = AccountId::new("work").unwrap();
        store.upsert_account(&account).unwrap();
        let first = store.enqueue_operation(&account, "flags", "{}").unwrap();
        let second = store.enqueue_operation(&account, "move", "[1]").unwrap();
        store
            .replace_operation(first, "flags", r#"{"merged":true}"#)
            .unwrap();

        let queued = store.queued_operations(&account).unwrap();
        assert_eq!(
            queued.iter().map(|op| op.id).collect::<Vec<_>>(),
            [first, second]
        );
        assert_eq!(queued[0].payload, r#"{"merged":true}"#);
        assert_eq!(store.count_operations(&account).unwrap(), 2);

        store.remove_operation(first).unwrap();
        assert_eq!(store.count_operations(&account).unwrap(), 1);
        assert!(
            store
                .enqueue_operation(&account, "bad", "not json")
                .is_err()
        );
    }
}
