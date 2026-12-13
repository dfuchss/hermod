//! Shared access to the synchronous store from async code: one writing connection behind a
//! mutex for every change, and a few read-only connections for what the user waits for
//! (lists, the open message, search, counts), so those never queue behind a sync batch.

use crate::config::AccountConfig;
use crate::error::Error;
use hermod_store::Store;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

/// Read-only connections beside the writer: a list, the open message and a search at once.
const READERS: usize = 3;

/// Records the account in the store; a POP3 account gets its local mailboxes.
pub(crate) fn register_account(
    store: &Store,
    account: &AccountConfig,
) -> Result<(), hermod_store::Error> {
    store.upsert_account(&account.id)?;
    if account.pop3().is_some() {
        crate::pop::create_local_mailboxes(store, &account.id)?;
    }
    Ok(())
}

/// The store's writer behind a mutex and its readers; every call runs on tokio's blocking
/// pool.
#[derive(Clone)]
pub(crate) struct StoreHandle {
    writer: Arc<Mutex<Store>>,
    readers: Arc<[Mutex<Store>]>,
    /// Where the next read looks for a free reader first.
    next_reader: Arc<AtomicUsize>,
}

impl StoreHandle {
    /// Opens the store and registers the accounts in it.
    pub(crate) fn open(data_dir: &Path, accounts: &[AccountConfig]) -> Result<Self, Error> {
        let store = Store::open(data_dir)?;
        for account in accounts {
            register_account(&store, account)?;
        }
        let readers = (0..READERS)
            .map(|_| store.reader().map(Mutex::new))
            .collect::<Result<Vec<_>, _>>()?;
        let handle = Self {
            writer: Arc::new(Mutex::new(store)),
            readers: readers.into(),
            next_reader: Arc::new(AtomicUsize::new(0)),
        };
        handle.sweep_blobs_in_background();
        Ok(handle)
    }

    /// Deletes every blob nothing references, also those a crash orphaned between their write
    /// and their row (the routine collection after a sync only checks candidates). It reads the
    /// whole blob directory, so it runs on a thread of its own instead of delaying startup;
    /// writes wait for it, reads do not. A failure leaves the blobs for the next start.
    fn sweep_blobs_in_background(&self) {
        let writer = Arc::clone(&self.writer);
        let _ = std::thread::Builder::new()
            .name("hermod-blob-sweep".to_owned())
            .spawn(move || {
                if let Ok(store) = writer.lock() {
                    let _ = store.sweep_blobs();
                }
            });
    }

    /// Registers an account added while running.
    pub(crate) async fn add_account(&self, account: &AccountConfig) -> Result<(), Error> {
        let account = account.clone();
        self.run(move |store| register_account(store, &account))
            .await
    }

