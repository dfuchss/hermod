//! The account lifecycle: the engine owns the accounts file and keeps it in step with its
//! accounts; updating or removing an account stops its actor, and removing one also deletes its
//! stored data, its blobs and its keyring entry.

use crate::config::{AccountConfig, Config, DavAccountConfig, DavCollections, Preferences};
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
        let preferences = config.preferences();
        Ok(Self::open(data_dir, config.accounts, connector, settings)?
            .with_dav_accounts(config.dav)?
            .with_identities(config.identities)
            .with_signatures(config.signatures)
            .with_rules(config.rules)
            .with_downloads(config.downloads)
            .keeping_config_file(config_file.to_owned(), preferences))
    }

    /// Keeps `path` in step with the accounts from now on (see [`Self::from_config_file`]);
    /// for engines opened with accounts from elsewhere (the demo). `preferences` are written
    /// along, as the settings screen changes them.
    #[must_use]
    pub fn keeping_config_file(mut self, path: PathBuf, preferences: Preferences) -> Self {
        self.config_file = Some(ConfigFile {
            path,
            saving: tokio::sync::Mutex::new(()),
        });
        self.user
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .preferences = preferences;
        self
    }

    /// The configuration as the engine has it now.
    pub fn config(&self) -> Config {
        let user = self.user_snapshot();
        let preferences = user.preferences;
        let accounts = self.account_configs();
        // Identities of removed accounts went with `remove_account`; the others stay in the
        // file, also those that are not used (hand-edited or of an account not configured).
        let identities = user.identities;
        Config {
            accounts,
            dav: self
                .dav_accounts
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            notifications: preferences.notifications,
            undo: preferences.undo,
            reading: preferences.reading,
            appearance: preferences.appearance,
            compose: preferences.compose,
            discovery: preferences.discovery,
            signatures: user.signatures,
            identities,
            rules: self.rules.snapshot(),
            downloads: self.downloads.snapshot(),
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

    /// Changes the DAV accounts with `change` and saves the accounts file with the result: the
    /// running accounts change only once the file is written, and no other save comes between
    /// (the saving lock is held throughout). Call it under the lifecycle lock, which every
    /// change of the DAV accounts holds.
    pub(crate) async fn commit_dav_accounts(
        &self,
        change: impl FnOnce(&mut Vec<DavAccountConfig>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let _saving = match &self.config_file {
            Some(file) => Some(file.saving.lock().await),
            None => None,
        };
        let mut accounts = self
            .dav_accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        change(&mut accounts)?;
        for account in &mut accounts {
            account.collections.normalise();
        }
        if let Some(file) = &self.config_file {
            let mut config = self.config();
            config.dav.clone_from(&accounts);
            let path = file.path.clone();
            tokio::task::spawn_blocking(move || config.save(&path))
                .await
                .map_err(|error| Error::StoreTask(error.to_string()))??;
        }
        *self
            .dav_accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner) = accounts;
        Ok(())
    }

    /// Changes the settings of mail account `account.id` (ids never change): its actor stops
    /// and starts again with them (watching again if it watched). If an IMAP account now points
    /// at another server or user, what the old one had (mailboxes, messages, queued changes) is
    /// deleted and synced anew; its outgoing mail and drafts stay. A POP3 account keeps its
    /// mail, which may be on no server any more. The protocol cannot change: that would make
    /// the stored mail the wrong kind (local mail synced against an IMAP server, say).
    pub async fn update_account(&self, account: AccountConfig) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        let id = account.id.clone();
        let old = self.account(&id)?;
        match (old.pop3().is_some(), account.pop3().is_some()) {
            (true, false) => return Err(Error::NotImapAccount(id.to_string())),
            (false, true) => return Err(Error::NotPopAccount(id.to_string())),
            _ => {}
        }
        let other_server = account.pop3().is_none() && server_user(&old) != server_user(&account);
        let watched = self.pause_actor(&id).await;
        let result = self.apply_update(account, old, other_server).await;
        self.resume_actor(&id);
        // Watched again with the new settings, or with the old ones if they stay.
        if watched {
            self.watch(&id).await?;
        }
        result
    }

    /// The part of [`Self::update_account`] that runs while no actor of the account does.
    async fn apply_update(
        &self,
        account: AccountConfig,
        old: AccountConfig,
        other_server: bool,
    ) -> Result<(), Error> {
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
            .await
    }

    /// Changes the settings of DAV account `account.id` (ids never change), like
    /// [`Self::update_account`]; collections switched off are removed from the store. The
    /// choice of address books and calendars stays as it is (`account.collections` is not
    /// used): it is changed by [`Self::set_collection_sync`] and
    /// [`Self::set_default_collection`] only. On another server or as another user
    /// ([`DavAccountConfig::same_server`]), it starts empty, with the store.
    pub async fn update_dav_account(&self, account: DavAccountConfig) -> Result<(), Error> {
        self.update_dav_account_choosing(account, Choices::Keep)
            .await
    }

    /// [`Self::update_dav_account`], taking the choice of collections from `account` when
    /// `choices` says so (settings imported from another computer).
    pub(crate) async fn update_dav_account_choosing(
        &self,
        mut account: DavAccountConfig,
        choices: Choices,
    ) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        let id = account.id.clone();
        let old = self.dav_account(&id)?;
        let other_server = !old.same_server(&account);
        match (choices, other_server) {
            (Choices::Take, _) => {}
            (Choices::Keep, true) => account.collections = DavCollections::default(),
            (Choices::Keep, false) => account.collections.clone_from(&old.collections),
        }
        let watched = self.pause_actor(&id).await;
        let result = self.apply_dav_update(account, other_server).await;
        self.resume_actor(&id);
        if watched {
            self.watch_dav(&id).await?;
        }
        result
    }

    /// The part of [`Self::update_dav_account`] that runs while no actor of the account does.
    async fn apply_dav_update(
        &self,
        account: DavAccountConfig,
        other_server: bool,
    ) -> Result<(), Error> {
        let updated = account.clone();
        self.commit_dav_accounts(|accounts| {
            if let Some(slot) = accounts.iter_mut().find(|known| known.id == updated.id) {
                *slot = updated;
            }
            crate::dav_collections::one_default(accounts, &account.id);
            Ok(())
        })
        .await?;
        self.store
            .try_run(move |store| {
                if other_server {
                    store.remove_account(&account.id)?;
                }
                crate::dav::register(store, &account)?;
                Ok::<_, Error>(())
            })
            .await
    }

    /// Removes the mail or DAV account `id`: its actor stops, it leaves the accounts file, and
    /// everything stored for it (mail, queued changes and outgoing mail, drafts, contacts,
    /// calendars), its blobs and its keyring password are deleted. An error deleting the
    /// password is reported after everything else is done.
    pub async fn remove_account(&self, id: &AccountId) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        if self.account(id).is_err() && self.dav_account(id).is_err() {
            return Err(Error::UnknownAccount(id.to_string()));
        }
        // Paused (before it is forgotten, so no sync slips in between) until its data is gone:
        // no actor writes to the rows deleted below.
        let watched = self.pause_actor(id).await;
        let mail = self.forget_account(id);
        let dav = self.forget_dav_account(id);
        if let Err(error) = self.save_config().await {
            let is_dav = dav.is_some();
            self.restore(mail, dav);
            self.resume_actor(id);
            if watched && is_dav {
                self.watch_dav(id).await?;
            } else if watched {
                self.watch(id).await?;
            }
            return Err(error);
        }
        // Its identities go with it: an account added later under the same id must not send
        // from them.
        self.forget_identities(id);
        self.forget_rules_of(id);
        self.downloads.forget(id);
        let result = self.delete_account_data(id).await;
        self.resume_actor(id);
        result
    }

    /// The part of [`Self::remove_account`] after the accounts file was saved without it.
    async fn delete_account_data(&self, id: &AccountId) -> Result<(), Error> {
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

    /// Stops the (mail or DAV) actor of the account and waits for it, and keeps another from
    /// starting until [`Self::resume_actor`]; returns whether the account was watched (it is
    /// not any more).
    async fn pause_actor(&self, id: &AccountId) -> bool {
        let actor = {
            let mut actors = self.actors.lock().await;
            self.paused_accounts().insert(id.clone());
            actors.remove(id)
        };
        let dav = {
            let mut actors = self.dav_actors.lock().await;
            self.paused_accounts().insert(id.clone());
            actors.remove(id)
        };
        if let Some(actor) = actor {
            drop(actor.commands);
            let _ = actor.task.await;
        }
        if let Some(actor) = dav {
            drop(actor.commands);
            let _ = actor.task.await;
        }
        self.watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
    }

    /// Lets actors of the account start again.
    fn resume_actor(&self, id: &AccountId) {
        self.paused_accounts().remove(id);
    }

    /// Whether the account's actors are paused ([`Self::pause_actor`]).
    pub(crate) fn is_paused(&self, id: &AccountId) -> bool {
        self.paused_accounts().contains(id)
    }

    fn paused_accounts(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<AccountId>> {
        self.paused.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whose choice of collections a DAV account update uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choices {
    /// The running account's (the form has none).
    Keep,
    /// The given account's (imported settings).
    Take,
}

/// Whose mail the account's server copy is: the server and the user.
fn server_user(account: &AccountConfig) -> (&str, &str) {
    (account.host(), account.username())
}

#[cfg(test)]
mod tests {
    use crate::config::{AccountConfig, ImapServer, Incoming};
    use crate::fake::{FakeConnector, FakeServer, PLAIN};
    use crate::{ConnectionSecurity, Engine, EngineSettings, Error};
    use hermod_core::AccountId;

    fn account() -> AccountConfig {
        AccountConfig {
            id: AccountId::new("work").expect("test setup"),
            incoming: Incoming::Imap(ImapServer {
                host: "imap.example.org".to_owned(),
                port: 993,
                security: ConnectionSecurity::Tls,
                username: "me".to_owned(),
            }),
            openpgp: crate::OpenPgpSettings::default(),
            smime: crate::SmimeSettings::default(),
            authentication: crate::AuthenticationSettings::default(),
            smtp: None,
            sender: None,
        }
    }

    #[tokio::test]
    async fn no_actor_starts_for_an_account_while_it_changes() {
        let directory = tempfile::TempDir::new().expect("test setup");
        let engine = Engine::open(
            directory.path(),
            vec![account()],
            FakeConnector(FakeServer::new(PLAIN)),
            EngineSettings::default(),
        )
        .expect("test setup");
        let id = account().id;
        engine.watch(&id).await.expect("test step");

        // What an update or removal does first: a sync asked for meanwhile starts no actor
        // that could write while the account's rows change.
        assert!(engine.pause_actor(&id).await, "it was watched");
        assert!(engine.actors.lock().await.is_empty());
        assert!(matches!(
            engine.sync(&id).await,
            Err(Error::ActorStopped(_))
        ));
        assert!(engine.actors.lock().await.is_empty());

        engine.resume_actor(&id);
        engine.sync(&id).await.expect("test step");
        engine.shutdown().await;
    }
}
