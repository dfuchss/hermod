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
//! - A Local contact (see `local_contacts.rs`) moving to a DAV address book is copied there and
//!   stays, hidden, until the server has the copy: the copy's save names it
//!   (`local_original`), and [`release`] deletes it. If the copy never gets there, it shows
//!   again; moving the copy back to Local before that makes it the Local contact again.
//! - A contact moving to Local is made there at once (it is safe in the store) and only the
//!   original's deletion goes through the queue; it waits for nothing.

use crate::agenda::summary_of;
use crate::calendar_overrides::{Overrides, read_only_where};
use crate::dav_queue::{self, Change, Deleted, Item, PENDING, Payload, Readers, Rebuild};
use crate::error::Error;
use crate::ical;
use crate::local_contacts;
use hermod_core::AccountId;
use hermod_core::calendar::CalendarId;
use hermod_core::contacts::{AddressBookId, ContactId};
use hermod_store::{QueuedOperation, Store};

/// A stored item as a move needs it.
struct Original {
    collection: i64,
    remote_id: String,
    version: String,
    text: String,
    title: String,
    /// A contact: the server's text its waiting changes started from (its text without any).
    base: Option<String>,
}

/// An address book or a calendar (as the user set it up, see `calendar_overrides.rs`).
struct Collection {
    account: AccountId,
    id: i64,
    name: String,
    read_only: bool,
    /// The user made the calendar read-only in Hermod.
    read_only_here: bool,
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
/// transaction. `accounts` are the DAV accounts (and Local's, for contacts); `overrides` the
/// user's settings of their calendars (one made read-only in Hermod takes nothing and gives
/// nothing).
pub(crate) fn move_item(
    store: &Store,
    item: Item,
    to: i64,
    accounts: &[AccountId],
    overrides: &Overrides,
) -> Result<Moved, Error> {
    store.atomically(|store| {
        let mut original = original(store, item)?;
        let source = collection(store, item, original.collection, overrides)?;
        let target = collection(store, item, to, overrides)?;
        check(&source, &target, accounts)?;
        if local_contacts::is_local(&source.account) {
            return move_from_local(store, item, &original, &target, accounts);
        }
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
        if let Some((operation, payload)) = &waiting {
            original.base.clone_from(&payload.base);
            store.remove_operation(operation.id)?;
        }
        remove(store, item)?;
        if original.remote_id.starts_with(PENDING) {
            let waiting = waiting.map_or_default(|(_, payload)| payload);
            return move_new(store, item, &original, &target, &waiting);
        }
        if local_contacts::is_local(&target.account) {
            return move_to_local(store, item, &original, &target, &source.account);
        }
        move_stored(store, item, &original, &target, &source.account)
    })
}

/// A Local contact moves to a DAV address book: the copy's save there names it, so it is
/// hidden until the server has the copy and then deleted ([`release`]).
fn move_from_local(
    store: &Store,
    item: Item,
    original: &Original,
    target: &Collection,
    accounts: &[AccountId],
) -> Result<Moved, Error> {
    let Item::Contact(contact) = item else {
        return Err(Error::DavChange(
            "only contacts are kept in Local".to_owned(),
        ));
    };
    if local_contacts::moving(store, accounts)?.contains(&contact.0) {
        return Err(Error::DavChange("It is moving already.".to_owned()));
    }
    let copy = insert_copy(store, item, target.id, &original.text)?;
    let save = Payload {
        local_original: Some(contact.0),
        ..titled(original)
    };
    dav_queue::queue_creation(store, &target.account, copy, &save)?;
    Ok(Moved {
        copy,
        target: target.account.clone(),
        source: None,
    })
}

/// A contact the server has moves to Local: made there at once, and its deletion on the server
/// waits for nothing.
fn move_to_local(
    store: &Store,
    item: Item,
    original: &Original,
    target: &Collection,
    source: &AccountId,
) -> Result<Moved, Error> {
    let copy = Item::Contact(local_contacts::insert(
        store,
        AddressBookId(target.id),
        original.text.clone(),
    )?);
    let deletion = Payload {
        deleted: Some(Deleted {
            collection: original.collection,
            id: original.remote_id.clone(),
            version: original.version.clone(),
            marked: None,
        }),
        moved_to_local: true,
        ..titled(original)
    };
    dav_queue::queue_deletion(store, source, item, &deletion)?;
    Ok(Moved {
        copy,
        target: target.account.clone(),
        source: Some(source.clone()),
    })
}

/// The copy of a Local contact moves before the server has it: back to Local it becomes that
/// contact again (changed to the copy's text); elsewhere the new copy's save names it instead.
fn move_local_copy(
    store: &Store,
    item: Item,
    original: &Original,
    target: &Collection,
    local: i64,
) -> Result<Moved, Error> {
    if !local_contacts::is_local(&target.account) {
        let copy = insert_copy(store, item, target.id, &original.text)?;
        let save = Payload {
            local_original: Some(local),
            ..titled(original)
        };
        dav_queue::queue_creation(store, &target.account, copy, &save)?;
        return Ok(Moved {
            copy,
            target: target.account.clone(),
            source: None,
        });
    }
    let home = ContactId(local);
    let copy = match store.contact(home) {
        Ok(stored) if stored.address_book.0 == target.id => {
            local_contacts::replace(store, home, original.text.clone())?;
            Item::Contact(home)
        }
        _ => Item::Contact(local_contacts::insert(
            store,
            AddressBookId(target.id),
            original.text.clone(),
        )?),
    };
    Ok(Moved {
        copy,
        target: target.account.clone(),
        source: None,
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
            "“{}” is read-only {}, so nothing can move out of it.",
            source.name,
            read_only_where(source.read_only_here)
        )));
    }
    if target.read_only {
        return Err(Error::DavChange(format!(
            "“{}” is read-only {}, so nothing can move into it.",
            target.name,
            read_only_where(target.read_only_here)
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
            marked: None,
        }),
        base: original.base.clone(),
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
/// item (`waiting`, its save, names the original's waiting deletion), that deletion now waits
/// for the new copy, goes at once if the item moves to Local, or is dropped if the item goes
/// back to where the original is. The copy of a Local contact: see [`move_local_copy`].
fn move_new(
    store: &Store,
    item: Item,
    original: &Original,
    target: &Collection,
    waiting: &Payload,
) -> Result<Moved, Error> {
    if let Some(local) = waiting.local_original {
        return move_local_copy(store, item, original, target, local);
    }
    let held = match waiting.releases {
        Some(id) => store.operation(id)?,
        None => None,
    };
    let Some(held) = held else {
        return Ok(Moved {
            copy: place_new(store, item, original, target)?,
            target: target.account.clone(),
            source: None,
        });
    };
    let to_local = local_contacts::is_local(&target.account);
    let mut deletion = dav_queue::payload(&held)?;
    let Some(deleted) = deletion.deleted.clone() else {
        return Err(Error::DavChange("the deletion names no item".to_owned()));
    };
    if deleted.collection == target.id {
        store.remove_operation(held.id)?;
        return move_back(store, item, original, target, (deleted, deletion.base));
    }
    let source = store_account(store, item, deleted.collection)?;
    if to_local {
        // Safe in the store: the original's deletion need not wait any more.
        let copy = Item::Contact(local_contacts::insert(
            store,
            AddressBookId(target.id),
            original.text.clone(),
        )?);
        deletion.waits_for = None;
        deletion.moved_to_local = true;
        store.replace_operation(held.id, &held.kind, &dav_queue::json(&deletion)?)?;
        return Ok(Moved {
            copy,
            target: target.account.clone(),
            source: Some(source),
        });
    }
    let copy = insert_copy(store, item, target.id, &original.text)?;
    let save = Payload {
        releases: Some(held.id),
        ..titled(original)
    };
    let save = dav_queue::queue_creation(store, &target.account, copy, &save)?;
    deletion.waits_for = Some(save);
    store.replace_operation(held.id, &held.kind, &dav_queue::json(&deletion)?)?;
    Ok(Moved {
        copy,
        target: target.account.clone(),
        source: Some(source),
    })
}

/// A new item in the target: in Local at once, else made here and saved through the target's
/// queue.
fn place_new(
    store: &Store,
    item: Item,
    original: &Original,
    target: &Collection,
) -> Result<Item, Error> {
    if local_contacts::is_local(&target.account) {
        return Ok(Item::Contact(local_contacts::insert(
            store,
            AddressBookId(target.id),
            original.text.clone(),
        )?));
    }
    let copy = insert_copy(store, item, target.id, &original.text)?;
    dav_queue::queue_creation(store, &target.account, copy, &titled(original))?;
    Ok(copy)
}

/// The copy goes back to the original's place before the move reached the server: it becomes
/// the original again, changed to the copy's text (from the original's `base`, so that keeping
/// it in a conflict still keeps the server's other changes).
fn move_back(
    store: &Store,
    item: Item,
    original: &Original,
    target: &Collection,
    (deleted, base): (Deleted, Option<String>),
) -> Result<Moved, Error> {
    let placement = Placement {
        collection: target.id,
        remote_id: deleted.id,
        version: deleted.version,
        text: &original.text,
    };
    let restored = insert(store, item, placement)?;
    dav_queue::queue_save(
        store,
        &target.account,
        restored,
        &original.title,
        base.as_deref(),
    )?;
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
                base: Some(contact.vcard.clone()),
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
                base: None,
                text: event.ical,
            }
        }
    })
}

