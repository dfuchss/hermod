//! The account lifecycle: the engine owns the accounts file and keeps it in step with its
//! accounts; updating or removing an account stops its actor, and removing one also deletes its
//! stored data, its blobs and its keyring entry.

use crate::config::{AccountConfig, Config, DavAccountConfig, DavCollections, Preferences};
use crate::connector::Connector;
use crate::engine::{Engine, EngineSettings};
use crate::error::Error;
use crate::secrets;
use hermod_core::AccountId;
use hermod_protocol::{RemovalProgress, RemovalStep};
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

/// The accounts file of an engine.
pub(crate) struct ConfigFile {
    path: PathBuf,
    /// Saves one at a time, so an older snapshot never overwrites a newer one.
    saving: tokio::sync::Mutex<()>,
}

/// How many messages (or blob files) one step of removing an account deletes: a few seconds of
/// store time at most, and progress is reported after each.
const REMOVAL_BATCH: usize = 2000;

/// How long switching off contacts or calendars waits for the replay of their changes.
const SWITCH_OFF_REPLAY: std::time::Duration = std::time::Duration::from_secs(5);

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
        Self::from_config(
            data_dir,
            config,
            config_file.to_owned(),
            connector,
            settings,
        )
    }

    /// Like [`Self::from_config_file`] with the accounts file already read. The engine takes
    /// everything in `config`: what it left out, its next save would drop from the file.
    pub fn from_config(
        data_dir: &Path,
        config: Config,
        config_file: PathBuf,
        connector: C,
        settings: EngineSettings,
    ) -> Result<Self, Error> {
        let preferences = config.preferences();
        Ok(Self::open(data_dir, config.accounts, connector, settings)?
            .with_dav_accounts(config.dav)?
            .with_identities(config.identities)
            .with_signatures(config.signatures)
            .with_smart_inbox(config.smart_inbox)
            .with_rules(config.rules)
            .with_downloads(config.downloads)
            .keeping_config_file(config_file, preferences))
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
        let mut smart_inbox = user.smart_inbox;
        smart_inbox
            .leave_out
            .retain(|left_out| accounts.iter().any(|it| it.id.as_str() == left_out));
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
            contacts: preferences.contacts,
            smart_inbox,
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
        self.commit_contact_defaults(None, change).await
    }

    /// [`Self::commit_dav_accounts`] that also sets whether Local is the chosen default address
    /// book (`local`; None keeps it) in the same save. There is one default address book: one
    /// of a DAV account that becomes the default takes it from Local. Only the choice changes in
    /// memory, and only once the file is written.
    pub(crate) async fn commit_contact_defaults(
        &self,
        local: Option<bool>,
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
        let before = address_book_defaults(&accounts);
        change(&mut accounts)?;
        for account in &mut accounts {
            account.collections.normalise();
        }
        let newly_chosen = address_book_defaults(&accounts)
            .iter()
            .any(|chosen| !before.contains(chosen));
        let local_default = local.unwrap_or_else(|| self.local_chosen() && !newly_chosen);
        if let Some(file) = &self.config_file {
            let mut config = self.config();
            config.dav.clone_from(&accounts);
            config.contacts.local_default = local_default;
            let path = file.path.clone();
            tokio::task::spawn_blocking(move || config.save(&path))
                .await
                .map_err(|error| Error::StoreTask(error.to_string()))??;
        }
        self.user_settings().preferences.contacts.local_default = local_default;
        *self
            .dav_accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner) = accounts;
        Ok(())
    }

    /// Moves the mail account one place up or down in the list of accounts, which is the order
    /// of the `[[account]]` entries of the accounts file: saved atomically with the rest, so
    /// no second list can fall out of step with added, removed or imported accounts. At the
    /// first or last place it does nothing. Actors and stored data are not touched.
    pub async fn move_account(
        &self,
        id: &AccountId,
        direction: hermod_protocol::MoveDirection,
    ) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        let accounts = self.account_configs();
        let index = accounts
            .iter()
            .position(|account| &account.id == id)
            .ok_or_else(|| Error::UnknownAccount(id.to_string()))?;
        let other = match direction {
            hermod_protocol::MoveDirection::Up => index.checked_sub(1),
            hermod_protocol::MoveDirection::Down => {
                Some(index + 1).filter(|next| *next < accounts.len())
            }
        };
        let Some(other) = other else {
            return Ok(());
        };
        self.swap_accounts(index, other);
        if let Err(error) = self.save_config().await {
            self.swap_accounts(index, other);
            return Err(error);
        }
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
    ///
    /// Switching off contacts or calendars first replays the account's waiting changes; if
    /// changes of theirs still wait, it fails with [`Error::CollectionHasChanges`] and nothing
    /// changes.
    pub async fn update_dav_account(&self, account: DavAccountConfig) -> Result<(), Error> {
        self.replay_before_switching_off(&account).await;
        let _lifecycle = self.lifecycle.lock().await;
        self.update_dav_account_locked(account, DavEdit::Form).await
    }

    /// [`Self::update_dav_account`] that discards the changes still waiting for the server of
    /// the contacts or events whose sync it switches off, parked ones too (see
    /// `dav::discard_switched_off`), instead of refusing.
    pub async fn update_dav_account_discarding(
        &self,
        account: DavAccountConfig,
    ) -> Result<(), Error> {
        self.replay_before_switching_off(&account).await;
        let _lifecycle = self.lifecycle.lock().await;
        self.update_dav_account_locked(account, DavEdit::Discard)
            .await
    }

    /// Sends the account's waiting changes if the edit switches off its contacts or calendars
    /// on the same server, so that only what cannot be sent now holds the switch back.
    async fn replay_before_switching_off(&self, account: &DavAccountConfig) {
        let Ok(old) = self.dav_account(&account.id) else {
            return;
        };
        let mut new = account.clone();
        new.url = crate::normalized_url(&new.url);
        let off = (old.contacts && !new.contacts) || (old.calendars && !new.calendars);
        if off && old.same_server(&new) {
            // Offline, refused or slow (the replay goes on in the actor): the check after it
            // tells, without the settings waiting for a network timeout.
            let _ = tokio::time::timeout(SWITCH_OFF_REPLAY, self.replay_dav(&account.id)).await;
        }
    }

    /// [`Self::update_dav_account`] with the lifecycle lock held by the caller (the lock is not
    /// reentrant), for the edit `how` says: what happens to the account's choice of
    /// collections, its stored data and its waiting changes.
    pub(crate) async fn update_dav_account_locked(
        &self,
        mut account: DavAccountConfig,
        how: DavEdit,
    ) -> Result<(), Error> {
        account.url = crate::normalized_url(&account.url);
        let id = account.id.clone();
        let old = self.dav_account(&id)?;
        let same_server = old.same_server(&account);
        match how {
            DavEdit::Import => {}
            DavEdit::Form | DavEdit::Discard if !same_server => {
                account.collections = DavCollections::default();
            }
            DavEdit::Form | DavEdit::Discard | DavEdit::Redirect => {
                account.collections.clone_from(&old.collections);
            }
        }
        let other_server = how != DavEdit::Redirect && !same_server;
        let watched = self.pause_actor(&id).await;
        // After the actor stopped, so a sync that was running cannot report a redirect for the
        // old settings behind it. An edit settles whatever redirect waited for confirmation.
        self.forget_dav_redirect(&id);
        let result = self.apply_dav_update(account, other_server, how).await;
        self.resume_actor(&id);
        if watched {
            self.watch_dav(&id).await?;
        }
        result
    }

    /// The part of [`Self::update_dav_account`] that runs while no actor of the account does.
    ///
    /// With [`DavEdit::Redirect`] (a confirmed redirect) the waiting changes are parked in one
    /// transaction before the new settings are taken, so none is ever replayed to the new
    /// address. If that store step fails, the settings stay as they were. If saving them fails,
    /// the changes parked by this call wait again, as before the move. Once the settings are
    /// saved, changes queued meanwhile are parked too. With [`DavEdit::Discard`] the waiting
    /// changes of what is switched off go once the settings are saved.
    async fn apply_dav_update(
        &self,
        account: DavAccountConfig,
        other_server: bool,
        how: DavEdit,
    ) -> Result<(), Error> {
        let (park_queue, discard) = (how == DavEdit::Redirect, how == DavEdit::Discard);
        if !other_server && !discard {
            let checked = account.clone();
            self.store
                .try_run(move |store| crate::dav::check_switched_off(store, &checked))
                .await?;
        }
        let parked = if park_queue {
            self.park_dav_changes(&account, true).await?
        } else {
            Vec::new()
        };
        let updated = account.clone();
        let committed = self
            .commit_dav_accounts(|accounts| {
                if let Some(slot) = accounts.iter_mut().find(|known| known.id == updated.id) {
                    *slot = updated;
                }
                crate::dav_collections::one_default(accounts, &account.id);
                Ok(())
            })
            .await;
        if let Err(error) = committed {
            if !parked.is_empty() {
                let id = account.id.clone();
                let _ = self
                    .store
                    .try_run(move |store| crate::dav_queue::unpark(store, &id, &parked))
                    .await;
            }
            return Err(error);
        }
        if park_queue {
            return self.park_dav_changes(&account, false).await.map(drop);
        }
        self.store
            .try_run(move |store| {
                if other_server {
                    store.remove_account(&account.id)?;
                } else if discard {
                    crate::dav::discard_switched_off(store, &account)?;
                }
                crate::dav::register(store, &account)?;
                Ok::<_, Error>(())
            })
            .await
    }

    /// Parks the waiting changes of the account for the user (all or none, in one
    /// transaction), after registering it in the store as it is now if `register`; returns
    /// which were parked. The store's own steps of `register` keep their transactions.
    async fn park_dav_changes(
        &self,
        account: &DavAccountConfig,
        register: bool,
    ) -> Result<Vec<i64>, Error> {
        let account = account.clone();
        self.store
            .try_run(move |store| {
                if register {
                    crate::dav::register(store, &account)?;
                }
                store.atomically(|store| {
                    crate::dav_queue::park_all(store, &account.id, &account.url)
                })
            })
            .await
    }

    /// Removes the mail or DAV account `id`: its actor stops, it leaves the accounts file, and
    /// everything stored for it (mail, queued changes and outgoing mail, drafts, contacts,
    /// calendars), its blobs and its keyring password are deleted. An error deleting the
    /// password is reported after everything else is done.
    ///
    /// A large account takes long: see [`Self::remove_account_with_progress`].
    pub async fn remove_account(&self, id: &AccountId) -> Result<(), Error> {
        self.remove_account_with_progress(id, |_| {}).await
    }

    /// [`Self::remove_account`] that tells `progress` how far it is. The account leaves the
    /// accounts file first, so a crash midway leaves no half account to use: only rows and
    /// blobs nobody lists (the blobs are swept at the next start). The messages then go in
    /// batches of [`REMOVAL_BATCH`], each its own transaction, so the store is free for other
    /// work between them; then the rest of its rows, then its blobs (only those nothing else
    /// refers to, in batches too) and the password.
    pub async fn remove_account_with_progress(
        &self,
        id: &AccountId,
        progress: impl Fn(RemovalProgress) + Send + Sync + 'static,
    ) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        if self.account(id).is_err() && self.dav_account(id).is_err() {
            return Err(Error::UnknownAccount(id.to_string()));
        }
        // Paused (before it is forgotten, so no sync slips in between) until its data is gone:
        // no actor writes to the rows deleted below.
        let watched = self.pause_actor(id).await;
        self.forget_dav_redirect(id);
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
        self.forget_smart_inbox(id);
        self.forget_rules_of(id);
        self.downloads.forget(id);
        let result = self.delete_account_data(id, &progress).await;
        self.resume_actor(id);
        result
    }

    /// The part of [`Self::remove_account`] after the accounts file was saved without it.
    async fn delete_account_data(
        &self,
        id: &AccountId,
        progress: &(impl Fn(RemovalProgress) + Send + Sync + 'static),
    ) -> Result<(), Error> {
        let report = |step, done, total| progress(RemovalProgress { step, done, total });
        let account = id.clone();
        let total = self
            .store
            .run(move |store| store.account_message_count(&account))
            .await?;
        report(RemovalStep::Messages, 0, total);
        let mut done = 0_u64;
        loop {
            let account = id.clone();
            let deleted = self
                .store
                .run(move |store| store.remove_account_messages(&account, REMOVAL_BATCH))
                .await?;
            if deleted == 0 {
                break;
            }
            done += u64::try_from(deleted).unwrap_or(u64::MAX);
            report(RemovalStep::Messages, done.min(total), total);
        }
        report(RemovalStep::Records, 0, 0);
        let removed = id.clone();
        let files = self
            .store
            .run(move |store| {
                store.remove_account(&removed)?;
                store.unreferenced_blob_count()
            })
            .await?;
        report(RemovalStep::Blobs, 0, files);
        let mut done = 0_u64;
        loop {
            let handled = self
                .store
                .run(|store| store.gc_blobs_batch(REMOVAL_BATCH))
                .await?;
            if handled == 0 {
                break;
            }
            done += u64::try_from(handled).unwrap_or(u64::MAX);
            report(RemovalStep::Blobs, done.min(files), files);
        }
        report(RemovalStep::Password, 0, 0);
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

    pub(crate) fn paused_accounts(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashSet<AccountId>> {
        self.paused.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What an update of a DAV account does with its choice of collections, its stored data and
/// its waiting changes ([`Engine::update_dav_account_locked`]). Another server is another
/// host, port or user ([`DavAccountConfig::same_server`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DavEdit {
    /// The settings form, which has no choice of collections: the running account's stays on
    /// the same server and starts empty on another, where the stored data is dropped.
    Form,
    /// The settings form, discarding the waiting changes of the contacts or events it
    /// switches off instead of refusing.
    Discard,
    /// Settings imported from another computer: the file's choices; the stored data is
    /// dropped on another server.
    Import,
    /// A confirmed redirect of discovery, the same account at another address: the data and
    /// the choices stay, and the waiting changes are parked for the user.
    Redirect,
}

/// Whose mail the account's server copy is: the server and the user.
fn server_user(account: &AccountConfig) -> (&str, &str) {
    (account.host(), account.username())
}

/// The chosen default address books of the DAV accounts, by account.
fn address_book_defaults(accounts: &[DavAccountConfig]) -> Vec<(AccountId, String)> {
    accounts
        .iter()
        .filter_map(|account| {
            let chosen = account
                .collections
                .default_of(hermod_protocol::DavCollectionKind::AddressBook)?;
            Some((account.id.clone(), chosen.to_owned()))
        })
        .collect()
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
            invitation_calendar: None,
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
