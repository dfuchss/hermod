//! Local storage: what each account's mail takes, and Free space, which drops the bodies of
//! mail the server still has (older than some days or larger than some size), keeping it by
//! its header like the download options do; reading such a message fetches its body again.
//!
//! Never dropped: anything of a POP3 account (it exists nowhere else), drafts (the Drafts
//! folder; drafts being written and the outbox are not stored mail at all), folders that exist
//! only here (never synced from the server), mail deleted or moved here and not yet on the
//! server, and mail with any change queued for it. Small mail is kept too: its stand-in would
//! save next to nothing.

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::{AccountId, MailboxId};
use hermod_protocol::{AccountStorage, DatabaseCompaction, FreeSpace, FreeSpaceRequest};
use hermod_store::{BodyCriteria, DroppableBody, Store};
use std::path::Path;

/// Mail of this many bytes or fewer keeps its body: a stand-in is about 1 KB plus the header.
const SMALLEST_DROPPED: u64 = 8 * 1024;
/// Messages dropped per store task, so syncs and reading get their turn in between.
const DROPS_PER_TASK: usize = 200;
/// Seconds of a day.
const DAY: i64 = 86_400;

impl<C: Connector> Engine<C> {
    /// Starts moving the data directory: from now on no account actor starts (syncs, sending
    /// and replays refuse with [`Error::Relocating`]), reminders are not checked and the rules
    /// memory is not written. Call it before [`Self::shutdown`]; a move that fails calls
    /// [`Self::end_relocation`].
    pub fn begin_relocation(&self) {
        // Waits for a rules or reminders write under way.
        self.relocating.set(true);
    }

    /// Ends a move that failed: actors may start again.
    pub fn end_relocation(&self) {
        self.relocating.set(false);
    }

    /// Whether the data directory is being moved.
    pub fn is_relocating(&self) -> bool {
        self.relocating.is_set()
    }

    /// Runs `task` with the data directory while nothing is written to it, for moving it
    /// (see [`crate::move_data_dir`]): the store's writer is held until `task` returns, so
    /// every change waits. Stop the actors first ([`Self::shutdown`]); a task that never
    /// returns (it restarts the app) keeps every later change out of the old copy. Blocks:
    /// call it from a thread of its own, not the async runtime.
    pub fn while_frozen<Output>(
        &self,
        task: impl FnOnce(&Path) -> Output,
    ) -> Result<Output, Error> {
        self.store.frozen(task)
    }

    /// What the mail of each account takes: its blobs, its share of the database (estimated
    /// by its part of all messages) and its messages with and without their bodies.
    pub async fn storage(&self) -> Result<Vec<AccountStorage>, Error> {
        let accounts = self.account_configs();
        let ids: Vec<AccountId> = accounts.iter().map(|account| account.id.clone()).collect();
        let (uses, database) = self
            .store
            .read(move |store| {
                let uses = ids
                    .iter()
                    .map(|id| store.storage_use(id))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((uses, store.database_bytes()?))
            })
            .await?;
        let all: u64 = uses.iter().map(|used| used.messages).sum();
        Ok(accounts
            .iter()
            .zip(uses)
            .map(|(account, used)| AccountStorage {
                account: account.id.to_string(),
                database_bytes: share(database, used.messages, all),
                blob_bytes: used.blob_bytes,
                full_messages: used.messages.saturating_sub(used.headers_only),
                headers_only: used.headers_only,
                local: account.incoming_is_local(),
            })
            .collect())
    }

    /// What the database files (`index.sqlite` and its WAL) take on disk, in bytes.
    pub async fn database_size(&self) -> Result<u64, Error> {
        self.store.read(hermod_store::Store::file_bytes).await
    }

    /// Shrinks the database (see [`hermod_store::Store::compact`]): a task on the store's
    /// writer, on a blocking thread. Syncs and other changes wait for it, and it waits for
    /// the task now running; a large store takes about a minute. Fails with a clear error
    /// when the disk has no room for a second copy of the database.
    pub async fn compact_database(&self) -> Result<DatabaseCompaction, Error> {
        let done = self.store.run(|store| store.compact()).await?;
        Ok(DatabaseCompaction {
            before_bytes: done.before_bytes,
            after_bytes: done.after_bytes,
        })
    }

    /// What [`Self::free_space`] would drop now, without dropping anything: how many messages
    /// and their bytes (fewer are freed where another message shares a body's blob).
    pub async fn free_space_preview(&self, request: &FreeSpaceRequest) -> Result<FreeSpace, Error> {
        let droppable = self.droppable(request).await?;
        Ok(FreeSpace {
            messages: droppable.len() as u64,
            bytes: droppable.iter().map(|body| body.size).sum(),
        })
    }

