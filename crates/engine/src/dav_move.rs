//! Moving a contact to another address book, or an event to another calendar, also to one of
//! another DAV account. A move is a copy made in the target and the deletion of the original,
//! both through the op queues (WebDAV MOVE would only work within one server and login):
//!
//! - One transaction makes the copy here (a new item whose remote id starts with [`PENDING`],
//!   with the item's current text, so waiting edits go along, and the same UID), removes the
//!   original here, and queues the copy's save in the target's account and the original's
//!   deletion in the source's account. The deletion waits for the copy (`waits_for`): the
//!   replay sends it only once the server has taken the copy ([`release`], called when the
//!   save is done). A crash or going offline in between leaves at most both copies, never
//!   neither.
//! - If the copy is never made (the user takes the server's side after the server refused it,
//!   or the target's account is removed), the deletion is dropped and the original comes back
//!   with the next sync ([`gate`]).
//! - Deleting the copy before it reached the server deletes the original too, as the user
//!   asked. Moving the copy on moves the wait along; moving it back to the original's place
//!   makes it a change of the original again.
//! - An item the server never had simply moves here, with its waiting save.

use crate::agenda::summary_of;
use crate::dav_queue::{self, Change, Deleted, Item, PENDING, Payload, Readers, Rebuild};
use crate::error::Error;
use crate::ical;
use hermod_core::AccountId;
use hermod_core::calendar::CalendarId;
use hermod_core::contacts::AddressBookId;
use hermod_store::{QueuedOperation, Store};

/// A stored item as a move needs it.
struct Original {
    collection: i64,
    remote_id: String,
    version: String,
    text: String,
    title: String,
}

/// An address book or a calendar.
struct Collection {
    account: AccountId,
    id: i64,
    name: String,
    read_only: bool,
}

/// What a move did: the copy, the account whose queue has its save, and (if it waits for
/// the copy) the account whose queue has the original's deletion.
#[derive(Debug, Clone)]
pub(crate) struct Moved {
    pub(crate) copy: Item,
    pub(crate) target: AccountId,
    pub(crate) source: Option<AccountId>,
}

/// Moves the stored item into the address book or calendar `to` (store id), in one
/// transaction. `accounts` are the DAV accounts.
pub(crate) fn move_item(
    store: &Store,
    item: Item,
    to: i64,
    accounts: &[AccountId],
) -> Result<Moved, Error> {
    store.atomically(|store| {
        let original = original(store, item)?;
        let source = collection(store, item, original.collection)?;
        let target = collection(store, item, to)?;
        check(&source, &target, accounts)?;
        let waiting = waiting_save(store, item)?;
        if waiting
            .as_ref()
            .is_some_and(|(_, payload)| payload.problem.is_some())
        {
            return Err(Error::DavChange(
                "A change of this item waits for your choice. Settle it first.".to_owned(),
            ));
        }
        if waiting.as_ref().is_some_and(|(_, payload)| {
            payload
                .invitations
                .as_ref()
                .is_some_and(|invitations| !invitations.mail.is_empty())
        }) {
            // The mail would get lost with the change it waits for.
            return Err(Error::DavChange(
                "Mail to the attendees waits to go out with a change of this event. Move it \
                 once the server has that change."
                    .to_owned(),
            ));
        }
        if let Some((operation, _)) = &waiting {
            store.remove_operation(operation.id)?;
        }
        remove(store, item)?;
        if original.remote_id.starts_with(PENDING) {
            let held = waiting.and_then(|(_, payload)| payload.releases);
            return move_new(store, item, &original, &target, held);
        }
        move_stored(store, item, &original, &target, &source.account)
    })
}

