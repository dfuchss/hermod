//! The Local address book: Hermod's own, kept only in the store and synced nowhere. It is
//! always there, also without a DAV account (schema step 7 makes it, under the reserved account
//! [`LOCAL_ACCOUNT`]), and works like the address books of DAV accounts: the contacts list,
//! the editor, recipient suggestions, "Move to…". Its contacts are saved and deleted here at
//! once; no op queue is involved. Their remote ids start with [`LOCAL_PREFIX`], and every save
//! gives them a new version (the contacts list reloads a photo when the version changes).
//!
//! New contacts go to Local when the user chose it as the default, and when no DAV address book
//! can take them (none is synced, or all are read-only). The choice is `[contacts]
//! local_default` in the accounts file; choosing a DAV address book as the default clears it,
//! and choosing Local clears the DAV accounts' defaults (one default address book).
//!
//! Moving a Local contact to a DAV address book copies it there (a new contact, saved on the
//! server through the target's queue) and keeps the Local one, hidden, until the server has
//! the copy: the save names it (`local_original`), and once the save is done it is deleted
//! (see `dav_move.rs`). If the copy never reaches the server, the Local contact shows again.

use crate::config::DavAccountConfig;
use crate::connector::Connector;
use crate::dav_queue::{self, Change};
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::AccountId;
use hermod_core::contacts::{AddressBookId, ContactId};
use hermod_protocol::{AddressBookSummary, DavCollectionKind, LOCAL_ACCOUNT};
use hermod_store::{NewContact, Store};
use std::collections::HashSet;
use std::sync::PoisonError;

/// What the remote ids of Local contacts start with.
pub(crate) const LOCAL_PREFIX: &str = "local:";

/// The reserved account of the Local address book.
pub(crate) fn local_account() -> AccountId {
    AccountId::new(LOCAL_ACCOUNT).unwrap_or_else(|_| unreachable!("the Local account id is set"))
}

/// Whether `account` is the Local address book's.
pub(crate) fn is_local(account: &AccountId) -> bool {
    account.as_str() == LOCAL_ACCOUNT
}

/// A fresh, unique id (for remote ids and versions of Local contacts; batch ids only grow).
fn fresh(store: &Store) -> Result<String, Error> {
    Ok(store.new_batch()?.0.to_string())
}

/// Stores a new contact in the Local address book `book`; runs in the caller's transaction.
pub(crate) fn insert(
    store: &Store,
    book: AddressBookId,
    vcard: String,
) -> Result<ContactId, Error> {
    let fields = crate::vcard::fields(&vcard).unwrap_or_default();
    let contact = NewContact {
        remote_id: format!("{LOCAL_PREFIX}{}", fresh(store)?),
        version: fresh(store)?,
        vcard,
        fields,
    };
    Ok(store.insert_contact(book, &contact)?)
}

/// Replaces the text of the Local contact `id` (a new version); runs in the caller's
/// transaction.
pub(crate) fn replace(store: &Store, id: ContactId, vcard: String) -> Result<(), Error> {
    let stored = store.contact(id)?;
    let fields = crate::vcard::fields(&vcard).unwrap_or_default();
    let contact = NewContact {
        remote_id: stored.remote_id,
        version: fresh(store)?,
        vcard,
        fields,
    };
    Ok(store.update_contact(id, &contact)?)
}

/// Saves a contact of the Local address book `book`: a new one (`contact` None) or a change.
pub(crate) fn save(
    store: &Store,
    book: AddressBookId,
    contact: Option<ContactId>,
    vcard: String,
) -> Result<ContactId, Error> {
    store.atomically(|store| {
        let Some(id) = contact else {
            return insert(store, book, vcard);
        };
        if store.contact(id)?.address_book != book {
            return Err(Error::InvalidContact(
                "the contact is in another address book".to_owned(),
            ));
        }
        replace(store, id, vcard)?;
        Ok(id)
    })
}

/// Deletes the Local contact `id` if it is still a Local contact (a move's copy is on the
/// server now, see `dav_move.rs`); runs in the caller's transaction.
pub(crate) fn remove_original(store: &Store, id: ContactId) -> Result<(), Error> {
    let Ok(stored) = store.contact(id) else {
        return Ok(());
    };
    if stored.address_book == store.local_address_book()?.id {
        store.remove_contact(id)?;
    }
    Ok(())
}

