//! The engine façade for DAV accounts: adding, listing, syncing and watching them.

use crate::agenda::calendar_summary;
use crate::config::{DavAccountConfig, DavCollections};
use crate::connector::Connector;
use crate::dav_actor::{self, DavCommand, DavContext};
use crate::dav_collections;
use crate::dav_queue;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::AccountId;
use hermod_core::calendar::Scheduling;
use hermod_protocol::{
    AddressBookSummary, ConflictChoice, DavAccountSummary, DavCollectionKind, DavConflict,
};
use hermod_store::{CollectionKind, Store, StoredAddressBook};
use std::sync::{Arc, PoisonError};
use tokio::sync::{mpsc, oneshot};

impl<C: Connector> Engine<C> {
    /// Adds the DAV accounts of the accounts file; call once after [`Engine::open`]. The
    /// address books or calendars of an account whose switch is off are removed from the store.
    pub fn with_dav_accounts(self, accounts: Vec<DavAccountConfig>) -> Result<Self, Error> {
        for mut account in accounts {
            account.collections.normalise();
            // Ids are unique among mail and DAV accounts (one keyring entry each), also in a
            // hand-edited accounts file.
            crate::local_contacts::refuse_reserved(&account.id)?;
            if self.account(&account.id).is_ok() || self.dav_account(&account.id).is_ok() {
                return Err(Error::DuplicateAccount(account.id.to_string()));
            }
            self.store.run_now(|store| register(store, &account))?;
            self.dav_accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .push(account);
        }
        Ok(self)
    }

    /// Adds a DAV account while running, and to the accounts file if the engine has one.
    pub async fn add_dav_account(&self, mut account: DavAccountConfig) -> Result<(), Error> {
        account.url = crate::normalized_url(&account.url);
        let _lifecycle = self.lifecycle.lock().await;
        if crate::local_contacts::is_local(&account.id)
            || self.account(&account.id).is_ok()
            || self.dav_account(&account.id).is_ok()
        {
            return Err(Error::DuplicateAccount(account.id.to_string()));
        }
        // Nothing reported for an earlier account of this name applies to this one.
        self.forget_dav_redirect(&account.id);
        let registered = account.clone();
        self.store
            .run(move |store| register(store, &registered))
            .await?;
        // One default of a kind: an account added with one (imported settings) takes it over.
        self.commit_dav_accounts(|accounts| {
            if accounts.iter().any(|known| known.id == account.id) {
                return Err(Error::DuplicateAccount(account.id.to_string()));
            }
            let id = account.id.clone();
            accounts.push(account);
            crate::dav_collections::one_default(accounts, &id);
            Ok(())
        })
        .await
    }

    /// The address the discovery of DAV account `id` was redirected to, which the user has not
    /// decided about yet.
    pub fn pending_dav_redirect(&self, id: &AccountId) -> Option<String> {
        self.dav_redirects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .map(|pending| pending.to.clone())
    }