fn check(source: &Collection, target: &Collection, accounts: &[AccountId]) -> Result<(), Error> {
    for collection in [source, target] {
        if !accounts.contains(&collection.account) {
            return Err(Error::UnknownAccount(collection.account.to_string()));
        }
    }
    if source.id == target.id {
        return Err(Error::DavChange(format!(
            "It is in “{}” already.",
            target.name
        )));
    }
    if source.read_only {
        return Err(Error::DavChange(format!(
            "“{}” is read-only on the server, so nothing can move out of it.",
            source.name
        )));
    }
    if target.read_only {
        return Err(Error::DavChange(format!(
            "“{}” is read-only on the server, so nothing can move into it.",
            target.name
        )));
    }
    Ok(())
}

/// The original is on the server: the copy's save, and the original's deletion waiting for it.
fn move_stored(
    store: &Store,
    item: Item,
    original: &Original,
    target: &Collection,
    source: &AccountId,
) -> Result<Moved, Error> {
    let copy = insert_copy(store, item, target.id, &original.text)?;
    let save = dav_queue::queue_creation(store, &target.account, copy, &titled(original))?;
    let deletion = Payload {
        deleted: Some(Deleted {
            collection: original.collection,
            id: original.remote_id.clone(),
            version: original.version.clone(),
        }),
        waits_for: Some(save),
        ..titled(original)
    };
    let deletion = dav_queue::queue_deletion(store, source, item, &deletion)?;
    if let Some(queued) = store.operation(save)? {
        let mut payload = dav_queue::payload(&queued)?;
        payload.releases = Some(deletion);
        store.replace_operation(queued.id, &queued.kind, &dav_queue::json(&payload)?)?;
    }
    Ok(Moved {
        copy,
        target: target.account.clone(),
        source: Some(source.clone()),
    })
}

/// The server does not have the item yet: it moves here. If it is itself the copy of a moved
/// item (`held`: the original's waiting deletion), that deletion now waits for the new copy, or
/// is dropped if the item goes back to where the original is.
fn move_new(
    store: &Store,
    item: Item,
    original: &Original,
    target: &Collection,
    held: Option<i64>,
) -> Result<Moved, Error> {
    let held = match held {
        Some(id) => store.operation(id)?,
        None => None,
    };
    let Some(held) = held else {
        let copy = insert_copy(store, item, target.id, &original.text)?;
        dav_queue::queue_creation(store, &target.account, copy, &titled(original))?;
        return Ok(Moved {
            copy,
            target: target.account.clone(),
            source: None,
        });
    };
    let mut deletion = dav_queue::payload(&held)?;
    let Some(deleted) = deletion.deleted.clone() else {
        return Err(Error::DavChange("the deletion names no item".to_owned()));
    };
    if deleted.collection == target.id {
        store.remove_operation(held.id)?;
        return move_back(store, item, original, target, deleted);
    }
    let copy = insert_copy(store, item, target.id, &original.text)?;
    let save = Payload {
        releases: Some(held.id),
        ..titled(original)
    };
    let save = dav_queue::queue_creation(store, &target.account, copy, &save)?;
    deletion.waits_for = Some(save);
    store.replace_operation(held.id, &held.kind, &dav_queue::json(&deletion)?)?;
    let source = collection(store, item, deleted.collection)?.account;
    Ok(Moved {
        copy,
        target: target.account.clone(),
        source: Some(source),
    })
}

/// The copy goes back to the original's place before the move reached the server: it becomes
/// the original again, changed to the copy's text.
fn move_back(
    store: &Store,
    item: Item,
    original: &Original,
    target: &Collection,
    deleted: Deleted,
) -> Result<Moved, Error> {
    let placement = Placement {
        collection: target.id,
        remote_id: deleted.id,
        version: deleted.version,
        text: &original.text,
    };
    let restored = insert(store, item, placement)?;
    dav_queue::queue_save(store, &target.account, restored, &original.title, None)?;
    Ok(Moved {
        copy: restored,
        target: target.account.clone(),
        source: None,
    })
}

fn titled(original: &Original) -> Payload {
    Payload {
        title: original.title.clone(),
        ..Payload::default()
    }
}

