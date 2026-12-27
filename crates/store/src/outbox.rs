//! Outgoing mail and drafts: mail that may exist nowhere else. Their bytes are blobs written
//! durably ([`Store::write_durable_blob`]) before the rows that name them are committed with
//! [`Store::durably`], so a crash or power loss after "queued" or "saved" loses nothing.

use crate::{Error, Store};
use hermod_core::{AccountId, MailboxId, Uid, UidValidity};
use rusqlite::{OptionalExtension, Row, params};

use crate::queue::Batch;

/// A blob that is on disk (file and directory synced); its rows still have to be committed
/// with [`Store::durably`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableBlob(pub(crate) String);

/// Where outgoing mail is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxState {
    /// To submit by SMTP once its hold passed.
    Queued,
    /// Handed to the SMTP server ([`Store::claim_due_outgoing`]) and not yet recorded as sent.
    /// Found so after a crash, it may have gone out: it is parked, never sent again unasked.
    Sending,
    /// Submitted; its copy for the Sent mailbox is still due.
    Sent,
    /// Refused for good by the SMTP server: parked until the user retries or discards it.
    Failed,
}

impl OutboxState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Failed => "failed",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "sending" => Self::Sending,
            "sent" => Self::Sent,
            "failed" => Self::Failed,
            _ => Self::Queued,
        }
    }
}

/// Outgoing mail to queue ([`Store::add_outgoing`]).
#[derive(Debug, Clone, Copy)]
pub struct NewOutgoing<'a> {
    pub batch: Batch,
    pub blob: &'a DurableBlob,
    /// The engine's JSON: sender, recipients and what to do once sent.
    pub envelope: &'a str,
    /// Held until then (Unix milliseconds; 0: due at once).
    pub not_before: i64,
}

/// Queued mail taken back while held ([`Store::take_held_outgoing`]), with its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenOutgoing {
    pub entry: OutgoingEntry,
    pub raw: Vec<u8>,
}

/// One outgoing message (or one copy of it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingEntry {
    pub id: i64,
    pub account: AccountId,
    pub batch: Batch,
    /// The SMTP envelope and what follows the sending, as the engine wrote it (JSON).
    pub envelope: String,
    pub state: OutboxState,
    /// Why the server refused it.
    pub error: Option<String>,
    /// Unix milliseconds before which it is not sent; 0: at once.
    pub not_before: i64,
}

/// Where the server keeps a copy of a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerCopy {
    pub mailbox: MailboxId,
    pub uid: Uid,
    /// The mailbox's UIDVALIDITY when the copy was made; the UID is void once it changed.
    pub uid_validity: Option<UidValidity>,
}

/// A draft as last saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDraft {
    pub id: i64,
    pub account: AccountId,
    /// The engine's fields that are not in the composed bytes (JSON).
    pub fields: String,
    /// Grows with every save.
    pub revision: i64,
    /// The copy in the server's Drafts mailbox, if one is known.
    pub server_copy: Option<ServerCopy>,
    /// The revision that copy has.
    pub server_revision: Option<i64>,
    /// Unix seconds of the last save.
    pub updated_at: i64,
}

const OUTBOX_COLUMNS: &str = "id, account_id, batch, envelope, state, error, not_before";
const DRAFT_COLUMNS: &str = "id, account_id, fields, revision, server_mailbox_id, server_uid, \
     server_revision, updated_at, server_uid_validity";

