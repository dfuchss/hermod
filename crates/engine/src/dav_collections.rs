//! The user's choice of address books and calendars per DAV account: which are synced.
//!
//! The choices are kept in the accounts file by the collection's URL (see
//! [`DavCollections`]); the store keeps what the server listed (synced or not), so that a
//! collection switched off is still shown. Switching one off deletes its contacts or events
//! here, but never changes that have not reached the server: the account's actor replays them
//! first, and refuses while some still wait. Switching one on syncs it afresh.

use crate::config::{DavAccountConfig, DavCollections};
use crate::connector::Connector;
use crate::dav_actor::DavCommand;
use crate::dav_queue;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::AccountId;
use hermod_protocol::{DavCollection, DavCollectionKind};
use hermod_store::{CollectionKind, ListedCollection, Store};
use std::sync::PoisonError;
use tokio::sync::oneshot;

/// A collection the user switches off, for the account's actor.
#[derive(Debug, Clone)]
pub(crate) struct SwitchedOff {
    pub(crate) kind: DavCollectionKind,
    pub(crate) href: String,
    /// What the user calls it, for the error.
    pub(crate) name: String,
}

impl<C: Connector> Engine<C> {
    /// Switches the sync of the address book or calendar `href` of the DAV account on or off.
    /// Off, its contacts or events are deleted here (it stays listed, to be switched on again);
    /// if changes to them have not reached the server yet, they are sent first, and while some
    /// still wait (offline, or refused or in conflict) it fails with
    /// [`Error::CollectionHasChanges`] and nothing changes. On, it is synced afresh in the
    /// background (with [`Engine::sync_dav`] to wait for it).
    pub async fn set_collection_sync(
        &self,
        account: &AccountId,
        kind: DavCollectionKind,
        href: &str,
        synced: bool,
    ) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        let config = self.dav_account(account)?;
        let listed = self.listed_collection(account, kind, href).await?;
        if config.collections.syncs(kind, href) == synced {
            return Ok(());
        }
        let mut choices = config.collections.clone();
        choices.set_synced(kind, href, synced);
        let switched_off = (!synced).then(|| SwitchedOff {
            kind,
            href: href.to_owned(),
            name: collection_name(&listed),
        });
        self.send_choices(account, choices.clone(), switched_off)
            .await?;
        let mut updated = config.clone();
        updated.collections = choices;
        if let Err(error) = self.keep_dav_configs(&[(config.clone(), updated)]).await {
            // The actor goes back to the old choices; what it deleted is synced again.
            let _ = self.send_choices(account, config.collections, None).await;
            return Err(error);
        }
        if synced {
            let (reply, _) = oneshot::channel();
            // The outcome goes out as events; a paused actor syncs when it starts again.
            let _ = self
                .send_dav_command(account, DavCommand::Sync { reply })
                .await;
        }
        Ok(())
    }

    /// The collection `href` as the account's server last listed it.
    async fn listed_collection(
        &self,
        account: &AccountId,
        kind: DavCollectionKind,
        href: &str,
    ) -> Result<ListedCollection, Error> {
        let id = account.clone();
        let listed = self
            .store
            .run(move |store| store.listed_collections(&id, store_kind(kind)))
            .await?;
        listed
            .into_iter()
            .find(|collection| collection.remote_id == href)
            .ok_or_else(|| Error::UnknownCollection {
                account: account.to_string(),
                kind: kind_name(kind),
                href: href.to_owned(),
            })
    }

    /// Hands the choices to the account's actor and waits until it took them.
    async fn send_choices(
        &self,
        account: &AccountId,
        choices: DavCollections,
        switched_off: Option<SwitchedOff>,
    ) -> Result<(), Error> {
        let (reply, response) = oneshot::channel();
        self.send_dav_command(
            account,
            DavCommand::Collections {
                choices,
                switched_off,
                reply,
            },
        )
        .await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Puts the new configurations of DAV accounts in place (`(old, new)`) and saves the
    /// accounts file; if that fails, the old ones are put back.
    async fn keep_dav_configs(
        &self,
        changes: &[(DavAccountConfig, DavAccountConfig)],
    ) -> Result<(), Error> {
        let replace = |pick: fn(&(DavAccountConfig, DavAccountConfig)) -> &DavAccountConfig| {
            let mut accounts = self
                .dav_accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            for change in changes {
                let account = pick(change);
                if let Some(slot) = accounts.iter_mut().find(|known| known.id == account.id) {
                    *slot = account.clone();
                }
            }
        };
        replace(|(_, new)| new);
        let saved = self.save_config().await;
        if saved.is_err() {
            replace(|(old, _)| old);
        }
        saved
    }
}