fn original(store: &Store, item: Item) -> Result<Original, Error> {
    Ok(match item {
        Item::Contact(id) => {
            let contact = store.contact(id)?;
            Original {
                collection: contact.address_book.0,
                remote_id: contact.remote_id,
                version: contact.version,
                title: contact.display_name.unwrap_or_else(|| "Contact".to_owned()),
                text: contact.vcard,
            }
        }
        Item::Event(id) => {
            let event = store.event(id)?;
            Original {
                collection: event.calendar.0,
                remote_id: event.remote_id,
                version: event.version,
                title: summary_of(&event.ical),
                text: event.ical,
            }
        }
    })
}

/// The address book (for a contact) or calendar (for an event) `id`.
fn collection(store: &Store, item: Item, id: i64) -> Result<Collection, Error> {
    Ok(match item {
        Item::Contact(_) => {
            let book = store.address_book(AddressBookId(id))?;
            Collection {
                account: book.account,
                id,
                name: book.display_name.unwrap_or(book.remote_id),
                read_only: book.read_only,
            }
        }
        Item::Event(_) => {
            let calendar = store.calendar(CalendarId(id))?;
            Collection {
                account: calendar.account,
                id,
                name: calendar.display_name.unwrap_or(calendar.remote_id),
                read_only: calendar.read_only,
            }
        }
    })
}

/// The item's queued save, if any, with its payload.
fn waiting_save(store: &Store, item: Item) -> Result<Option<(QueuedOperation, Payload)>, Error> {
    let Some(queued) = store.latest_operation_of(&item.target(), item.save_kind())? else {
        return Ok(None);
    };
    let payload = dav_queue::payload(&queued)?;
    Ok(Some((queued, payload)))
}

fn remove(store: &Store, item: Item) -> Result<(), Error> {
    match item {
        Item::Contact(id) => store.remove_contact(id)?,
        Item::Event(id) => store.remove_event(id)?,
    }
    Ok(())
}

/// Where a new stored item goes and what it is based on.
struct Placement<'text> {
    collection: i64,
    remote_id: String,
    version: String,
    text: &'text str,
}

/// Stores a new item of the kind of `kind`.
fn insert(store: &Store, kind: Item, placement: Placement<'_>) -> Result<Item, Error> {
    let readers = Readers {
        window: ical::window_around(crate::calendar::now()),
    };
    let text = placement.text.to_owned();
    Ok(match kind {
        Item::Contact(_) => Item::Contact(store.insert_contact(
            AddressBookId(placement.collection),
            &readers.contact(placement.remote_id, placement.version, text),
        )?),
        Item::Event(_) => Item::Event(store.insert_event(
            CalendarId(placement.collection),
            &readers.event(placement.remote_id, placement.version, text),
        )?),
    })
}

/// A new item made here, not on the server yet.
fn insert_copy(store: &Store, kind: Item, collection: i64, text: &str) -> Result<Item, Error> {
    let placement = Placement {
        collection,
        remote_id: dav_queue::pending_id(store)?,
        version: String::new(),
        text,
    };
    insert(store, kind, placement)
}

/// What the replay does with a deletion that may wait for a moved item's copy.
#[derive(Debug)]
pub(crate) enum Gate {
    /// Send it (with its payload as stored now).
    Send(Box<Payload>),
    /// The copy is not on the server yet.
    Wait,
    /// Nothing to send: it is gone, or the copy was never made and the original stays.
    Dropped,
}

/// Decides about the queued deletion `operation` of `item` (see [`Gate`]), in one transaction.
pub(crate) fn gate(store: &Store, operation: i64, item: Item) -> Result<Gate, Error> {
    store.atomically(|store| {
        let Some(queued) = store.operation(operation)? else {
            return Ok(Gate::Dropped);
        };
        let payload = dav_queue::payload(&queued)?;
        let Some(copy) = payload.waits_for else {
            return Ok(Gate::Send(Box::new(payload)));
        };
        if store.operation(copy)?.is_some() {
            return Ok(Gate::Wait);
        }
        // The copy is gone without reaching the server: the original stays there, and the
        // next sync, which lists its collection in full, brings it back here.
        store.remove_operation(queued.id)?;
        dav_queue::forget_version(store, Change::Delete(item), &payload)?;
        Ok(Gate::Dropped)
    })
}

