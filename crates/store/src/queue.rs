//! The op queue: local changes waiting to be replayed on the server, per account strictly in
//! id order. The store keeps kind, target and JSON payload as the engine wrote them; it only
//! knows the order, the batches and the holds.
//!
//! The replay asks for the head of the queue ([`Store::start_next_operation`], one indexed row,
//! not the whole queue) and the rest of its batch ([`Store::batch_operations`]). A head that is
//! held (`not_before` in the future, the undo window) holds back the account's queue behind it,
//! so changes of one message never overtake each other. A due head starts its batch (its holds
//! are cleared) in the same transaction, which is what makes undo and replay exclusive.

use crate::{Error, Store};
use hermod_core::AccountId;
use rusqlite::{OptionalExtension, Row, params};

/// The operations (or outgoing copies) of one user action: replayed together where they agree,
/// undone together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Batch(pub i64);

/// One queued change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedOperation {
    pub id: i64,
    pub batch: Batch,
    /// Short name of the change, e.g. `flags`.
    pub kind: String,
    /// What the change is about (e.g. `message:42`), if it merges or coalesces with others.
    pub target: Option<String>,
    /// The change as JSON, written and read by the engine.
    pub payload: String,
    /// Unix milliseconds before which it is not replayed; 0: at once.
    pub not_before: i64,
}

/// The head of an account's queue as the replay finds it ([`Store::start_next_operation`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextOperation {
    /// Nothing is queued.
    Empty,
    /// The head is held until then (Unix milliseconds).
    Held(i64),
    /// The head is due; its batch has started and can no longer be undone.
    Due(QueuedOperation),
}

/// A change to queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewOperation<'a> {
    pub kind: &'a str,
    pub target: Option<&'a str>,
    pub payload: &'a str,
    pub not_before: i64,
}

const OPERATION_COLUMNS: &str = "id, batch, kind, target, payload, not_before";

fn operation_from_row(row: &Row<'_>) -> rusqlite::Result<QueuedOperation> {
    Ok(QueuedOperation {
        id: row.get(0)?,
        batch: Batch(row.get(1)?),
        kind: row.get(2)?,
        target: row.get(3)?,
        payload: row.get(4)?,
        not_before: row.get(5)?,
    })
}

impl Store {
    /// Runs `task` in one transaction: everything it changes is kept, or nothing (e.g. all
    /// changes of a bulk action are queued together). `task` must not open a transaction of
    /// its own.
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

    /// Runs `task` in the caller's transaction if one is open (e.g. in [`Store::atomically`]),
    /// else in one of its own.
    pub(crate) fn in_transaction<Output>(
        &self,
        task: impl FnOnce(&Self) -> Result<Output, Error>,
    ) -> Result<Output, Error> {
        if self.connection.is_autocommit() {
            self.atomically(task)
        } else {
            task(self)
        }
    }

