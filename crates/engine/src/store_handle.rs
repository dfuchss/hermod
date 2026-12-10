//! Shared access to the synchronous store from async code.

use crate::config::AccountConfig;
use crate::error::Error;
use hermod_store::Store;
use std::path::Path;
use std::sync::{Arc, Mutex};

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

/// The store behind a mutex; every call runs on tokio's blocking pool.
#[derive(Clone)]
pub(crate) struct StoreHandle(Arc<Mutex<Store>>);

impl StoreHandle {
    /// Opens the store and registers the accounts in it.
    pub(crate) fn open(data_dir: &Path, accounts: &[AccountConfig]) -> Result<Self, Error> {
        let store = Store::open(data_dir)?;
        // The routine collection only checks candidates; this also finds blobs a crash
        // orphaned between their write and their row.
        store.sweep_blobs()?;
        for account in accounts {
            register_account(&store, account)?;
        }
        Ok(Self(Arc::new(Mutex::new(store))))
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
            .0
            .lock()
            .map_err(|_| Error::StoreTask("an earlier store task panicked".to_owned()))?;
        Ok(task(&mut guard)?)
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
        let store = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || {
            let mut guard = store
                .lock()
                .map_err(|_| Error::StoreTask("an earlier store task panicked".to_owned()))?;
            task(&mut guard)
        })
        .await
        .map_err(|error| Error::StoreTask(error.to_string()))?
    }
}
