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
    /// Runs `task` in one transaction: everything it changes is kept, or nothing (e.g. all
    /// copies of an outgoing message are queued together). `task` must not open a transaction
    /// of its own.
    pub fn atomically<Output, Failure: From<Error>>(
        &self,
        task: impl FnOnce(&Self) -> Result<Output, Failure>,
    ) -> Result<Output, Failure> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(Error::from)?;
        let output = task(self)?;
        transaction.commit().map_err(Error::from)?;
        Ok(output)
    }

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

    /// Replaces a queued change in place, keeping its position (e.g. after merging into it);
    /// fails if it is gone (replayed or dropped meanwhile).
    pub fn replace_operation(&self, id: i64, kind: &str, payload: &str) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE op_queue SET kind = ?2, payload = ?3 WHERE id = ?1",
            params![id, kind, payload],
        )?;
        if updated == 0 {
            return Err(Error::UnknownOperation(id));
        }
        Ok(())
    }

    /// Like [`Self::replace_operation`], but only while the change is still of `current_kind`
    /// (checked and replaced in one statement); false if it is not.
    pub fn replace_operation_of_kind(
        &self,
        id: i64,
        current_kind: &str,
        kind: &str,
        payload: &str,
    ) -> Result<bool, Error> {
        Ok(self.connection.execute(
            "UPDATE op_queue SET kind = ?3, payload = ?4 WHERE id = ?1 AND kind = ?2",
            params![id, current_kind, kind, payload],
        )? == 1)
    }

    /// Removes a change that is done (or dropped).
    pub fn remove_operation(&self, id: i64) -> Result<(), Error> {
        self.connection
            .execute("DELETE FROM op_queue WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Removes the change only while it is of `kind` (checked and removed in one statement);
    /// false if it is not, or gone.
    pub fn remove_operation_of_kind(&self, id: i64, kind: &str) -> Result<bool, Error> {
        Ok(self.connection.execute(
            "DELETE FROM op_queue WHERE id = ?1 AND kind = ?2",
            params![id, kind],
        )? == 1)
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
    fn changes_of_another_kind_are_neither_replaced_nor_removed() {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let account = AccountId::new("work").unwrap();
        store.upsert_account(&account).unwrap();
        let id = store.enqueue_operation(&account, "send", "{}").unwrap();

        assert!(!store.remove_operation_of_kind(id, "failed-send").unwrap());
        assert!(
            !store
                .replace_operation_of_kind(id, "failed-send", "send", "[]")
                .unwrap()
        );
        assert_eq!(store.queued_operations(&account).unwrap()[0].payload, "{}");

        assert!(
            store
                .replace_operation_of_kind(id, "send", "failed-send", "[]")
                .unwrap()
        );
        assert!(store.remove_operation_of_kind(id, "failed-send").unwrap());
        assert!(!store.remove_operation_of_kind(id, "failed-send").unwrap());
        assert_eq!(store.count_operations(&account).unwrap(), 0);
    }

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
        assert!(matches!(
            store.replace_operation(first, "flags", "{}"),
            Err(Error::UnknownOperation(id)) if id == first
        ));
        assert!(
            store
                .enqueue_operation(&account, "bad", "not json")
                .is_err()
        );
    }
}