/// The Local contacts moving to a DAV address book whose copy is not on the server yet: hidden
/// until it is (then they are deleted), shown again if the copy never gets there.
pub(crate) fn moving(store: &Store, accounts: &[AccountId]) -> Result<HashSet<i64>, Error> {
    let mut found = HashSet::new();
    for account in accounts.iter().filter(|account| !is_local(account)) {
        for (_, change, payload) in dav_queue::queued(store, account)? {
            if let (Change::Save(_), Some(original)) = (change, payload.local_original) {
                found.insert(original);
            }
        }
    }
    Ok(found)
}

/// Whether some DAV address book can take new contacts: a synced, writable one of an account
/// that syncs contacts.
fn dav_book_writable(store: &Store, accounts: &[DavAccountConfig]) -> Result<bool, Error> {
    for account in accounts.iter().filter(|account| account.contacts) {
        if store
            .address_books(&account.id)?
            .iter()
            .any(|book| !book.read_only)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

impl<C: Connector> Engine<C> {
    /// The accounts whose address books the contacts view shows: the DAV accounts and Local.
    pub(crate) fn contact_account_ids(&self) -> Vec<AccountId> {
        let mut accounts = self.dav_account_ids();
        accounts.push(local_account());
        accounts
    }

    /// Whether the user chose Local as the default address book.
    pub(crate) fn local_chosen(&self) -> bool {
        self.preferences().contacts.local_default
    }

    /// The Local address book, with whether new contacts go there: chosen as the default, or
    /// no DAV address book can take them. Its count leaves out contacts that are moving away.
    pub async fn local_address_book(&self) -> Result<AddressBookSummary, Error> {
        let dav = self
            .dav_accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let chosen = self.local_chosen();
        let accounts = self.dav_account_ids();
        self.store
            .try_run(move |store| {
                let book = store.local_address_book()?;
                let moving = moving(store, &accounts)?;
                let leaving = store
                    .contact_entries(book.id)?
                    .iter()
                    .filter(|entry| moving.contains(&entry.id.0))
                    .count();
                let leaving = u64::try_from(leaving).unwrap_or(u64::MAX);
                let default = chosen || !dav_book_writable(store, &dav)?;
                Ok(AddressBookSummary {
                    id: book.id.0,
                    account: LOCAL_ACCOUNT.to_owned(),
                    name: book.display_name.unwrap_or_else(|| "Local".to_owned()),
                    contact_count: book.contact_count.saturating_sub(leaving),
                    read_only: false,
                    default,
                    local: true,
                })
            })
            .await
    }

    /// The contact that has `address` among its addresses, if any (the first one made, if
    /// several have it), in the address books the contacts view shows.
    pub async fn contact_by_address(&self, address: &str) -> Result<Option<ContactId>, Error> {
        let address = address.trim().to_owned();
        if address.is_empty() {
            return Ok(None);
        }
        let accounts = self.contact_account_ids();
        self.store
            .try_run(move |store| {
                let moving = moving(store, &accounts)?;
                for id in store.contacts_with_email(&address)? {
                    if moving.contains(&id.0) {
                        continue;
                    }
                    let book = store.address_book(store.contact(id)?.address_book)?;
                    if accounts.contains(&book.account) {
                        return Ok(Some(id));
                    }
                }
                Ok(None)
            })
            .await
    }

    /// Sets whether Local is the chosen default in memory (the next save of the accounts file
    /// writes it); returns the settings as they were, to put back if that save fails.
    pub(crate) fn mark_local_default(&self, chosen: bool) -> crate::settings::UserSettings {
        let mut user = self.user_settings();
        let old = user.clone();
        user.preferences.contacts.local_default = chosen;
        old
    }

    /// Chooses Local as the default address book (`chosen`; the DAV accounts' defaults are
    /// cleared in the same save) or not (new contacts go to the first writable DAV address
    /// book, else Local).
    pub(crate) async fn choose_local_default(&self, chosen: bool) -> Result<(), Error> {
        let old = self.mark_local_default(chosen);
        let saved = self
            .commit_dav_accounts(|accounts| {
                if chosen {
                    for account in accounts {
                        account
                            .collections
                            .set_default(DavCollectionKind::AddressBook, None);
                    }
                }
                Ok(())
            })
            .await;
        if saved.is_err() {
            *self.user_settings() = old;
        }
        saved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_local_account_is_reserved() {
        assert!(is_local(&local_account()));
        assert!(!is_local(&AccountId::new("local").expect("id")));
    }
}