    /// Drops the bodies [`FreeSpaceRequest`] names (see the module docs for what is never
    /// dropped): each such message keeps its header and is fetched whole again when read.
    /// Returns how many messages changed and the bytes of their bodies freed.
    pub async fn free_space(&self, request: &FreeSpaceRequest) -> Result<FreeSpace, Error> {
        let droppable = self.droppable(request).await?;
        let mut freed = FreeSpace::default();
        let mut renamed = Vec::new();
        for chunk in droppable.chunks(DROPS_PER_TASK) {
            let chunk = chunk.to_vec();
            let (done, pairs) = self
                .store
                .run(move |store| drop_bodies(store, &chunk))
                .await?;
            freed.messages += done.messages;
            freed.bytes += done.bytes;
            renamed.extend(pairs);
        }
        self.rules.carry_over(&renamed);
        self.store.run(|store| store.gc_blobs()).await?;
        Ok(freed)
    }

    /// The messages whose bodies `request` drops, of every mailbox of its account that may
    /// lose bodies at all.
    async fn droppable(&self, request: &FreeSpaceRequest) -> Result<Vec<DroppableBody>, Error> {
        let account = AccountId::new(request.account.as_str())
            .map_err(|_| Error::UnknownAccount(request.account.clone()))?;
        let config = self.account(&account)?;
        if config.incoming_is_local() {
            return Err(Error::InvalidSettings(
                "POP3 mail exists nowhere else: Free space keeps it all".to_owned(),
            ));
        }
        if request.older_than_days.is_none() && request.larger_than_kb.is_none() {
            return Err(Error::InvalidSettings(
                "say which bodies to drop: of mail older than some days, or larger than some KB"
                    .to_owned(),
            ));
        }
        let criteria = BodyCriteria {
            arrived_before: request
                .older_than_days
                .map(|days| hermod_protocol::unix_now() - i64::from(days) * DAY),
            larger_than: request
                .larger_than_kb
                .map(|kilobytes| u64::from(kilobytes) * 1024),
            at_least: SMALLEST_DROPPED,
        };
        let mailboxes = self.droppable_mailboxes(&account).await?;
        self.store
            .read(move |store| {
                let mut droppable = Vec::new();
                for mailbox in mailboxes {
                    droppable.extend(store.droppable_bodies(mailbox, &criteria)?);
                }
                Ok(droppable)
            })
            .await
    }

    /// The mailboxes of `account` that may lose bodies: synced from the server (a folder only
    /// here has no UIDVALIDITY yet), not Drafts.
    async fn droppable_mailboxes(&self, account: &AccountId) -> Result<Vec<MailboxId>, Error> {
        let mailboxes = self.visible_mailboxes(account).await?;
        self.store
            .read(move |store| {
                let mut kept = Vec::new();
                for mailbox in mailboxes {
                    let drafts = mailbox
                        .special_use
                        .as_deref()
                        .is_some_and(|special| special.eq_ignore_ascii_case("\\Drafts"));
                    let synced = store.sync_state(mailbox.id)?.uid_validity.is_some();
                    if synced && !drafts {
                        kept.push(mailbox.id);
                    }
                }
                Ok(kept)
            })
            .await
    }
}

/// Drops the bodies of `bodies`; returns what was freed and the old and new hashes.
fn drop_bodies(
    store: &mut Store,
    bodies: &[DroppableBody],
) -> Result<(FreeSpace, Vec<(String, String)>), hermod_store::Error> {
    let mut freed = FreeSpace::default();
    let mut renamed = Vec::new();
    for body in bodies {
        let raw = match store.raw_message(body.id) {
            Ok(raw) => raw,
            // Only its header goes into the stand-in.
            Err(hermod_store::Error::TooLargeToRead(_)) => {
                store.raw_message_start(body.id, crate::manual::START_BYTES)?
            }
            // Damaged or gone meanwhile: nothing to drop.
            Err(hermod_store::Error::MissingBlob(_) | hermod_store::Error::UnknownMessage(_)) => {
                continue;
            }
            Err(error) => return Err(error),
        };
        let stand_in = crate::too_large::headers_only(&raw, body.size);
        if let Some(pair) = store.drop_body(body.id, &body.blob_hash, &stand_in)? {
            freed.messages += 1;
            freed.bytes += body.size.saturating_sub(stand_in.len() as u64);
            renamed.push(pair);
        }
    }
    Ok((freed, renamed))
}

/// `part` of `all` messages' share of `bytes`.
fn share(bytes: u64, part: u64, all: u64) -> u64 {
    if all == 0 {
        return 0;
    }
    let share = u128::from(bytes) * u128::from(part) / u128::from(all);
    u64::try_from(share).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::share;

    #[test]
    fn the_database_is_shared_by_message_count() {
        assert_eq!(share(1_000, 1, 4), 250);
        assert_eq!(share(1_000, 0, 4), 0);
        assert_eq!(share(1_000, 3, 0), 0);
        assert_eq!(share(u64::MAX, 2, 2), u64::MAX);
    }
}