    /// Makes the address DAV account `id`'s discovery was last redirected to
    /// ([`hermod_core::collections::BackendError::Redirected`]) the account's URL, if that is
    /// `expected`, the address the user was shown and confirmed, reported for the account's
    /// URL `synced` as it was then: a redirect or URL that changed meanwhile is refused. Only the
    /// reported address is taken, never one the caller names, and only over `https://`;
    /// refused if none waits.
    ///
    /// What is stored for the account (contacts, events) is kept, and the sync discovers the
    /// collections again. Its waiting changes are not sent to the new address unchecked: they
    /// are parked as changes for the user to settle (see the conflict list), who then decides
    /// per change, because nothing yet shows that the new address serves the same collections.
    pub async fn confirm_dav_redirect(
        &self,
        id: &AccountId,
        (expected, synced): (&str, &str),
    ) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        let refused = |reason: &str| {
            Error::Backend(hermod_core::collections::BackendError::Configuration(
                reason.to_owned(),
            ))
        };
        let mut account = self.dav_account(id)?;
        let pending = self
            .dav_redirects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or_else(|| refused("no redirect waits for your confirmation"))?;
        if crate::normalized_url(expected) != crate::normalized_url(&pending.to)
            || crate::normalized_url(&account.url) != pending.synced
            || crate::normalized_url(synced) != pending.synced
        {
            return Err(refused("the address changed, check again"));
        }
        if !crate::is_https(&pending.to) {
            return Err(refused("the address is not an https:// address"));
        }
        account.url = crate::normalized_url(&pending.to);
        let result = self
            .update_dav_account_locked(account, crate::accounts::DavEdit::Redirect)
            .await;
        // Still waiting for the user to try again, if the account still has the URL the redirect
        // was reported for (an error after the new settings were saved leaves them on), and no
        // newer report came meanwhile.
        let unchanged = self
            .dav_account(id)
            .is_ok_and(|account| crate::normalized_url(&account.url) == pending.synced);
        if result.is_err() && unchanged {
            self.dav_redirects
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(id.clone())
                .or_insert(pending);
        }
        result
    }

    /// Forgets the redirect waiting for the user's confirmation, if any.
    pub(crate) fn forget_dav_redirect(&self, id: &AccountId) {
        self.dav_redirects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
    }

    /// Drops the DAV account from the running list (not from the store or the file).
    pub(crate) fn forget_dav_account(&self, id: &AccountId) -> Option<DavAccountConfig> {
        let mut accounts = self
            .dav_accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let index = accounts.iter().position(|account| &account.id == id)?;
        Some(accounts.remove(index))
    }

    /// The DAV accounts with their synced address books.
    pub async fn dav_accounts(&self) -> Result<Vec<DavAccountSummary>, Error> {
        let accounts = self
            .dav_accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // Local chosen as the default: no DAV address book is.
        let local = self.local_chosen();
        let mut summaries = Vec::with_capacity(accounts.len());
        for account in accounts {
            let config = account.clone();
            let (books, calendars, mut collections, scheduling) = self
                .store
                .run(move |store| {
                    Ok((
                        store.address_books(&config.id)?,
                        store.calendars(&config.id)?,
                        dav_collections::collections(store, &config)?,
                        store.scheduling(&config.id)?,
                    ))
                })
                .await?;
            let choices = &account.collections;
            if local {
                for collection in &mut collections {
                    if collection.kind == DavCollectionKind::AddressBook {
                        collection.default = false;
                    }
                }
            }
            summaries.push(DavAccountSummary {
                id: account.id.to_string(),
                url: account.url.clone(),
                username: account.username.clone(),
                sync_contacts: account.contacts,
                sync_calendars: account.calendars,
                address_books: books
                    .into_iter()
                    .map(|book| address_book_summary(book, choices, local))
                    .collect(),
                calendars: calendars
                    .into_iter()
                    .map(|calendar| calendar_summary(calendar, choices))
                    .collect(),
                insecure_local_test: account.insecure_plain_loopback,
                invitations_by: account.invitations_by,
                server_schedules: scheduling.map(|found| found.server),
                collections,
            });
        }
        Ok(summaries)
    }

    /// Syncs the address books and calendars of the DAV account once (what it has switched
    /// on); progress also goes out as events.
    pub async fn sync_dav(&self, account: &AccountId) -> Result<(), Error> {
        let (reply, response) = oneshot::channel();
        self.send_dav_command(account, DavCommand::Sync { reply })
            .await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Syncs the DAV account on the poll interval until [`Engine::shutdown`].
    pub async fn watch_dav(&self, account: &AccountId) -> Result<(), Error> {
        self.send_dav_command(account, DavCommand::Watch).await?;
        self.watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account.clone());
        Ok(())
    }

    /// Replays the DAV account's waiting changes to contacts and events now; returns how many
    /// reached the server. Offline, it fails and the changes keep waiting.
    pub async fn replay_dav(&self, account: &AccountId) -> Result<u32, Error> {
        let (reply, response) = oneshot::channel();
        self.send_dav_command(account, DavCommand::Replay { reply: Some(reply) })
            .await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Asks the DAV account's actor to replay its waiting changes soon (without waiting), and
    /// the reminders to read the calendars again.
    pub(crate) async fn nudge_dav(&self, account: &AccountId) {
        self.reminders.calendars_changed();
        // A paused or stopped actor replays when it starts again.
        let _ = self
            .send_dav_command(account, DavCommand::Replay { reply: None })
            .await;
    }

    /// Like [`Self::nudge_dav`]; once that replay ended, the mail account `sending` sends its
    /// outbox, where the replay put the invitation mail of the changes the server took (also if
    /// it failed on another one).
    /// Without waiting; a paused or stopped actor is skipped (its next run sends the mail).
    pub(crate) async fn nudge_dav_then_outbox(&self, account: &AccountId, sending: &AccountId) {
        self.reminders.calendars_changed();
        let dav = self.dav_commands(account).await.ok();
        let mail = self.actor_commands(sending).await.ok();
        tokio::spawn(async move {
            if let Some(dav) = dav {
                let (reply, response) = oneshot::channel();
                let _ = dav.send(DavCommand::Replay { reply: Some(reply) }).await;
                let _ = response.await;
            }
            if let Some(mail) = mail {
                let _ = mail.try_send(crate::actor::Command::Replay);
            }
        });
    }

    /// After a move: the target's account replays (saving the copy), then the source's account
    /// (whose deletion of the original waited for the copy), without waiting for either. An
    /// actor that is paused or stopped is skipped (it replays when it starts again); the other
    /// one is still asked. If the copy cannot be saved now, the deletion goes with a later
    /// replay of the source's account.
    pub(crate) async fn nudge_after_move(&self, moved: &crate::dav_move::Moved) {
        if matches!(moved.copy, crate::dav_queue::Item::Event(_)) {
            self.reminders.calendars_changed();
        }
        let first = self.dav_commands(&moved.target).await.ok();
        let then = match &moved.source {
            Some(source) => self.dav_commands(source).await.ok(),
            None => None,
        };
        tokio::spawn(async move {
            if let Some(first) = first {
                let (reply, response) = oneshot::channel();
                let sent = first
                    .send(DavCommand::Replay { reply: Some(reply) })
                    .await
                    .is_ok();
                if !sent || !matches!(response.await, Ok(Ok(_))) {
                    return;
                }
            }
            if let Some(then) = then {
                let _ = then.send(DavCommand::Replay { reply: None }).await;
            }
        });
    }

    /// The changes to contacts and events the servers did not take, waiting for the user.
    pub async fn dav_conflicts(&self) -> Result<Vec<DavConflict>, Error> {
        let accounts = self.dav_account_ids();
        self.store
            .try_run(move |store| {
                let mut conflicts = Vec::new();
                for account in &accounts {
                    conflicts.extend(dav_queue::conflicts(store, account)?);
                }
                Ok(conflicts)
            })
            .await
    }

    /// Settles a waiting change the user's way (see [`ConflictChoice`]), then replays.
    pub async fn resolve_dav_conflict(&self, id: i64, choice: ConflictChoice) -> Result<(), Error> {
        let accounts = self.dav_account_ids();
        // The user's own event kept over the server's copy: its waiting mail is written anew,
        // as its SEQUENCE may have gone up (see `dav_queue::keep_mine`).
        let mut renewing = None;
        if choice == ConflictChoice::KeepMine
            && let Some(event) = self
                .store
                .try_run(move |store| dav_queue::mailing_event(store, id))
                .await?
        {
            renewing = self
                .organizing_event(event)
                .await?
                .map(|organizing| (event, organizing));
        }
        let account = self
            .store
            .try_run(move |store| {
                let account = accounts
                    .into_iter()
                    .find(|account| {
                        dav_queue::conflicts(store, account)
                            .is_ok_and(|found| found.iter().any(|conflict| conflict.id == id))
                    })
                    .ok_or_else(|| {
                        Error::DavChange("this change is no longer waiting".to_owned())
                    })?;
                let readers = dav_queue::Readers {
                    window: crate::ical::window_around(hermod_protocol::unix_now()),
                };
                dav_queue::resolve(store, id, choice, &readers, |store| match renewing {
                    Some((event, organizing)) => organizing.renew(store, event),
                    None => Ok(()),
                })?;
                Ok(account)
            })
            .await?;
        self.nudge_dav(&account).await;
        Ok(())
    }

    /// How many changes to contacts and events wait for the server, by DAV account.
    pub async fn pending_dav_changes(&self) -> Result<Vec<(AccountId, usize)>, Error> {
        let accounts = self.dav_account_ids();
        self.store
            .run(move |store| {
                let mut counts = Vec::new();
                for account in accounts {
                    let count = store.count_operations(&account)?;
                    if count > 0 {
                        counts.push((account, count));
                    }
                }
                Ok(counts)
            })
            .await
    }

    /// The ids of the DAV accounts.
    pub fn dav_account_ids(&self) -> Vec<AccountId> {
        self.dav_accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|account| account.id.clone())
            .collect()
    }

    pub fn is_dav_account(&self, id: &AccountId) -> bool {
        self.dav_account(id).is_ok()
    }

    pub(crate) fn dav_account(&self, id: &AccountId) -> Result<DavAccountConfig, Error> {
        self.dav_accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|account| &account.id == id)
            .cloned()
            .ok_or_else(|| Error::UnknownAccount(id.to_string()))
    }

    pub(crate) async fn send_dav_command(
        &self,
        account: &AccountId,
        command: DavCommand,
    ) -> Result<(), Error> {
        self.dav_commands(account)
            .await?
            .send(command)
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))
    }

    /// The command channel of the DAV account's actor, starting it first if needed.
    async fn dav_commands(&self, account: &AccountId) -> Result<mpsc::Sender<DavCommand>, Error> {
        let mut actors = self.dav_actors.lock().await;
        if self.is_relocating() {
            return Err(Error::Relocating);
        }
        if self.is_paused(account) {
            return Err(Error::ActorStopped(account.to_string()));
        }
        // Read after the pause check, so an update that ran meanwhile is not undone.
        let config = self.dav_account(account)?;
        let actor = actors.entry(account.clone()).or_insert_with(|| {
            dav_actor::spawn(DavContext {
                account: config,
                connector: Arc::clone(&self.connector),
                store: self.store.clone(),
                events: self.events.clone(),
                settings: self.settings,
                redirects: Arc::clone(&self.dav_redirects),
            })
        });
        Ok(actor.commands.clone())
    }
}

