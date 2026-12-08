//! Shared access to the synchronous store from async code.

use crate::config::AccountConfig;
use crate::error::Error;
use hermod_store::Store;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// The store behind a mutex; every call runs on tokio's blocking pool.
#[derive(Clone)]
pub(crate) struct StoreHandle(Arc<Mutex<Store>>);

impl StoreHandle {
    /// Opens the store and registers the accounts in it.
    pub(crate) fn open(data_dir: &Path, accounts: &[AccountConfig]) -> Result<Self, Error> {
        let store = Store::open(data_dir)?;
        for account in accounts {
            store.upsert_account(&account.id)?;
        }
        Ok(Self(Arc::new(Mutex::new(store))))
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