/// The address book (for a contact) or calendar (for an event) `id`; a calendar with the
/// user's settings of it.
fn collection(
    store: &Store,
    item: Item,
    id: i64,
    overrides: &Overrides,
) -> Result<Collection, Error> {
    Ok(match item {
        Item::Contact(_) => {
            let book = store.address_book(AddressBookId(id))?;
            Collection {
                account: book.account,
                id,
                name: book.display_name.unwrap_or(book.remote_id),
                read_only: book.read_only,
                read_only_here: false,
            }
        }
        Item::Event(_) => {
            let calendar = overrides.apply(store.calendar(CalendarId(id))?);
            Collection {
                read_only_here: overrides.read_only_here(&calendar),
                account: calendar.account,
                id,
                name: calendar.display_name.unwrap_or(calendar.remote_id),
                read_only: calendar.read_only,
            }
        }
    })
}

/// The account of the address book (for a contact) or calendar (for an event) `id`.
fn store_account(store: &Store, item: Item, id: i64) -> Result<AccountId, Error> {
    Ok(match item {
        Item::Contact(_) => store.address_book(AddressBookId(id))?.account,
        Item::Event(_) => store.calendar(CalendarId(id))?.account,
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
        window: ical::window_around(hermod_protocol::unix_now()),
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
/// item's copy, the original's deletion may go, and a Local original is deleted. Call inside a
/// transaction.
pub(crate) fn release(store: &Store, save: i64) -> Result<(), Error> {
    let Some(queued) = store.operation(save)? else {
        return Ok(());
    };
    let mut payload = dav_queue::payload(&queued)?;
    let deletion = payload.releases.take();
    let local = payload.local_original.take();
    if deletion.is_none() && local.is_none() {
        return Ok(());
    }
    store.replace_operation(queued.id, &queued.kind, &dav_queue::json(&payload)?)?;
    if let Some(held) = deletion
        .map(|id| store.operation(id))
        .transpose()?
        .flatten()
    {
        let mut waiting = dav_queue::payload(&held)?;
        waiting.waits_for = None;
        store.replace_operation(held.id, &held.kind, &dav_queue::json(&waiting)?)?;
    }
    if let Some(local) = local {
        local_contacts::remove_original(store, ContactId(local))?;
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