/// Stores the DAV account and removes what it no longer syncs: its address books with their
/// contacts if contacts are switched off, its calendars with their events if calendars are.
/// One whose items have changes waiting for the server stays with them (a move's waiting
/// deletion of its original, for one), so nothing is dropped silently; see also
/// [`check_switched_off`].
pub(crate) fn register(
    store: &mut Store,
    account: &DavAccountConfig,
) -> Result<(), hermod_store::Error> {
    store.upsert_account(&account.id)?;
    // Google always schedules, for the account's address: so taken until the first discovery
    // says more, also offline.
    if hermod_dav::is_google_url(&account.url) && store.scheduling(&account.id)?.is_none() {
        let login = account.username.trim().to_ascii_lowercase();
        let scheduling = Scheduling {
            server: true,
            addresses: login.contains('@').then_some(login).into_iter().collect(),
        };
        store.set_scheduling(&account.id, &scheduling)?;
    }
    // If the queue cannot be read, nothing is removed.
    let Ok((books, calendars)) = dav_queue::collections_with_changes(store, &account.id) else {
        return Ok(());
    };
    if !account.contacts {
        let kept: Vec<String> = store
            .address_books(&account.id)?
            .into_iter()
            .filter(|book| books.contains(&book.id))
            .map(|book| book.remote_id)
            .collect();
        store.remove_address_books_except(&account.id, &kept)?;
        if kept.is_empty() {
            store.set_listed_collections(&account.id, CollectionKind::AddressBook, &[])?;
        }
    }
    if !account.calendars {
        let kept: Vec<String> = store
            .calendars(&account.id)?
            .into_iter()
            .filter(|calendar| calendars.contains(&calendar.id))
            .map(|calendar| calendar.remote_id)
            .collect();
        store.remove_calendars_except(&account.id, &kept)?;
        if kept.is_empty() {
            store.set_listed_collections(&account.id, CollectionKind::Calendar, &[])?;
        }
    }
    Ok(())
}