fn account_from(row: &Row<'_>, index: usize) -> rusqlite::Result<AccountId> {
    AccountId::new(row.get::<_, String>(index)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn outgoing_from_row(row: &Row<'_>) -> rusqlite::Result<OutgoingEntry> {
    Ok(OutgoingEntry {
        id: row.get(0)?,
        account: account_from(row, 1)?,
        batch: Batch(row.get(2)?),
        envelope: row.get(3)?,
        state: OutboxState::parse(&row.get::<_, String>(4)?),
        error: row.get(5)?,
        not_before: row.get(6)?,
    })
}

fn draft_from_row(row: &Row<'_>) -> rusqlite::Result<StoredDraft> {
    let mailbox: Option<i64> = row.get(4)?;
    let uid: Option<u32> = row.get(5)?;
    Ok(StoredDraft {
        id: row.get(0)?,
        account: account_from(row, 1)?,
        fields: row.get(2)?,
        revision: row.get(3)?,
        server_copy: mailbox.zip(uid).map(|(mailbox, uid)| ServerCopy {
            mailbox: MailboxId(mailbox),
            uid: Uid(uid),
            uid_validity: row.get::<_, Option<u32>>(8).ok().flatten().map(UidValidity),
        }),
        server_revision: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

impl Store {
    /// Writes `raw` as a blob that is on disk when this returns. Bytes that were a candidate
    /// for [`Store::gc_blobs`] (an earlier revision of a draft, say) are no longer one, so a
    /// collection before the rows that name them are committed keeps them.
    pub fn write_durable_blob(&self, raw: &[u8]) -> Result<DurableBlob, Error> {
        let hash = self.blobs.write_durable(raw)?;
        self.connection
            .execute("DELETE FROM blob_candidates WHERE hash = ?1", [&hash])?;
        Ok(DurableBlob(hash))
    }

    /// Runs `task` in one transaction whose commit is synced to disk (`synchronous = FULL`;
    /// the store otherwise runs with `NORMAL`, which may lose the last commits on power loss).
    /// `fullfsync` makes that sync reach the disk on macOS, where a plain `fsync` leaves the
    /// data in the drive's cache (other platforms ignore it). `task` must not open a
    /// transaction of its own.
    pub fn durably<Output, Failure: From<Error>>(
        &self,
        task: impl FnOnce(&Self) -> Result<Output, Failure>,
    ) -> Result<Output, Failure> {
        self.connection
            .pragma_update(None, "fullfsync", true)
            .map_err(Error::from)?;
        self.connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(Error::from)?;
        let result = self.atomically(task);
        let restored = self
            .connection
            .pragma_update(None, "synchronous", "NORMAL")
            .and_then(|()| self.connection.pragma_update(None, "fullfsync", false));
        let output = result?;
        restored.map_err(Error::from)?;
        Ok(output)
    }

    /// Queues outgoing mail (inside [`Store::durably`]); returns its id.
    pub fn add_outgoing(&self, account: &AccountId, mail: &NewOutgoing<'_>) -> Result<i64, Error> {
        Ok(self.connection.query_row(
            "INSERT INTO outbox (account_id, batch, blob_hash, envelope, state, not_before)
             VALUES (?1, ?2, ?3, ?4, 'queued', ?5) RETURNING id",
            params![
                account.to_string(),
                mail.batch.0,
                mail.blob.0,
                mail.envelope,
                mail.not_before
            ],
            |row| row.get(0),
        )?)
    }

    /// The oldest queued mail of the account whose hold passed at `now` (Unix milliseconds).
    pub fn due_outgoing(
        &self,
        account: &AccountId,
        now: i64,
    ) -> Result<Option<OutgoingEntry>, Error> {
        self.due_outgoing_except(account, now, &[])
    }

    /// [`Store::due_outgoing`] without the mail `except` (ids).
    fn due_outgoing_except(
        &self,
        account: &AccountId,
        now: i64,
        except: &[i64],
    ) -> Result<Option<OutgoingEntry>, Error> {
        let except: Vec<String> = except.iter().map(ToString::to_string).collect();
        let except = format!("[{}]", except.join(","));
        Ok(self
            .connection
            .prepare_cached(&format!(
                "SELECT {OUTBOX_COLUMNS} FROM outbox
                 WHERE account_id = ?1 AND state = 'queued' AND not_before <= ?2
                     AND id NOT IN (SELECT value FROM json_each(?3))
                 ORDER BY id LIMIT 1"
            ))?
            .query_row(params![account.to_string(), now, except], outgoing_from_row)
            .optional()?)
    }

    /// Takes the oldest queued mail of the account whose hold passed at `now` (Unix
    /// milliseconds) for sending: it is "sending" (durably) when this returns, and the holds of
    /// its batch (the other copies of the message) are cleared, so none of it can be taken back
    /// any more ([`Store::take_held_outgoing`]), whatever clock the undo read. A crash before it
    /// is recorded as sent leaves it "sending" ([`Store::park_interrupted_sends`]) instead of
    /// queued.
    pub fn claim_due_outgoing(
        &self,
        account: &AccountId,
        now: i64,
    ) -> Result<Option<OutgoingEntry>, Error> {
        self.claim_due_outgoing_except(account, now, &[])
    }

    /// [`Store::claim_due_outgoing`] without the mail `except` (ids): mail the server put off,
    /// queued again, does not hold up the mail behind it.
    pub fn claim_due_outgoing_except(
        &self,
        account: &AccountId,
        now: i64,
        except: &[i64],
    ) -> Result<Option<OutgoingEntry>, Error> {
        self.durably(|store| {
            let Some(mut entry) = store.due_outgoing_except(account, now, except)? else {
                return Ok(None);
            };
            store.set_outgoing_state(entry.id, OutboxState::Queued, OutboxState::Sending, None)?;
            store.connection.execute(
                "UPDATE outbox SET not_before = 0 WHERE batch = ?1 AND state = 'queued'",
                [entry.batch.0],
            )?;
            entry.state = OutboxState::Sending;
            Ok(Some(entry))
        })
    }

    /// Parks the account's mail that was being sent when Hermod stopped (still "sending") as
    /// failed with `error`: it may have gone out, so only the user may send it again. Call it
    /// only while nothing of the account is being sent. Returns how many were parked.
    pub fn park_interrupted_sends(&self, account: &AccountId, error: &str) -> Result<usize, Error> {
        self.durably(|store| {
            Ok(store.connection.execute(
                "UPDATE outbox SET state = 'failed', error = ?2
                 WHERE account_id = ?1 AND state = 'sending'",
                params![account.to_string(), error],
            )?)
        })
    }

    /// When the next held mail of the account becomes due (Unix milliseconds), if any is held.
    pub fn outbox_wakeup(&self, account: &AccountId, now: i64) -> Result<Option<i64>, Error> {
        Ok(self.connection.query_row(
            "SELECT min(not_before) FROM outbox
             WHERE account_id = ?1 AND state = 'queued' AND not_before > ?2",
            params![account.to_string(), now],
            |row| row.get(0),
        )?)
    }

    /// The outgoing mail in `state` (of one account or all), oldest first.
    pub fn outgoing_in_state(
        &self,
        account: Option<&AccountId>,
        state: OutboxState,
    ) -> Result<Vec<OutgoingEntry>, Error> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {OUTBOX_COLUMNS} FROM outbox
             WHERE state = ?1 AND (?2 IS NULL OR account_id = ?2) ORDER BY id"
        ))?;
        let entries = statement
            .query_map(
                params![state.as_str(), account.map(ToString::to_string)],
                outgoing_from_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(entries)
    }

    pub fn outgoing(&self, id: i64) -> Result<OutgoingEntry, Error> {
        self.connection
            .prepare_cached(&format!(
                "SELECT {OUTBOX_COLUMNS} FROM outbox WHERE id = ?1"
            ))?
            .query_row([id], outgoing_from_row)
            .optional()?
            .ok_or(Error::UnknownOutgoing(id))
    }

    /// The exact bytes of outgoing mail.
    pub fn outgoing_raw(&self, id: i64) -> Result<Vec<u8>, Error> {
        let hash: String = self
            .connection
            .query_row("SELECT blob_hash FROM outbox WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or(Error::UnknownOutgoing(id))?;
        self.blobs.read(&hash)
    }

    /// Moves outgoing mail from state `from` to `to` (with the refusal's `error`), checked and
    /// changed in one statement; false if it is not in `from` (any more).
    pub fn set_outgoing_state(
        &self,
        id: i64,
        from: OutboxState,
        to: OutboxState,
        error: Option<&str>,
    ) -> Result<bool, Error> {
        Ok(self.connection.execute(
            "UPDATE outbox SET state = ?3, error = ?4 WHERE id = ?1 AND state = ?2",
            params![id, from.as_str(), to.as_str(), error],
        )? == 1)
    }

    /// Removes outgoing mail while it is in `state`; false if it is not (or gone). Its blob
    /// stays until [`Store::gc_blobs`].
    pub fn remove_outgoing(&self, id: i64, state: OutboxState) -> Result<bool, Error> {
        Ok(self.connection.execute(
            "DELETE FROM outbox WHERE id = ?1 AND state = ?2",
            params![id, state.as_str()],
        )? == 1)
    }

    /// Takes queued mail back while it is held (undo send): removes the copies of `batch` and
    /// returns them with their bytes if every one is still queued and held at `now`; None (and
    /// nothing removed) otherwise.
    pub fn take_held_outgoing(
        &self,
        batch: Batch,
        now: i64,
    ) -> Result<Option<Vec<TakenOutgoing>>, Error> {
        self.durably(|store| {
            let mut statement = store.connection.prepare_cached(&format!(
                "SELECT {OUTBOX_COLUMNS} FROM outbox WHERE batch = ?1 ORDER BY id"
            ))?;
            let entries = statement
                .query_map([batch.0], outgoing_from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            let held = |entry: &OutgoingEntry| {
                entry.state == OutboxState::Queued && entry.not_before > now
            };
            if entries.is_empty() || !entries.iter().all(held) {
                return Ok(None);
            }
            let mut taken = Vec::with_capacity(entries.len());
            for entry in entries {
                let raw = store.outgoing_raw(entry.id)?;
                taken.push(TakenOutgoing { entry, raw });
            }
            store
                .connection
                .execute("DELETE FROM outbox WHERE batch = ?1", [batch.0])?;
            Ok(Some(taken))
        })
    }

    /// Saves a draft (inside [`Store::durably`]): a new one (`id` None) or the next revision of
    /// draft `id`.
    pub fn put_draft(
        &self,
        account: &AccountId,
        id: Option<i64>,
        blob: &DurableBlob,
        fields: &str,
    ) -> Result<StoredDraft, Error> {
        let id = match id {
            None => self.connection.query_row(
                "INSERT INTO drafts (account_id, blob_hash, fields, revision)
                 VALUES (?1, ?2, ?3, 1) RETURNING id",
                params![account.to_string(), blob.0, fields],
                |row| row.get(0),
            )?,
            Some(id) => {
                let updated = self.connection.execute(
                    "UPDATE drafts SET blob_hash = ?3, fields = ?4, revision = revision + 1,
                         updated_at = unixepoch()
                     WHERE id = ?1 AND account_id = ?2",
                    params![id, account.to_string(), blob.0, fields],
                )?;
                if updated == 0 {
                    return Err(Error::UnknownDraft(id));
                }
                id
            }
        };
        self.draft(id)
    }

    pub fn draft(&self, id: i64) -> Result<StoredDraft, Error> {
        self.connection
            .prepare_cached(&format!("SELECT {DRAFT_COLUMNS} FROM drafts WHERE id = ?1"))?
            .query_row([id], draft_from_row)
            .optional()?
            .ok_or(Error::UnknownDraft(id))
    }

    /// The composed bytes of the draft as last saved.
    pub fn draft_raw(&self, id: i64) -> Result<Vec<u8>, Error> {
        let hash: String = self
            .connection
            .query_row("SELECT blob_hash FROM drafts WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or(Error::UnknownDraft(id))?;
        self.blobs.read(&hash)
    }

    /// The account's drafts, last saved first.
    pub fn drafts(&self, account: &AccountId) -> Result<Vec<StoredDraft>, Error> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {DRAFT_COLUMNS} FROM drafts WHERE account_id = ?1
             ORDER BY updated_at DESC, id DESC"
        ))?;
        let drafts = statement
            .query_map([account.to_string()], draft_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(drafts)
    }

    /// Records the server copy of `revision`; None: the server did not say where it is
    /// (without UIDPLUS).
    pub fn record_draft_copy(
        &self,
        id: i64,
        revision: i64,
        copy: Option<ServerCopy>,
    ) -> Result<(), Error> {
        self.connection.execute(
            "UPDATE drafts SET server_mailbox_id = ?3, server_uid = ?4, server_uid_validity = ?5,
                 server_revision = ?2
             WHERE id = ?1",
            params![
                id,
                revision,
                copy.map(|copy| copy.mailbox.0),
                copy.map(|copy| copy.uid.0),
                copy.and_then(|copy| copy.uid_validity)
                    .map(|validity| validity.0)
            ],
        )?;
        Ok(())
    }

    /// Removes the draft (sent or discarded); the removed one, None if it was gone. Its blob
    /// stays until [`Store::gc_blobs`].
    pub fn remove_draft(&self, id: i64) -> Result<Option<StoredDraft>, Error> {
        let draft = match self.draft(id) {
            Ok(draft) => draft,
            Err(Error::UnknownDraft(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        self.connection
            .execute("DELETE FROM drafts WHERE id = ?1", [id])?;
        Ok(Some(draft))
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

    fn queue(store: &Store, account: &AccountId, raw: &[u8], not_before: i64) -> (Batch, i64) {
        let blob = store.write_durable_blob(raw).unwrap();
        let batch = store.new_batch().unwrap();
        let id = store
            .durably(|store| {
                let mail = NewOutgoing {
                    batch,
                    blob: &blob,
                    envelope: "{}",
                    not_before,
                };
                store.add_outgoing(account, &mail)
            })
            .unwrap();
        (batch, id)
    }

    #[test]
    fn outgoing_mail_moves_through_its_states_and_survives_reopening() {
        let directory = tempfile::TempDir::new().unwrap();
        let account = AccountId::new("work").unwrap();
        let (_, id) = {
            let store = Store::open(directory.path()).unwrap();
            store.upsert_account(&account).unwrap();
            queue(&store, &account, b"mail", 0)
        };
        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.gc_blobs().unwrap(), 0);
        let due = store.due_outgoing(&account, 1).unwrap().unwrap();
        assert_eq!((due.id, due.state), (id, OutboxState::Queued));
        assert_eq!(store.outgoing_raw(id).unwrap(), b"mail");

        assert!(
            !store
                .set_outgoing_state(id, OutboxState::Failed, OutboxState::Queued, None)
                .unwrap()
        );
        assert!(
            store
                .set_outgoing_state(id, OutboxState::Queued, OutboxState::Failed, Some("no"))
                .unwrap()
        );
        assert_eq!(store.due_outgoing(&account, 1).unwrap(), None);
        let failed = store
            .outgoing_in_state(Some(&account), OutboxState::Failed)
            .unwrap();
        assert_eq!(failed[0].error.as_deref(), Some("no"));
        assert_eq!(store.count_operations(&account).unwrap(), 1);
        assert!(!store.remove_outgoing(id, OutboxState::Queued).unwrap());
        assert!(store.remove_outgoing(id, OutboxState::Failed).unwrap());
        assert_eq!(store.gc_blobs().unwrap(), 1);
    }

    #[test]
    fn claimed_mail_cannot_be_taken_back_and_is_parked_after_a_crash() {
        let directory = tempfile::TempDir::new().unwrap();
        let account = AccountId::new("work").unwrap();
        let (batch, id) = {
            let store = Store::open(directory.path()).unwrap();
            store.upsert_account(&account).unwrap();
            let (batch, id) = queue(&store, &account, b"mail", 1_000);
            assert_eq!(store.claim_due_outgoing(&account, 999).unwrap(), None);
            let claimed = store.claim_due_outgoing(&account, 1_000).unwrap().unwrap();
            assert_eq!((claimed.id, claimed.state), (id, OutboxState::Sending));
            assert_eq!(store.claim_due_outgoing(&account, 1_000).unwrap(), None);
            // An undo that read the clock before the claim is still refused.
            assert_eq!(store.take_held_outgoing(batch, 999).unwrap(), None);
            (batch, id)
        };
        // "Crashed" while sending: reopened, the mail is parked, not queued again.
        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.due_outgoing(&account, 2_000).unwrap(), None);
        assert_eq!(
            store
                .park_interrupted_sends(&account, "maybe sent")
                .unwrap(),
            1
        );
        let parked = store.outgoing(id).unwrap();
        assert_eq!(parked.state, OutboxState::Failed);
        assert_eq!(parked.error.as_deref(), Some("maybe sent"));
        assert_eq!(store.take_held_outgoing(batch, 0).unwrap(), None);
    }

    #[test]
    fn mail_queued_again_can_be_passed_over_for_the_mail_behind_it() {
        let (_directory, store, account) = setup();
        let (_, first) = queue(&store, &account, b"first", 0);
        let (_, second) = queue(&store, &account, b"second", 0);
        let claim = |except: &[i64]| {
            let claimed = store.claim_due_outgoing_except(&account, 1, except);
            claimed.unwrap().map(|entry| entry.id)
        };
        assert_eq!(claim(&[]), Some(first));
        assert!(
            store
                .set_outgoing_state(first, OutboxState::Sending, OutboxState::Queued, None)
                .unwrap()
        );
        assert_eq!(claim(&[first]), Some(second));
        assert_eq!(claim(&[first]), None, "the second is being sent");
        assert_eq!(claim(&[]), Some(first), "the next run tries it again");
    }

    #[test]
    fn no_copy_of_mail_is_taken_back_once_one_was_claimed() {
        let (_directory, store, account) = setup();
        let blob = store.write_durable_blob(b"copy").unwrap();
        let batch = store.new_batch().unwrap();
        let copies = store
            .durably(|store| {
                let mail = NewOutgoing {
                    batch,
                    blob: &blob,
                    envelope: "{}",
                    not_before: 1_000,
                };
                Ok::<_, Error>([
                    store.add_outgoing(&account, &mail)?,
                    store.add_outgoing(&account, &mail)?,
                ])
            })
            .unwrap();
        let claimed = store.claim_due_outgoing(&account, 1_000).unwrap().unwrap();
        assert_eq!(claimed.id, copies[0]);
        // Sent and gone (a Bcc copy); an undo whose clock is behind finds only queued mail left.
        assert!(
            store
                .remove_outgoing(copies[0], OutboxState::Sending)
                .unwrap()
        );
        assert_eq!(store.take_held_outgoing(batch, 999).unwrap(), None);
        assert_eq!(store.outgoing(copies[1]).unwrap().not_before, 0);
    }

    #[test]
    fn held_mail_waits_and_can_be_taken_back_until_due() {
        let (_directory, store, account) = setup();
        let (batch, _) = queue(&store, &account, b"held", 1_000);
        assert_eq!(store.due_outgoing(&account, 999).unwrap(), None);
        assert_eq!(store.outbox_wakeup(&account, 999).unwrap(), Some(1_000));
        assert_eq!(store.take_held_outgoing(batch, 1_000).unwrap(), None);
        let taken = store.take_held_outgoing(batch, 999).unwrap().unwrap();
        assert_eq!(taken[0].raw, b"held");
        assert_eq!(store.count_operations(&account).unwrap(), 0);
    }

    #[test]
    fn bytes_written_again_survive_a_collection_before_their_row_is_committed() {
        let (_directory, store, account) = setup();
        let first = store.write_durable_blob(b"v1").unwrap();
        let draft = store
            .durably(|store| store.put_draft(&account, None, &first, "{}"))
            .unwrap();
        let second = store.write_durable_blob(b"v2").unwrap();
        store
            .durably(|store| store.put_draft(&account, Some(draft.id), &second, "{}"))
            .unwrap();
        // Back to the first text: its bytes are a candidate, written again, collected meanwhile.
        let again = store.write_durable_blob(b"v1").unwrap();
        assert_eq!(store.gc_blobs().unwrap(), 0);
        store
            .durably(|store| store.put_draft(&account, Some(draft.id), &again, "{}"))
            .unwrap();
        assert_eq!(store.draft_raw(draft.id).unwrap(), b"v1");
        assert_eq!(store.gc_blobs().unwrap(), 1, "the second revision's bytes");
    }

    #[test]
    fn drafts_get_revisions_and_a_server_copy() {
        let (_directory, store, account) = setup();
        let first = store.write_durable_blob(b"v1").unwrap();
        let draft = store
            .durably(|store| store.put_draft(&account, None, &first, "{}"))
            .unwrap();
        assert_eq!(draft.revision, 1);
        let drafts = store.upsert_mailbox(&account, "Drafts", None).unwrap();
        let copy = ServerCopy {
            mailbox: drafts,
            uid: Uid(4),
            uid_validity: Some(UidValidity(9)),
        };
        store.record_draft_copy(draft.id, 1, Some(copy)).unwrap();
        let second = store.write_durable_blob(b"v2").unwrap();
        let saved = store
            .durably(|store| store.put_draft(&account, Some(draft.id), &second, "{}"))
            .unwrap();
        assert_eq!(
            (saved.revision, saved.server_revision, saved.server_copy),
            (2, Some(1), Some(copy))
        );
        assert_eq!(store.draft_raw(draft.id).unwrap(), b"v2");
        assert_eq!(store.gc_blobs().unwrap(), 1, "the first revision's bytes");
        assert_eq!(store.drafts(&account).unwrap().len(), 1);
        assert!(store.remove_draft(draft.id).unwrap().is_some());
        assert_eq!(store.remove_draft(draft.id).unwrap(), None);
        assert!(matches!(
            store.put_draft(&account, Some(draft.id), &second, "{}"),
            Err(Error::UnknownDraft(_))
        ));
    }
}
