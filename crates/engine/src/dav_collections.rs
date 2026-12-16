//! The user's choice of address books and calendars per DAV account: which are synced, and
//! which one new contacts and new events go to by default.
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
use hermod_dav::collection_key;
use hermod_protocol::{CalendarOverride, CalendarSummary, DavCollection, DavCollectionKind};
use hermod_store::{CollectionKind, ListedCollection, Store};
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
            name: collection_name(&listed),
            href: listed.remote_id,
        });
        self.send_choices(account, choices.clone(), switched_off)
            .await?;
        let saved = self
            .commit_dav_accounts(|accounts| {
                for known in accounts.iter_mut().filter(|known| known.id == *account) {
                    known.collections.set_synced(kind, href, synced);
                }
                Ok(())
            })
            .await;
        if let Err(error) = saved {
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

    /// Chooses the address book or calendar `href` of the DAV account as the one new contacts
    /// or events go to (None: no default, the first writable one is used). It must be synced
    /// and writable. There is one default of each kind: choosing one clears the others. The
    /// Local address book is chosen with its account and remote id
    /// ([`hermod_protocol::LOCAL_ACCOUNT`], [`hermod_protocol::LOCAL_ADDRESS_BOOK`]).
    pub async fn set_default_collection(
        &self,
        account: &AccountId,
        kind: DavCollectionKind,
        href: Option<&str>,
    ) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        if crate::local_contacts::is_local(account) {
            if kind != DavCollectionKind::AddressBook
                || href.is_some_and(|href| href != hermod_protocol::LOCAL_ADDRESS_BOOK)
            {
                return Err(Error::UnknownCollection {
                    account: account.to_string(),
                    kind: kind_name(kind),
                    href: href.unwrap_or_default().to_owned(),
                });
            }
            return self.choose_local_default(href.is_some()).await;
        }
        let config = self.dav_account(account)?;
        if let Some(href) = href {
            let listed = self.listed_collection(account, kind, href).await?;
            let name = collection_name(&listed);
            if !config.collections.syncs(kind, href) {
                return Err(Error::NoDefault(format!(
                    "{name} is not synced: switch it on before making it the default"
                )));
            }
            if !config.collections.writable(kind, href, listed.read_only) {
                return Err(Error::NoDefault(format!(
                    "{name} is read-only: nothing new can be added to it"
                )));
            }
        }
        // A DAV address book as the default: Local no longer is (in the same save).
        let local = (kind == DavCollectionKind::AddressBook && href.is_some()).then_some(false);
        self.commit_contact_defaults(local, |accounts| {
            for known in accounts.iter_mut().filter(|known| known.id == *account) {
                known.collections.set_default(kind, href);
            }
            one_default(accounts, account);
            Ok(())
        })
        .await
    }

    /// No DAV account has a default of `kind` any more, nor Local (new contacts or events go to
    /// the first writable one), in one save.
    pub async fn clear_default(&self, kind: DavCollectionKind) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        let local = (kind == DavCollectionKind::AddressBook).then_some(false);
        self.commit_contact_defaults(local, |accounts| {
            for account in &mut *accounts {
                account.collections.set_default(kind, None);
            }
            Ok(())
        })
        .await
    }

    /// The collection `href` as the account's server last listed it.
    pub(crate) async fn listed_collection(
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
            .find(|collection| collection_key(&collection.remote_id) == collection_key(href))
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
}

/// Whether two hrefs name the same collection ([`collection_key`]).
fn same_href(one: &str, other: &str) -> bool {
    collection_key(one) == collection_key(other)
}