/// The queued save `save` is done (or the user deleted its item): if it is the save of a moved
/// item's copy, the original's deletion may go. Call inside a transaction.
pub(crate) fn release(store: &Store, save: i64) -> Result<(), Error> {
    let Some(queued) = store.operation(save)? else {
        return Ok(());
    };
    let mut payload = dav_queue::payload(&queued)?;
    let Some(deletion) = payload.releases.take() else {
        return Ok(());
    };
    store.replace_operation(queued.id, &queued.kind, &dav_queue::json(&payload)?)?;
    if let Some(held) = store.operation(deletion)? {
        let mut waiting = dav_queue::payload(&held)?;
        waiting.waits_for = None;
        store.replace_operation(held.id, &held.kind, &dav_queue::json(&waiting)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::config::{DavAccountConfig, DavCollections};
    use crate::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
    use crate::{Engine, EngineSettings, Error, PasswordSource};
    use hermod_core::AccountId;
    use hermod_core::contacts::{AddressBookId, ContactId};
    use std::sync::Arc;
    use std::time::Duration;

    struct Password;

    impl PasswordSource for Password {
        fn password(&self, _account: &AccountId) -> Result<String, Error> {
            Ok("secret".to_owned())
        }

        fn rejected(&self, _account: &AccountId, _password: &str) {}
    }

    fn id(name: &str) -> AccountId {
        AccountId::new(name).expect("account id")
    }

    fn account(name: &str, user: &str, server: &FakeDavServer) -> DavAccountConfig {
        DavAccountConfig {
            id: id(name),
            url: server.url(),
            username: user.to_owned(),
            contacts: true,
            calendars: false,
            insecure_plain_loopback: false,
            invitations_by: crate::InvitationsBy::default(),
            collections: DavCollections::default(),
        }
    }

    #[tokio::test]
    async fn the_target_saves_the_copy_while_the_source_is_paused() {
        let directory = tempfile::TempDir::new().expect("temp dir");
        let cloud = FakeDavServer::start("ada", "secret").await;
        let office = FakeDavServer::start("ben", "secret").await;
        cloud.put(
            "/remote.php/dav/addressbooks/users/ada/contacts/",
            "eve.vcf",
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:eve\r\nFN:Eve\r\nEND:VCARD\r\n",
        );
        let mail = FakeServer::new(QRESYNC);
        mail.set_dav_passwords(Arc::new(Password));
        let engine = Engine::open(
            directory.path(),
            Vec::new(),
            FakeConnector(mail),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_dav_accounts(vec![
            account("cloud", "ada", &cloud),
            account("office", "ben", &office),
        ])
        .expect("DAV accounts");
        engine.sync_dav(&id("cloud")).await.expect("sync");
        engine.sync_dav(&id("office")).await.expect("sync");
        let summaries = engine.dav_accounts().await.expect("accounts");
        let target = summaries
            .iter()
            .find(|summary| summary.id == "office")
            .map_or_else(
                || panic!("no office"),
                |summary| summary.address_books[0].id,
            );
        let eve = engine.contact_list().await.expect("list")[0].id;
        engine.paused_accounts().insert(id("cloud"));
        engine
            .move_contact(ContactId(eve), AddressBookId(target))
            .await
            .expect("move");
        let copy = "/remote.php/dav/addressbooks/users/ben/contacts/eve.vcf";
        for _ in 0..100 {
            if office.data(copy).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(office.data(copy).is_some(), "the target saved the copy");
    }
}