    /// Runs `task` on the calling thread; only for setup before anything else uses the store.
    pub(crate) fn run_now<Output>(
        &self,
        task: impl FnOnce(&mut Store) -> Result<Output, hermod_store::Error>,
    ) -> Result<Output, Error> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| Error::StoreTask("an earlier store task panicked".to_owned()))?;
        Ok(task(&mut guard)?)
    }

    /// Runs `task` on the calling thread with the data directory while the writer is held,
    /// after copying the WAL into the database where readers allow: nothing is written to
    /// the store meanwhile (readers never write). A panic in `task` is an error, caught while
    /// the writer is still held, so it does not poison the writer for every later change.
    /// Blocks; never on the async runtime.
    pub(crate) fn frozen<Output>(
        &self,
        task: impl FnOnce(&Path) -> Output,
    ) -> Result<Output, Error> {
        let guard = self
            .writer
            .lock()
            .map_err(|_| Error::StoreTask("an earlier store task panicked".to_owned()))?;
        // A reader that holds the WAL keeps it; it is copied with the database then.
        let _ = guard.scrub_wal();
        let data_dir = guard.data_dir().to_owned();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(&data_dir)))
            .map_err(|_| Error::StoreTask("the task on the held store panicked".to_owned()))
    }

    pub(crate) async fn run<Output: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Store) -> Result<Output, hermod_store::Error> + Send + 'static,
    ) -> Result<Output, Error> {
        self.try_run(move |store| Ok(task(store)?)).await
    }

    /// Like [`StoreHandle::run`] for tasks that fail with engine errors.
    pub(crate) async fn try_run<Output: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Store) -> Result<Output, Error> + Send + 'static,
    ) -> Result<Output, Error> {
        let store = Arc::clone(&self.writer);
        tokio::task::spawn_blocking(move || {
            let mut guard = store
                .lock()
                .map_err(|_| Error::StoreTask("an earlier store task panicked".to_owned()))?;
            task(&mut guard)
        })
        .await
        .map_err(|error| Error::StoreTask(error.to_string()))?
    }

    /// Runs a read-only `task` on a free reader (waiting for one if all are busy), never
    /// behind the writer. All its queries see one snapshot (one read transaction): what was
    /// committed before its first query, nothing the writer commits meanwhile.
    pub(crate) async fn read<Output: Send + 'static>(
        &self,
        task: impl FnOnce(&Store) -> Result<Output, hermod_store::Error> + Send + 'static,
    ) -> Result<Output, Error> {
        self.try_read(move |store| Ok(task(store)?)).await
    }

    /// Like [`StoreHandle::read`] for tasks that fail with engine errors.
    pub(crate) async fn try_read<Output: Send + 'static>(
        &self,
        task: impl FnOnce(&Store) -> Result<Output, Error> + Send + 'static,
    ) -> Result<Output, Error> {
        let readers = Arc::clone(&self.readers);
        let first = self.next_reader.fetch_add(1, Ordering::Relaxed);
        tokio::task::spawn_blocking(move || {
            let count = readers.len();
            let free =
                (0..count).find_map(
                    |offset| match readers[(first + offset) % count].try_lock() {
                        Ok(guard) => Some(Ok(guard)),
                        Err(TryLockError::WouldBlock) => None,
                        Err(TryLockError::Poisoned(_)) => Some(Err(poisoned())),
                    },
                );
            let guard = match free {
                Some(guard) => guard?,
                None => readers[first % count].lock().map_err(|_| poisoned())?,
            };
            guard.atomically(task)
        })
        .await
        .map_err(|error| Error::StoreTask(error.to_string()))?
    }
}

fn poisoned() -> Error {
    Error::StoreTask("an earlier store task panicked".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reads_do_not_wait_for_the_writer() {
        let data_dir = tempfile::TempDir::new().unwrap();
        let store = StoreHandle::open(data_dir.path(), &[]).unwrap();
        let account = hermod_core::AccountId::new("private").unwrap();
        let stored = account.clone();
        store
            .run(move |store| store.upsert_account(&stored))
            .await
            .unwrap();
        // A long write, as a sync batch holding the writer.
        let (started, holding) = tokio::sync::oneshot::channel();
        let writer = store.clone();
        let long_write = tokio::spawn(async move {
            writer
                .run(move |_| {
                    let _ = started.send(());
                    std::thread::sleep(Duration::from_secs(2));
                    Ok(())
                })
                .await
        });
        holding.await.unwrap();
        let reading = Instant::now();
        let mailboxes = store
            .read(move |store| store.mailboxes(&account))
            .await
            .unwrap();
        assert_eq!(mailboxes.len(), 0);
        assert!(
            reading.elapsed() < Duration::from_secs(1),
            "the read waited {:?}",
            reading.elapsed()
        );
        long_write.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_sees_one_snapshot_while_the_writer_commits() {
        let data_dir = tempfile::TempDir::new().unwrap();
        let store = StoreHandle::open(data_dir.path(), &[]).unwrap();
        let account = hermod_core::AccountId::new("private").unwrap();
        let stored = account.clone();
        store
            .run(move |store| store.upsert_account(&stored))
            .await
            .unwrap();
        let (first_read, read_once) = std::sync::mpsc::channel();
        let (committed, wait_for_commit) = std::sync::mpsc::channel::<()>();
        let reader = store.clone();
        let read_account = account.clone();
        let reading = tokio::spawn(async move {
            reader
                .read(move |store| {
                    let before = store.mailboxes(&read_account)?.len();
                    let _ = first_read.send(());
                    let _ = wait_for_commit.recv_timeout(Duration::from_secs(5));
                    Ok((before, store.mailboxes(&read_account)?.len()))
                })
                .await
        });
        tokio::task::spawn_blocking(move || read_once.recv())
            .await
            .unwrap()
            .unwrap();
        let written = account.clone();
        store
            .run(move |store| store.upsert_mailbox(&written, "INBOX", None).map(drop))
            .await
            .unwrap();
        committed.send(()).unwrap();
        // Both queries of the read see the store as it was when it began.
        assert_eq!(reading.await.unwrap().unwrap(), (0, 0));
        let after = store
            .read(move |store| store.mailboxes(&account))
            .await
            .unwrap();
        assert_eq!(after.len(), 1);
    }
}
