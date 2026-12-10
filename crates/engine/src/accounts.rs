//! The account lifecycle: the engine owns the accounts file and keeps it in step with its
//! accounts; updating or removing an account stops its actor, and removing one also deletes its
//! stored data, its blobs and its keyring entry.

use crate::config::{AccountConfig, Config, DavAccountConfig, Notifications};
use crate::connector::Connector;
use crate::engine::{Engine, EngineSettings};
use crate::error::Error;
use crate::secrets;
use hermod_core::AccountId;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

/// The accounts file of an engine.
pub(crate) struct ConfigFile {
    path: PathBuf,
    /// Not the engine's business, kept as read so a save does not lose it.
    notifications: Notifications,
    /// Saves one at a time, so an older snapshot never overwrites a newer one.
    saving: tokio::sync::Mutex<()>,
}

impl<C: Connector> Engine<C> {
    /// Opens the store in `data_dir` with the accounts (mail and DAV) of the accounts file
    /// `config_file`, which the engine then keeps: adding, updating and removing accounts saves
    /// it (atomically).
    pub fn from_config_file(
        data_dir: &Path,
        config_file: &Path,
        connector: C,
        settings: EngineSettings,
    ) -> Result<Self, Error> {
        let config = Config::load(config_file)?;
        Ok(Self::open(data_dir, config.accounts, connector, settings)?
            .with_dav_accounts(config.dav)?
            .keeping_config_file(config_file.to_owned(), config.notifications))
    }

    /// Keeps `path` in step with the accounts from now on (see [`Self::from_config_file`]);
    /// for engines opened with accounts from elsewhere (the demo). `notifications` is written
    /// along unchanged.
    #[must_use]
    pub fn keeping_config_file(mut self, path: PathBuf, notifications: Notifications) -> Self {
        self.config_file = Some(ConfigFile {
            path,
            notifications,
            saving: tokio::sync::Mutex::new(()),
        });
        self
    }

    /// The configuration as the engine has it now.
    pub fn config(&self) -> Config {
        Config {
            accounts: self.account_configs(),
            dav: self
                .dav_accounts
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            notifications: self
                .config_file
                .as_ref()
                .map_or_else(Notifications::default, |file| file.notifications),
        }
    }

    /// Writes the accounts file (if the engine has one) from the running accounts.
    pub(crate) async fn save_config(&self) -> Result<(), Error> {
        let Some(file) = &self.config_file else {
            return Ok(());
        };
        let _saving = file.saving.lock().await;
        let config = self.config();
        let path = file.path.clone();
        tokio::task::spawn_blocking(move || config.save(&path))
            .await
            .map_err(|error| Error::StoreTask(error.to_string()))?
    }

    /// Changes the settings of mail account `account.id` (ids never change): its actor stops
    /// and starts again with them (watching again if it watched). If an IMAP account now points
    /// at another server or user, what the old one had (mailboxes, messages, queued changes) is
    /// deleted and synced anew; its outgoing mail and drafts stay. A POP3 account keeps its
    /// mail, which may be on no server any more. The protocol cannot change: that would make
    /// the stored mail the wrong kind (local mail synced against an IMAP server, say).
    pub async fn update_account(&self, account: AccountConfig) -> Result<(), Error> {
        let id = account.id.clone();
        let old = self.account(&id)?;
        match (old.pop3().is_some(), account.pop3().is_some()) {
            (true, false) => return Err(Error::NotImapAccount(id.to_string())),
            (false, true) => return Err(Error::NotPopAccount(id.to_string())),
            _ => {}
        }
        let other_server = account.pop3().is_none() && server_user(&old) != server_user(&account);
        let watched = self.stop_actor(&id).await;
        self.replace_account(account.clone());
        if let Err(error) = self.save_config().await {
            self.replace_account(old);
            return Err(error);
        }
        self.store
            .try_run(move |store| {
                if other_server {
                    store.forget_server_state(&account.id, crate::operations::SAVE_DRAFT)?;
                    store.gc_blobs()?;
                }
                crate::store_handle::register_account(store, &account)?;
                Ok::<_, Error>(())
            })
            .await?;
        if watched {
            self.watch(&id).await?;
        }
        Ok(())
    }

    /// Changes the settings of DAV account `account.id` (ids never change), like
    /// [`Self::update_account`]; collections switched off are removed from the store.
    pub async fn update_dav_account(&self, account: DavAccountConfig) -> Result<(), Error> {
        let id = account.id.clone();
        let old = self.dav_account(&id)?;
        let other_server = (&old.url, &old.username) != (&account.url, &account.username);
        let watched = self.stop_actor(&id).await;
        let replace = |account: DavAccountConfig| {
            let mut accounts = self
                .dav_accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(slot) = accounts.iter_mut().find(|known| known.id == account.id) {
                *slot = account;
            }
        };
        replace(account.clone());
        if let Err(error) = self.save_config().await {
            replace(old);
            return Err(error);
        }
        self.store
            .try_run(move |store| {
                if other_server {
                    store.remove_account(&account.id)?;
                }
                crate::dav::register(store, &account)?;
                Ok::<_, Error>(())
            })
            .await?;
        if watched {
            self.watch_dav(&id).await?;
        }
        Ok(())
    }

    /// Removes the mail or DAV account `id`: its actor stops, it leaves the accounts file, and
    /// everything stored for it (mail, queued changes and outgoing mail, drafts, contacts,
    /// calendars), its blobs and its keyring password are deleted. An error deleting the
    /// password is reported after everything else is done.
    pub async fn remove_account(&self, id: &AccountId) -> Result<(), Error> {
        if self.account(id).is_err() && self.dav_account(id).is_err() {
            return Err(Error::UnknownAccount(id.to_string()));
        }
        self.stop_actor(id).await;
        let mail = self.forget_account(id);
        let dav = self.forget_dav_account(id);
        if let Err(error) = self.save_config().await {
            self.restore(mail, dav);
            return Err(error);
        }
        let removed = id.clone();
        self.store
            .try_run(move |store| {
                store.remove_account(&removed)?;
                store.gc_blobs()?;
                Ok::<_, Error>(())
            })
            .await?;
        let account = id.clone();
        tokio::task::spawn_blocking(move || secrets::delete_password(&account))
            .await
            .map_err(|error| Error::StoreTask(error.to_string()))?
    }

    /// Puts accounts taken out by [`Self::remove_account`] back (the file could not be saved).
    fn restore(&self, mail: Option<AccountConfig>, dav: Option<DavAccountConfig>) {
        if let Some(account) = mail {
            self.restore_account(account);
        }
        if let Some(account) = dav {
            self.dav_accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .push(account);
        }
    }

    /// Stops the (mail or DAV) actor of the account and waits for it; returns whether the
    /// account was watched (it is not any more).
    async fn stop_actor(&self, id: &AccountId) -> bool {
        let actor = self.actors.lock().await.remove(id);
        if let Some(actor) = actor {
            drop(actor.commands);
            let _ = actor.task.await;
        }
        let dav = self.dav_actors.lock().await.remove(id);
        if let Some(actor) = dav {
            drop(actor.commands);
            let _ = actor.task.await;
        }
        self.watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
    }
}

/// Whose mail the account's server copy is: the server and the user.
fn server_user(account: &AccountConfig) -> (&str, &str) {
    (account.host(), account.username())
}