/// The store's name for the kind.
pub(crate) fn store_kind(kind: DavCollectionKind) -> CollectionKind {
    match kind {
        DavCollectionKind::AddressBook => CollectionKind::AddressBook,
        DavCollectionKind::Calendar => CollectionKind::Calendar,
    }
}

fn kind_name(kind: DavCollectionKind) -> &'static str {
    match kind {
        DavCollectionKind::AddressBook => "address book",
        DavCollectionKind::Calendar => "calendar",
    }
}

/// “Name”, or the URL of a collection without one.
fn collection_name(listed: &ListedCollection) -> String {
    format!(
        "“{}”",
        listed.display_name.as_deref().unwrap_or(&listed.remote_id)
    )
}

/// Removes the stored collection switched off with its items, unless changes to them wait
/// for the server ([`Error::CollectionHasChanges`]); in one call on the store's thread, so no
/// change is queued between the check and the removal.
pub(crate) fn remove_unless_changed(
    store: &mut Store,
    account: &AccountId,
    off: &SwitchedOff,
) -> Result<(), Error> {
    let (books, calendars) = dav_queue::collections_with_changes(store, account)?;
    let waiting = match off.kind {
        DavCollectionKind::AddressBook => store
            .address_books(account)?
            .into_iter()
            .any(|book| book.remote_id == off.href && books.contains(&book.id)),
        DavCollectionKind::Calendar => store
            .calendars(account)?
            .into_iter()
            .any(|calendar| calendar.remote_id == off.href && calendars.contains(&calendar.id)),
    };
    if waiting {
        return Err(Error::CollectionHasChanges {
            name: off.name.clone(),
            settled_in: match off.kind {
                DavCollectionKind::AddressBook => "Contacts",
                DavCollectionKind::Calendar => "Calendar",
            },
        });
    }
    store.remove_collection(account, store_kind(off.kind), &off.href)?;
    Ok(())
}

/// Every collection the account's server listed, for the kinds it syncs, with the choices.
pub(crate) fn collections(
    store: &Store,
    account: &DavAccountConfig,
) -> Result<Vec<DavCollection>, hermod_store::Error> {
    let mut collections = Vec::new();
    for (kind, on) in [
        (DavCollectionKind::AddressBook, account.contacts),
        (DavCollectionKind::Calendar, account.calendars),
    ] {
        if !on {
            continue;
        }
        for listed in store.listed_collections(&account.id, store_kind(kind))? {
            collections.push(DavCollection {
                kind,
                name: listed
                    .display_name
                    .unwrap_or_else(|| listed.remote_id.clone()),
                synced: account.collections.syncs(kind, &listed.remote_id),
                href: listed.remote_id,
                color: listed.color,
                read_only: listed.read_only,
            });
        }
    }
    Ok(collections)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_twice_keeps_one_entry() {
        let mut choices = DavCollections::default();
        let kind = DavCollectionKind::AddressBook;
        choices.set_synced(kind, "/club/", false);
        choices.set_synced(kind, "/club/", false);
        assert_eq!(choices.unsynced_address_books, ["/club/"]);
        assert!(!choices.syncs(kind, "/club/"));
        assert!(choices.syncs(DavCollectionKind::Calendar, "/club/"));
        choices.set_synced(kind, "/club/", true);
        assert_eq!(choices, DavCollections::default());
    }
}