    /// Every queued change of the account, in order (DAV accounts replay them all, skipping
    /// those parked for the user).
    pub fn account_operations(&self, account: &AccountId) -> Result<Vec<QueuedOperation>, Error> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {OPERATION_COLUMNS} FROM operations WHERE account_id = ?1 ORDER BY id"
        ))?;
        let operations = statement
            .query_map([account.to_string()], operation_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(operations)
    }

    /// The queued change `id`, if it is still queued.
    pub fn operation(&self, id: i64) -> Result<Option<QueuedOperation>, Error> {
        Ok(self
            .connection
            .prepare_cached(&format!(
                "SELECT {OPERATION_COLUMNS} FROM operations WHERE id = ?1"
            ))?
            .query_row([id], operation_from_row)
            .optional()?)
    }

    /// A new batch id; ids only grow.
    pub fn new_batch(&self) -> Result<Batch, Error> {
        let id = self.connection.query_row(
            "INSERT INTO batches DEFAULT VALUES RETURNING id",
            [],
            |row| row.get(0),
        )?;
        self.connection
            .execute("DELETE FROM batches WHERE id = ?1", [id])?;
        Ok(Batch(id))
    }

    /// Appends a change to the account's queue; returns its id.
    pub fn enqueue_operation(
        &self,
        account: &AccountId,
        batch: Batch,
        operation: &NewOperation<'_>,
    ) -> Result<i64, Error> {
        Ok(self.connection.query_row(
            "INSERT INTO operations (account_id, batch, kind, target, payload, not_before)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
            params![
                account.to_string(),
                batch.0,
                operation.kind,
                operation.target,
                operation.payload,
                operation.not_before
            ],
            |row| row.get(0),
        )?)
    }

    /// The head of the account's queue (also while it is held), None if the queue is empty.
    pub fn next_operation(&self, account: &AccountId) -> Result<Option<QueuedOperation>, Error> {
        Ok(self
            .connection
            .prepare_cached(&format!(
                "SELECT {OPERATION_COLUMNS} FROM operations WHERE account_id = ?1
                 ORDER BY id LIMIT 1"
            ))?
            .query_row([account.to_string()], operation_from_row)
            .optional()?)
    }

    /// The head of the account's queue for replaying it at `now` (Unix milliseconds). A due
    /// head starts its batch in the same transaction: the batch's holds are cleared, so an undo
    /// ([`Store::take_held_operations`]) refuses it from then on, whatever clock it read.
    pub fn start_next_operation(
        &self,
        account: &AccountId,
        now: i64,
    ) -> Result<NextOperation, Error> {
        self.atomically(|store| {
            let Some(mut head) = store.next_operation(account)? else {
                return Ok(NextOperation::Empty);
            };
            if head.not_before > now {
                return Ok(NextOperation::Held(head.not_before));
            }
            store.connection.execute(
                "UPDATE operations SET not_before = 0
                 WHERE batch = ?1 AND not_before != 0 AND not_before <= ?2",
                params![head.batch.0, now],
            )?;
            head.not_before = 0;
            Ok(NextOperation::Due(head))
        })
    }

    /// Up to `limit` changes of `kind` in the batch, oldest first.
    pub fn batch_operations(
        &self,
        batch: Batch,
        kind: &str,
        limit: usize,
    ) -> Result<Vec<QueuedOperation>, Error> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {OPERATION_COLUMNS} FROM operations WHERE batch = ?1 AND kind = ?2
             ORDER BY id LIMIT ?3"
        ))?;
        let operations = statement
            .query_map(params![batch.0, kind, limit], operation_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(operations)
    }

    /// The newest queued change of `kind` about `target`, e.g. to merge into it.
    pub fn latest_operation_of(
        &self,
        target: &str,
        kind: &str,
    ) -> Result<Option<QueuedOperation>, Error> {
        Ok(self
            .connection
            .prepare_cached(&format!(
                "SELECT {OPERATION_COLUMNS} FROM operations WHERE target = ?1 AND kind = ?2
                 ORDER BY id DESC LIMIT 1"
            ))?
            .query_row(params![target, kind], operation_from_row)
            .optional()?)
    }

    /// Replaces a queued change in place, keeping its position (e.g. after merging into it);
    /// fails if it is gone (replayed or dropped meanwhile).
    pub fn replace_operation(&self, id: i64, kind: &str, payload: &str) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE operations SET kind = ?2, payload = ?3 WHERE id = ?1",
            params![id, kind, payload],
        )?;
        if updated == 0 {
            return Err(Error::UnknownOperation(id));
        }
        Ok(())
    }

    /// Removes a change that is done (or dropped).
    pub fn remove_operation(&self, id: i64) -> Result<(), Error> {
        self.connection
            .execute("DELETE FROM operations WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Removes a replayed change unless it changed meanwhile (a later change merged into it:
    /// then it is replayed again); true if removed.
    pub fn remove_operation_if_unchanged(&self, id: i64, payload: &str) -> Result<bool, Error> {
        Ok(self.connection.execute(
            "DELETE FROM operations WHERE id = ?1 AND payload = ?2",
            params![id, payload],
        )? == 1)
    }

    /// Removes the changes about `target` queued after the change `id`; how many.
    pub fn remove_operations_after(&self, target: &str, id: i64) -> Result<usize, Error> {
        Ok(self.connection.execute(
            "DELETE FROM operations WHERE target = ?1 AND id > ?2",
            params![target, id],
        )?)
    }

    /// Takes the batch back while it is held: removes and returns its changes if every one of
    /// them is still held at `now` (Unix milliseconds), so none can have started; None (and
    /// nothing removed) otherwise, or if the batch has no queued change.
    pub fn take_held_operations(
        &self,
        batch: Batch,
        now: i64,
    ) -> Result<Option<Vec<QueuedOperation>>, Error> {
        self.atomically(|store| {
            let mut statement = store.connection.prepare_cached(&format!(
                "SELECT {OPERATION_COLUMNS} FROM operations WHERE batch = ?1 ORDER BY id"
            ))?;
            let operations = statement
                .query_map([batch.0], operation_from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            if operations.is_empty() || operations.iter().any(|op| op.not_before <= now) {
                return Ok(None);
            }
            store
                .connection
                .execute("DELETE FROM operations WHERE batch = ?1", [batch.0])?;
            Ok(Some(operations))
        })
    }

    /// How many changes and outgoing messages of the account wait for the server.
    pub fn count_operations(&self, account: &AccountId) -> Result<usize, Error> {
        Ok(self.connection.query_row(
            "SELECT (SELECT COUNT(*) FROM operations WHERE account_id = ?1)
                  + (SELECT COUNT(*) FROM outbox WHERE account_id = ?1)",
            [account.to_string()],
            |row| row.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Store, AccountId) {
        let directory = tempfile::TempDir::new().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let account = AccountId::new("work").unwrap();
        store.upsert_account(&account).unwrap();
        (directory, store, account)
    }

    fn operation<'a>(kind: &'a str, target: Option<&'a str>, not_before: i64) -> NewOperation<'a> {
        NewOperation {
            kind,
            target,
            payload: "{}",
            not_before,
        }
    }

    #[test]
    fn the_head_comes_first_and_batches_stay_together() {
        let (_directory, store, account) = setup();
        let bulk = store.new_batch().unwrap();
        let single = store.new_batch().unwrap();
        assert!(single.0 > bulk.0);
        let first = store
            .enqueue_operation(&account, bulk, &operation("move", Some("message:1"), 0))
            .unwrap();
        let second = store
            .enqueue_operation(&account, bulk, &operation("move", Some("message:2"), 0))
            .unwrap();
        store
            .enqueue_operation(&account, bulk, &operation("flags", Some("message:2"), 0))
            .unwrap();
        let later = store
            .enqueue_operation(&account, single, &operation("move", Some("message:3"), 0))
            .unwrap();

        assert_eq!(store.next_operation(&account).unwrap().unwrap().id, first);
        let moves = store.batch_operations(bulk, "move", 10).unwrap();
        assert_eq!(
            moves.iter().map(|op| op.id).collect::<Vec<_>>(),
            [first, second]
        );
        assert_eq!(store.batch_operations(bulk, "move", 1).unwrap().len(), 1);
        assert_eq!(
            store
                .latest_operation_of("message:2", "flags")
                .unwrap()
                .map(|op| op.batch),
            Some(bulk)
        );
        assert_eq!(
            store.remove_operations_after("message:2", second).unwrap(),
            1
        );
        store.remove_operation(first).unwrap();
        store.remove_operation(second).unwrap();
        assert_eq!(store.next_operation(&account).unwrap().unwrap().id, later);
        assert_eq!(store.count_operations(&account).unwrap(), 1);
    }

    #[test]
    fn a_merged_change_is_replayed_again() {
        let (_directory, store, account) = setup();
        let batch = store.new_batch().unwrap();
        let id = store
            .enqueue_operation(&account, batch, &operation("flags", None, 0))
            .unwrap();
        store
            .replace_operation(id, "flags", r#"{"merged":true}"#)
            .unwrap();
        assert!(!store.remove_operation_if_unchanged(id, "{}").unwrap());
        assert!(
            store
                .remove_operation_if_unchanged(id, r#"{"merged":true}"#)
                .unwrap()
        );
        assert!(matches!(
            store.replace_operation(id, "flags", "{}"),
            Err(Error::UnknownOperation(gone)) if gone == id
        ));
        let bad = NewOperation {
            payload: "not json",
            ..operation("bad", None, 0)
        };
        assert!(store.enqueue_operation(&account, batch, &bad).is_err());
    }

    #[test]
    fn a_started_batch_cannot_be_undone_whatever_clock_the_undo_read() {
        let (_directory, store, account) = setup();
        assert_eq!(
            store.start_next_operation(&account, 0).unwrap(),
            NextOperation::Empty
        );
        let held = store.new_batch().unwrap();
        for message in ["message:1", "message:2"] {
            store
                .enqueue_operation(&account, held, &operation("move", Some(message), 5_000))
                .unwrap();
        }
        assert_eq!(
            store.start_next_operation(&account, 4_999).unwrap(),
            NextOperation::Held(5_000)
        );
        let NextOperation::Due(started) = store.start_next_operation(&account, 5_000).unwrap()
        else {
            panic!("the head is due");
        };
        assert_eq!((started.batch, started.not_before), (held, 0));
        // The undo read its clock before the replay started the batch.
        assert_eq!(store.take_held_operations(held, 4_000).unwrap(), None);
        assert_eq!(store.count_operations(&account).unwrap(), 2);
        assert!(
            store
                .batch_operations(held, "move", 10)
                .unwrap()
                .iter()
                .all(|op| op.not_before == 0)
        );
    }

    #[test]
    fn only_a_batch_held_as_a_whole_is_taken_back() {
        let (_directory, store, account) = setup();
        let held = store.new_batch().unwrap();
        for message in ["message:1", "message:2"] {
            store
                .enqueue_operation(&account, held, &operation("move", Some(message), 5_000))
                .unwrap();
        }
        let due = store.new_batch().unwrap();
        store
            .enqueue_operation(&account, due, &operation("move", None, 1_000))
            .unwrap();

        assert_eq!(store.take_held_operations(due, 2_000).unwrap(), None);
        assert_eq!(store.take_held_operations(held, 5_000).unwrap(), None);
        let taken = store.take_held_operations(held, 4_999).unwrap().unwrap();
        assert_eq!(taken.len(), 2);
        assert_eq!(store.take_held_operations(held, 0).unwrap(), None);
        assert_eq!(store.count_operations(&account).unwrap(), 1);
    }
}