/// Keeps one default of each kind across the DAV accounts: the defaults `owner` has clear
/// those of the others (an account added, updated or imported with a default, or a default
/// chosen in Settings).
pub(crate) fn one_default(accounts: &mut [DavAccountConfig], owner: &AccountId) {
    let Some(chosen) = accounts
        .iter()
        .find(|account| account.id == *owner)
        .map(|account| account.collections.clone())
    else {
        return;
    };
    for kind in [DavCollectionKind::AddressBook, DavCollectionKind::Calendar] {
        if chosen.default_of(kind).is_none() {
            continue;
        }
        for other in accounts.iter_mut().filter(|other| other.id != *owner) {
            other.collections.set_default(kind, None);
        }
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
            .any(|book| same_href(&book.remote_id, &off.href) && books.contains(&book.id)),
        DavCollectionKind::Calendar => store.calendars(account)?.into_iter().any(|calendar| {
            same_href(&calendar.remote_id, &off.href) && calendars.contains(&calendar.id)
        }),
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

/// Whether the collection `href` is the default of its kind: chosen, synced and writable.
pub(crate) fn is_default(
    choices: &DavCollections,
    kind: DavCollectionKind,
    href: &str,
    read_only: bool,
) -> bool {
    !read_only && choices.syncs(kind, href) && choices.is_chosen_default(kind, href)
}

/// The calendar an accepted invitation goes to when none is chosen: the default, else the
/// first writable one; None if no calendar can be written.
pub(crate) fn preferred_calendar(calendars: &[CalendarSummary]) -> Option<i64> {
    calendars
        .iter()
        .find(|calendar| calendar.default && !calendar.read_only)
        .or_else(|| calendars.iter().find(|calendar| !calendar.read_only))
        .map(|calendar| calendar.id)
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
            collections.push(listed_collection(&account.collections, kind, listed));
        }
    }
    Ok(collections)
}