/// Refuses switching off contacts or calendars of the account (`account` as it will be) while
/// changes of their items wait for the server ([`Error::CollectionHasChanges`]).
pub(crate) fn check_switched_off(store: &Store, account: &DavAccountConfig) -> Result<(), Error> {
    let (books, calendars) = dav_queue::collections_with_changes(store, &account.id)?;
    if !account.contacts && !books.is_empty() {
        return Err(Error::CollectionHasChanges {
            name: format!("An address book of {}", account.id),
            settled_in: "Contacts",
        });
    }
    if !account.calendars && !calendars.is_empty() {
        return Err(Error::CollectionHasChanges {
            name: format!("A calendar of {}", account.id),
            settled_in: "Calendar",
        });
    }
    Ok(())
}

/// Drops the waiting changes (parked ones too) of the account's contacts or events that
/// `account` (as it will be) no longer syncs, in one transaction. A moved item's deletion that
/// goes leaves the original on the server (the copy stays where it went); a moved item's copy
/// that goes lets its original come back (see `dav_move.rs`).
pub(crate) fn discard_switched_off(store: &Store, account: &DavAccountConfig) -> Result<(), Error> {
    store.atomically(|store| {
        for (operation, change, _) in dav_queue::queued(store, &account.id)? {
            let off = match change.item() {
                dav_queue::Item::Contact(_) => !account.contacts,
                dav_queue::Item::Event(_) => !account.calendars,
            };
            if off {
                store.remove_operation(operation.id)?;
            }
        }
        Ok(())
    })
}

fn address_book_summary(
    book: StoredAddressBook,
    choices: &DavCollections,
    local_chosen: bool,
) -> AddressBookSummary {
    AddressBookSummary {
        id: book.id.0,
        default: !local_chosen
            && dav_collections::is_default(
                choices,
                DavCollectionKind::AddressBook,
                &book.remote_id,
                book.read_only,
            ),
        account: book.account.to_string(),
        name: book.display_name.unwrap_or(book.remote_id),
        contact_count: book.contact_count,
        read_only: book.read_only,
        local: false,
    }
}
