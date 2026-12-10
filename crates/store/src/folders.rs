//! Folder management in the store: creating, renaming (with the folders inside) and removing
//! mailbox rows. A renamed mailbox keeps its id, so queued changes and messages stay with it.

use crate::{Batch, Error, QueuedOperation, Store};
use hermod_core::{AccountId, MailboxId};
use rusqlite::params;

impl Store {
    /// Creates the mailbox `name` of `account`; fails if the account has one by that name.
    pub fn create_mailbox(
        &self,
        account: &AccountId,
        name: &str,
        delimiter: Option<char>,
    ) -> Result<MailboxId, Error> {
        let id = self.connection.query_row(
            "INSERT INTO mailboxes (account_id, name, delimiter) VALUES (?1, ?2, ?3) RETURNING id",
            params![account.to_string(), name, delimiter.map(String::from)],
            |row| row.get(0),
        )?;
        Ok(MailboxId(id))
    }

    /// Renames the mailbox `from` of `account` to `to`, and every mailbox inside it (named
    /// `from`, the delimiter, then the rest) along; ids stay. Returns how many were renamed.
    /// Fails, renaming nothing, if a new name is taken.
    pub fn rename_mailboxes(
        &self,
        account: &AccountId,
        from: &str,
        to: &str,
        delimiter: Option<char>,
    ) -> Result<usize, Error> {
        let inner = delimiter.map(|delimiter| format!("{from}{delimiter}"));
        // One statement: a taken name fails it whole.
        let renamed = self.connection.execute(
            "UPDATE mailboxes SET name = ?3 || substr(name, length(?2) + 1)
             WHERE account_id = ?1
                 AND (name = ?2 OR (?4 IS NOT NULL AND substr(name, 1, length(?4)) = ?4))",
            params![account.to_string(), from, to, inner],
        )?;
        Ok(renamed)
    }

    /// Deletes the mailbox row with its messages (and their search entries); messages a pending
    /// move lists there show where they are again. Blobs stay until [`Store::gc_blobs`].
    pub fn remove_mailbox(&self, mailbox: MailboxId) -> Result<(), Error> {
        self.connection
            .execute("DELETE FROM mailboxes WHERE id = ?1", [mailbox.0])?;
        Ok(())
    }

    /// The account's queued changes of the given kinds, oldest first.
    pub fn operations_of_kinds(
        &self,
        account: &AccountId,
        kinds: &[&str],
    ) -> Result<Vec<QueuedOperation>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, batch, kind, target, payload, not_before FROM operations
             WHERE account_id = ?1 AND kind IN (SELECT value FROM json_each(?2)) ORDER BY id",
        )?;
        let kinds = format!(
            "[{}]",
            kinds
                .iter()
                .map(|kind| format!("\"{}\"", kind.replace(['"', '\\'], "")))
                .collect::<Vec<_>>()
                .join(",")
        );
        let operations = statement
            .query_map(params![account.to_string(), kinds], |row| {
                Ok(QueuedOperation {
                    id: row.get(0)?,
                    batch: Batch(row.get(1)?),
                    kind: row.get(2)?,
                    target: row.get(3)?,
                    payload: row.get(4)?,
                    not_before: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(operations)
    }
}