/// A collection the server listed, as Hermod shows it: for a calendar with the user's own
/// settings of it (name, colour, read-only in Hermod), and with what the server says.
fn listed_collection(
    choices: &DavCollections,
    kind: DavCollectionKind,
    listed: ListedCollection,
) -> DavCollection {
    let overrides = match kind {
        DavCollectionKind::Calendar => choices.calendar_override(&listed.remote_id),
        DavCollectionKind::AddressBook => CalendarOverride::default(),
    };
    let server_name = listed
        .display_name
        .unwrap_or_else(|| listed.remote_id.clone());
    let read_only = !choices.writable(kind, &listed.remote_id, listed.read_only);
    DavCollection {
        kind,
        name: overrides
            .name
            .clone()
            .unwrap_or_else(|| server_name.clone()),
        color: overrides.color.clone().or_else(|| listed.color.clone()),
        read_only,
        synced: choices.syncs(kind, &listed.remote_id),
        default: is_default(choices, kind, &listed.remote_id, read_only),
        href: listed.remote_id,
        server_name,
        server_color: listed.color,
        server_read_only: listed.read_only,
        overrides,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_counts_only_while_it_is_synced_and_writable() {
        let mut choices = DavCollections::default();
        let kind = DavCollectionKind::Calendar;
        assert!(!is_default(&choices, kind, "/home/", false), "none chosen");
        choices.set_default(kind, Some("/home/"));
        assert!(is_default(&choices, kind, "/home/", false));
        assert!(!is_default(&choices, kind, "/work/", false));
        assert!(!is_default(&choices, kind, "/home/", true), "read-only");
        assert!(
            !is_default(&choices, DavCollectionKind::AddressBook, "/home/", false),
            "the other kind"
        );
        choices.set_synced(kind, "/home/", false);
        assert!(!is_default(&choices, kind, "/home/", false), "switched off");
        choices.set_synced(kind, "/home/", true);
        assert!(is_default(&choices, kind, "/home/", false), "back on");
    }

    #[test]
    fn invitations_go_to_the_default_else_the_first_writable_calendar() {
        let calendar = |id: i64, read_only: bool, default: bool| CalendarSummary {
            id,
            account: "cloud".to_owned(),
            name: format!("calendar {id}"),
            color: None,
            event_count: 0,
            read_only,
            default,
        };
        assert_eq!(preferred_calendar(&[]), None);
        let shared = calendar(1, true, false);
        let home = calendar(2, false, false);
        let work = calendar(3, false, true);
        assert_eq!(
            preferred_calendar(&[shared.clone(), home.clone(), work]),
            Some(3)
        );
        assert_eq!(preferred_calendar(&[shared.clone(), home]), Some(2));
        assert_eq!(preferred_calendar(&[shared]), None);
    }

    fn read_only_here() -> CalendarOverride {
        CalendarOverride {
            read_only: true,
            ..CalendarOverride::default()
        }
    }

    #[test]
    fn a_calendar_read_only_in_hermod_is_no_default_and_takes_no_invitation() {
        let stored = |id: i64, href: &str| hermod_store::StoredCalendar {
            id: hermod_core::calendar::CalendarId(id),
            account: AccountId::new("cloud").expect("account id"),
            remote_id: href.to_owned(),
            display_name: Some(format!("calendar {id}")),
            color: None,
            sync_token: None,
            event_count: 0,
            read_only: false,
        };
        let mut choices = DavCollections::default();
        let kind = DavCollectionKind::Calendar;
        choices.set_default(kind, Some("/work/"));
        let summaries = |choices: &DavCollections| {
            [
                crate::agenda::calendar_summary(stored(1, "/work/"), choices),
                crate::agenda::calendar_summary(stored(2, "/home/"), choices),
            ]
        };
        let writable = summaries(&choices);
        assert!(writable[0].default);
        assert_eq!(preferred_calendar(&writable), Some(1));

        choices.set_calendar_override("/work/", read_only_here());
        let calendars = summaries(&choices);
        assert!(calendars[0].read_only);
        assert!(!calendars[0].default, "a read-only default does not count");
        assert!(!calendars[1].read_only);
        // The invitation goes to the first writable calendar instead, none if there is none.
        assert_eq!(preferred_calendar(&calendars), Some(2));
        assert_eq!(preferred_calendar(&calendars[..1]), None);
        assert!(!is_default(
            &choices,
            kind,
            "/work/",
            calendars[0].read_only
        ));
    }

    #[test]
    fn a_listed_calendar_shows_the_users_settings_and_the_servers() {
        let listed = |read_only: bool| ListedCollection {
            remote_id: "/team/".to_owned(),
            display_name: Some("Team".to_owned()),
            color: Some("#112233".to_owned()),
            read_only,
        };
        let kind = DavCollectionKind::Calendar;
        let mut choices = DavCollections::default();
        let plain = listed_collection(&choices, kind, listed(false));
        assert_eq!(
            (plain.name.as_str(), plain.color.as_deref(), plain.read_only),
            ("Team", Some("#112233"), false)
        );
        assert_eq!(plain.overrides, CalendarOverride::default());

        choices.set_calendar_override(
            "/team",
            CalendarOverride {
                read_only: true,
                color: Some("#abcdef".to_owned()),
                name: Some("Our team".to_owned()),
            },
        );
        let shown = listed_collection(&choices, kind, listed(false));
        assert_eq!(
            (shown.name.as_str(), shown.color.as_deref(), shown.read_only),
            ("Our team", Some("#abcdef"), true)
        );
        assert_eq!(
            (
                shown.server_name.as_str(),
                shown.server_color.as_deref(),
                shown.server_read_only
            ),
            ("Team", Some("#112233"), false)
        );
        assert_eq!(shown.overrides.name.as_deref(), Some("Our team"));
        // An address book of the same URL has no such settings.
        let book = listed_collection(&choices, DavCollectionKind::AddressBook, listed(false));
        assert_eq!((book.name.as_str(), book.read_only), ("Team", false));
        assert_eq!(book.overrides, CalendarOverride::default());
    }

    #[test]
    fn switching_twice_keeps_one_entry() {
        let mut choices = DavCollections::default();
        let kind = DavCollectionKind::AddressBook;
        choices.set_synced(kind, "/club/", false);
        choices.set_synced(kind, "/club/", false);
        assert_eq!(choices.unsynced_address_books, ["/club"]);
        assert!(!choices.syncs(kind, "/club/"));
        assert!(choices.syncs(DavCollectionKind::Calendar, "/club/"));
        choices.set_synced(kind, "/club/", true);
        assert_eq!(choices, DavCollections::default());
    }
}
