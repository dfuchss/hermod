//! Changes to contacts and events wait in the op queue of their DAV account, so they work
//! offline: a change is applied to the store at once (the contacts list and the agenda show
//! it) and queued; the account's DAV actor replays the queue before each sync and when asked,
//! guarded by the stored version. Ids and versions stay the backend's opaque strings.
//!
//! - A save names the stored item (`contact:<id>`, `event:<id>`); the replay sends the item's
//!   current text, based on the version stored with it. An item made here has a remote id
//!   starting with [`PENDING`] until the server created it. Several saves of an item before the
//!   replay are one queued change.
//! - A deletion removes the item here and keeps its collection, remote id and version in the
//!   queued change.
//! - A change the server does not take is parked for the user with the server's copy (a
//!   conflict: changed or deleted there) or its reason (refused). Nothing is overwritten
//!   without the user's choice ([`ConflictChoice`]): keeping theirs takes the server's copy,
//!   keeping mine sends the change again based on the server's current version.
//! - While a change of an item waits, a sync leaves the item alone (it neither fetches nor
//!   removes it), so the user's change is never lost to a sync.

use crate::error::Error;
use crate::ical;
use crate::operations::OutboxEnvelope;
use crate::organizer::InvitationMail;
use crate::vcard;
use calcard::Entry;
use calcard::icalendar::{
    ICalendar, ICalendarComponentType, ICalendarEntry, ICalendarParameterName, ICalendarProperty,
    ICalendarValue,
};
use calcard::vcard::{VCardEntry, VCardParameterName, VCardProperty, VCardValue};
use hermod_core::AccountId;
use hermod_core::calendar::{CalendarId, EventId};
use hermod_core::collections::{BackendError, CollectionBackend, ItemVersion, RemoteItem};
use hermod_core::contacts::{AddressBookId, ContactId};
use hermod_protocol::{ConflictChoice, DavConflict, DavItemKind, DavProblem};
use hermod_store::{NewContact, NewEvent, NewOperation, NewOutgoing, QueuedOperation, Store};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The remote id of an item made here that the server has not created yet.
pub(crate) const PENDING: &str = "pending:";

const CONTACT_SAVE: &str = "contact-save";
const CONTACT_DELETE: &str = "contact-delete";
const EVENT_SAVE: &str = "event-save";
const EVENT_DELETE: &str = "event-delete";

/// A stored contact or event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Item {
    Contact(ContactId),
    Event(EventId),
}

impl Item {
    pub(crate) fn target(self) -> String {
        match self {
            Self::Contact(id) => format!("contact:{}", id.0),
            Self::Event(id) => format!("event:{}", id.0),
        }
    }

    pub(crate) fn save_kind(self) -> &'static str {
        match self {
            Self::Contact(_) => CONTACT_SAVE,
            Self::Event(_) => EVENT_SAVE,
        }
    }

    fn delete_kind(self) -> &'static str {
        match self {
            Self::Contact(_) => CONTACT_DELETE,
            Self::Event(_) => EVENT_DELETE,
        }
    }

    fn kind(self) -> DavItemKind {
        match self {
            Self::Contact(_) => DavItemKind::Contact,
            Self::Event(_) => DavItemKind::Event,
        }
    }
}

/// What a queued change is, read back from the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Save(Item),
    Delete(Item),
}

impl Change {
    fn of(operation: &QueuedOperation) -> Option<Self> {
        let (kind, id) = operation.target.as_deref()?.split_once(':')?;
        let id: i64 = id.parse().ok()?;
        let item = match kind {
            "contact" => Item::Contact(ContactId(id)),
            "event" => Item::Event(EventId(id)),
            _ => return None,
        };
        match operation.kind.as_str() {
            CONTACT_SAVE | EVENT_SAVE => Some(Self::Save(item)),
            CONTACT_DELETE | EVENT_DELETE => Some(Self::Delete(item)),
            _ => None,
        }
    }

    pub(crate) fn item(self) -> Item {
        match self {
            Self::Save(item) | Self::Delete(item) => item,
        }
    }
}

/// A queued change as JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Payload {
    /// What the user sees in the conflict list (the contact's name, the event's title).
    pub(crate) title: String,
    /// A deletion: where the item was on the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) deleted: Option<Deleted>,
    /// Why the change waits for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) problem: Option<Problem>,
    /// A save of a contact: the server's text the user's change started from, so that "keep
    /// mine" can keep the server's changes to fields the user did not edit. The deletion of a
    /// moved contact keeps it for a move back (see `dav_move.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) base: Option<String>,
    /// A deletion of a moved item: it waits until the copy is on the server, that is until
    /// this queued save of the copy is done (see `dav_move.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) waits_for: Option<i64>,
    /// The save of a moved item's copy: the queued deletion of the original that may go once
    /// the copy is on the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) releases: Option<i64>,
    /// The save of a Local contact's copy: the Local contact (store id), hidden while the copy
    /// waits and deleted once it is on the server (see `dav_move.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) local_original: Option<i64>,
    /// The deletion of an original moved to Local: the Local copy stays whatever the user
    /// chooses in a conflict about it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) moved_to_local: bool,
    /// A change of the user's own event with attendees: the mail that tells them (see
    /// `organizer.rs`), queued in the outbox in one durable step with the change's end once
    /// the server has exactly this change. A change dropped before (discarded, or the
    /// server's copy taken instead) takes its mail along: nobody hears of a change that never
    /// landed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) invitations: Option<Invitations>,
}

/// The iTIP mail waiting with a change of an event (see [`Payload::invitations`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Invitations {
    /// A save: the event as its attendees last heard of it (the server's copy before the
    /// first waiting change); None: they heard nothing of it (a new event). Later saves
    /// before the replay are compared with it, so they send one mail for all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) base: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) mail: Vec<InvitationMail>,
    /// The waiting change is one the attendees are told of (by `mail` or by the server).
    #[serde(default)]
    pub(crate) significant: bool,
}

/// A deleted item: its collection (store id) and the server's id and version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Deleted {
    pub(crate) collection: i64,
    pub(crate) id: String,
    pub(crate) version: String,
    /// A copy put over the item before it is deleted: the user's own event marked
    /// SCHEDULE-AGENT=CLIENT, so that a scheduling server sends no cancellation of its own
    /// besides Hermod's (servers decide that from the deleted copy, RFC 6638, 3.2.1.3); or an
    /// invitation its organizer cancelled, so that the server does not decline it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) marked: Option<String>,
}

/// Why a change waits for the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum Problem {
    /// The server's copy changed since (`theirs`), or is gone (None).
    Conflict { theirs: Option<Theirs> },
    /// The server refused the change.
    Refused { reason: String },
}

/// The server's copy of an item in a conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Theirs {
    pub(crate) version: String,
    pub(crate) data: String,
}

pub(crate) fn payload(operation: &QueuedOperation) -> Result<Payload, Error> {
    Ok(serde_json::from_str(&operation.payload)?)
}

pub(crate) fn json(payload: &Payload) -> Result<String, Error> {
    Ok(serde_json::to_string(payload)?)
}

/// Queues a save of the stored item (already changed in the store); a queued save of it takes
/// the new title (and keeps its base), and one the server refused is tried again. `base` is
/// the server's text the change started from (contacts). Call inside a transaction with the
/// change.
pub(crate) fn queue_save(
    store: &Store,
    account: &AccountId,
    item: Item,
    title: &str,
    base: Option<&str>,
) -> Result<(), Error> {
    let target = item.target();
    if let Some(queued) = store.latest_operation_of(&target, item.save_kind())? {
        let mut payload = payload(&queued)?;
        title.clone_into(&mut payload.title);
        if matches!(payload.problem, Some(Problem::Refused { .. })) {
            payload.problem = None;
        }
        store.replace_operation(queued.id, item.save_kind(), &json(&payload)?)?;
        return Ok(());
    }
    let payload = json(&Payload {
        title: title.to_owned(),
        base: base.map(str::to_owned),
        ..Payload::default()
    })?;
    enqueue(store, account, item.save_kind(), &target, &payload)
}

fn enqueue(
    store: &Store,
    account: &AccountId,
    kind: &str,
    target: &str,
    payload: &str,
) -> Result<(), Error> {
    enqueue_change(store, account, kind, target, payload).map(drop)
}

/// Appends a change to the account's queue; returns its id.
fn enqueue_change(
    store: &Store,
    account: &AccountId,
    kind: &str,
    target: &str,
    payload: &str,
) -> Result<i64, Error> {
    let batch = store.new_batch()?;
    let operation = NewOperation {
        kind,
        target: Some(target),
        payload,
        not_before: 0,
    };
    Ok(store.enqueue_operation(account, batch, &operation)?)
}

/// Queues the save of an item made here (its remote id is [`PENDING`]); returns its id.
pub(crate) fn queue_creation(
    store: &Store,
    account: &AccountId,
    item: Item,
    payload: &Payload,
) -> Result<i64, Error> {
    enqueue_change(
        store,
        account,
        item.save_kind(),
        &item.target(),
        &json(payload)?,
    )
}

/// Queues the deletion of an item already removed here; returns its id.
pub(crate) fn queue_deletion(
    store: &Store,
    account: &AccountId,
    item: Item,
    payload: &Payload,
) -> Result<i64, Error> {
    enqueue_change(
        store,
        account,
        item.delete_kind(),
        &item.target(),
        &json(payload)?,
    )
}

/// The stored item to delete: where it is, as the server knows it.
pub(crate) struct Deletion<'a> {
    pub(crate) account: &'a AccountId,
    pub(crate) item: Item,
    pub(crate) collection: i64,
    pub(crate) remote_id: &'a str,
    pub(crate) version: &'a str,
    pub(crate) title: &'a str,
    /// The cancellations of the user's own event with attendees, sent once the server deleted
    /// it.
    pub(crate) mail: Vec<InvitationMail>,
    /// See [`Deleted::marked`].
    pub(crate) marked: Option<String>,
}

/// Removes the item here and queues its deletion on the server (in one transaction): a queued
/// save of it is dropped, and an item the server never had needs no deletion there.
pub(crate) fn queue_delete(store: &Store, deletion: &Deletion<'_>) -> Result<(), Error> {
    store.atomically(|store| {
        let item = deletion.item;
        let target = item.target();
        if let Some(save) = store.latest_operation_of(&target, item.save_kind())? {
            // Deleting a moved item's copy deletes the original as well.
            crate::dav_move::release(store, save.id)?;
            store.remove_operation(save.id)?;
        }
        match item {
            Item::Contact(id) => store.remove_contact(id)?,
            Item::Event(id) => store.remove_event(id)?,
        }
        if deletion.remote_id.starts_with(PENDING) {
            return Ok(());
        }
        let payload = json(&Payload {
            title: deletion.title.to_owned(),
            deleted: Some(Deleted {
                collection: deletion.collection,
                id: deletion.remote_id.to_owned(),
                version: deletion.version.to_owned(),
                marked: deletion.marked.clone(),
            }),
            invitations: (!deletion.mail.is_empty()).then(|| Invitations {
                base: None,
                mail: deletion.mail.clone(),
                significant: true,
            }),
            ..Payload::default()
        })?;
        enqueue(
            store,
            deletion.account,
            item.delete_kind(),
            &target,
            &payload,
        )
    })
}

/// A fresh remote id for an item made here (unique: batch ids only grow).
pub(crate) fn pending_id(store: &Store) -> Result<String, Error> {
    Ok(format!("{PENDING}{}", store.new_batch()?.0))
}

/// Whether a change of the item waits (to be sent, or for the user).
pub(crate) fn is_pending(store: &Store, item: Item) -> Result<bool, Error> {
    let target = item.target();
    Ok(store
        .latest_operation_of(&target, item.save_kind())?
        .is_some()
        || store
            .latest_operation_of(&target, item.delete_kind())?
            .is_some())
}

/// The invitation mail waiting with the queued save of the item, if any.
pub(crate) fn waiting_invitations(store: &Store, item: Item) -> Result<Option<Invitations>, Error> {
    match store.latest_operation_of(&item.target(), item.save_kind())? {
        Some(queued) => Ok(payload(&queued)?.invitations),
        None => Ok(None),
    }
}

/// Puts `invitations` with the queued save of the item (replacing what waited there). Call
/// inside the transaction that queued the save.
pub(crate) fn set_invitations(
    store: &Store,
    item: Item,
    invitations: Option<Invitations>,
) -> Result<(), Error> {
    let queued = store
        .latest_operation_of(&item.target(), item.save_kind())?
        .ok_or_else(|| {
            Error::DavChange("the change to send the invitations with is gone".to_owned())
        })?;
    let mut payload = payload(&queued)?;
    payload.invitations = invitations;
    store.replace_operation(queued.id, &queued.kind, &json(&payload)?)?;
    Ok(())
}

/// Queues the invitation mail in the outbox (due at once, nothing to undo). Call inside a
/// durable transaction ([`Store::durably`]): the mail must not get lost once the change it
/// tells of is done.
fn queue_mail(store: &Store, mail: &[InvitationMail]) -> Result<(), Error> {
    for invitation in mail {
        let blob = store.write_durable_blob(invitation.mail.raw.as_bytes())?;
        let envelope = serde_json::to_string(&OutboxEnvelope {
            envelope_from: invitation.mail.envelope_from.clone(),
            recipients: invitation.mail.recipients.clone(),
            skip_sent_copy: false,
            original: None,
            draft: None,
        })?;
        let outgoing = NewOutgoing {
            batch: store.new_batch()?,
            blob: &blob,
            envelope: &envelope,
            not_before: 0,
        };
        store.add_outgoing(&invitation.account, &outgoing)?;
    }
    Ok(())
}

/// Ends a change the replay is done with: a deletion the server made (or that has nothing
/// left to delete) queues its cancellations in the same durable step.
pub(crate) fn finish_change(store: &Store, id: i64, change: Change) -> Result<(), Error> {
    let Some(current) = store.operation(id)? else {
        return Ok(());
    };
    let mail = match change {
        Change::Delete(_) => payload(&current)?
            .invitations
            .map_or_else(Vec::new, |invitations| invitations.mail),
        Change::Save(_) => Vec::new(),
    };
    if mail.is_empty() {
        return Ok(store.remove_operation(id)?);
    }
    store.durably(|store| {
        store.remove_operation(id)?;
        queue_mail(store, &mail)
    })
}

/// A collection whose items a sync brings up to date.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CollectionRef {
    Book(AddressBookId),
    Calendar(CalendarId),
}

/// The remote ids of the collection's items whose changes wait: a sync must leave them alone.
pub(crate) fn dirty_remote_ids(
    store: &Store,
    account: &AccountId,
    collection: CollectionRef,
) -> Result<HashSet<String>, Error> {
    let mut dirty = HashSet::new();
    for operation in store.account_operations(account)? {
        let Some(change) = Change::of(&operation) else {
            continue;
        };
        match (change, collection) {
            (
                Change::Delete(_),
                CollectionRef::Book(AddressBookId(id)) | CollectionRef::Calendar(CalendarId(id)),
            ) => {
                if let Some(deleted) = payload(&operation)?
                    .deleted
                    .filter(|deleted| deleted.collection == id)
                {
                    dirty.insert(deleted.id);
                }
            }
            (Change::Save(Item::Contact(contact)), CollectionRef::Book(book)) => {
                if let Ok(stored) = store.contact(contact)
                    && stored.address_book == book
                {
                    dirty.insert(stored.remote_id);
                }
            }
            (Change::Save(Item::Event(event)), CollectionRef::Calendar(calendar)) => {
                if let Ok(stored) = store.event(event)
                    && stored.calendar == calendar
                {
                    dirty.insert(stored.remote_id);
                }
            }
            _ => {}
        }
    }
    Ok(dirty)
}

/// The address books and calendars (store ids) with waiting changes of their items: a sync
/// keeps them even when the server no longer lists them, until the user has seen what became
/// of the changes (the replay parks them, as the server has no such item any more).
pub(crate) fn collections_with_changes(
    store: &Store,
    account: &AccountId,
) -> Result<(HashSet<AddressBookId>, HashSet<CalendarId>), Error> {
    let (mut books, mut calendars) = (HashSet::new(), HashSet::new());
    for (_, change, payload) in queued(store, account)? {
        match change {
            Change::Save(Item::Contact(id)) => {
                if let Ok(contact) = store.contact(id) {
                    books.insert(contact.address_book);
                }
            }
            Change::Save(Item::Event(id)) => {
                if let Ok(event) = store.event(id) {
                    calendars.insert(event.calendar);
                }
            }
            Change::Delete(item) => {
                if let Some(deleted) = payload.deleted {
                    match item {
                        Item::Contact(_) => books.insert(AddressBookId(deleted.collection)),
                        Item::Event(_) => calendars.insert(CalendarId(deleted.collection)),
                    };
                }
            }
        }
    }
    Ok((books, calendars))
}

/// A stored item to send, as the replay needs it.
#[derive(Debug, Clone)]
pub(crate) struct Sending {
    pub(crate) account: AccountId,
    /// The collection: its remote id, and its id in the store.
    pub(crate) collection: String,
    pub(crate) collection_id: i64,
    pub(crate) read_only: bool,
    pub(crate) remote_id: String,
    pub(crate) version: String,
    pub(crate) data: String,
    /// The name of a new item (its UID).
    pub(crate) name: String,
}

/// What the server made of a change.
#[derive(Debug)]
pub(crate) enum Pushed {
    Saved(RemoteItem),
    Deleted,
    Problem(Problem),
    /// The server failed on this change (e.g. 500), and why: it waits for the next replay.
    Failed(String),
}

/// Sends a save; a failure the user must settle comes back as a [`Pushed::Problem`], one of
/// this change only as [`Pushed::Failed`], and one that ends the replay (offline, a refused
/// password) as an error.
pub(crate) async fn push_save<B: CollectionBackend>(
    backend: &mut B,
    sending: &Sending,
) -> Result<Pushed, Error> {
    of_this_change(send_save(backend, sending).await)
}

/// A failure of the server on the requests of one change says nothing about the others.
fn of_this_change(result: Result<Pushed, Error>) -> Result<Pushed, Error> {
    match result {
        Err(Error::Backend(BackendError::Failed(reason))) => Ok(Pushed::Failed(reason)),
        other => other,
    }
}

async fn send_save<B: CollectionBackend>(
    backend: &mut B,
    sending: &Sending,
) -> Result<Pushed, Error> {
    if sending.read_only {
        return Ok(Pushed::Problem(Problem::Refused {
            reason: "it is read-only on the server".to_owned(),
        }));
    }
    let creating = sending.remote_id.starts_with(PENDING);
    let result = if creating {
        backend
            .create(&sending.collection, &sending.name, &sending.data)
            .await
    } else {
        let item = ItemVersion {
            id: sending.remote_id.clone(),
            version: sending.version.clone(),
        };
        backend
            .update(&sending.collection, &item, &sending.data)
            .await
    };
    match result {
        Ok(saved) => Ok(Pushed::Saved(saved)),
        Err(BackendError::Conflict) if creating => match already_created(backend, sending).await? {
            Some(saved) => Ok(Pushed::Saved(saved)),
            None => Ok(Pushed::Problem(Problem::Refused {
                reason: "the server has another item with the same UID".to_owned(),
            })),
        },
        Err(BackendError::Conflict) => {
            let theirs = their_copy(backend, &sending.collection, &sending.remote_id).await?;
            // An earlier try reached the server and only its answer was lost (a crash, a
            // timeout): the server's copy is what was sent, so the change is done.
            if let Some(theirs) = theirs
                .as_ref()
                .filter(|theirs| same_content(&theirs.data, &sending.data))
            {
                return Ok(Pushed::Saved(RemoteItem {
                    id: sending.remote_id.clone(),
                    version: theirs.version.clone(),
                    data: theirs.data.clone(),
                }));
            }
            Ok(Pushed::Problem(Problem::Conflict { theirs }))
        }
        Err(BackendError::NotFound) if !creating => {
            Ok(Pushed::Problem(Problem::Conflict { theirs: None }))
        }
        Err(error) => settle(error),
    }
}

/// A creation the server refused as existing already: if the item there is exactly what was
/// sent, an earlier try reached the server and only its answer was lost (a crash, a timeout),
/// so the creation is done. Anything else is another item with the same UID.
async fn already_created<B: CollectionBackend>(
    backend: &mut B,
    sending: &Sending,
) -> Result<Option<RemoteItem>, Error> {
    let Some(id) = backend.created_id(&sending.collection, &sending.name) else {
        return Ok(None);
    };
    match backend
        .fetch(&sending.collection, std::slice::from_ref(&id))
        .await
    {
        Ok(found) => Ok(found
            .into_iter()
            .find(|item| item.id == id && same_content(&item.data, &sending.data))),
        // Offline or the like ends the replay: the change is tried again later. A definite
        // answer (no such item, refused) counts as not created, so the user sees the refusal.
        Err(error) => settle(error).map(|_| None),
    }
}

/// Properties a server may write into an item it stores (time stamps, its product id): they do
/// not tell whether it has what was sent.
const STAMPED: [&str; 5] = ["DTSTAMP", "LAST-MODIFIED", "CREATED", "PRODID", "REV"];

/// The parameter a scheduling server adds to the attendees of an event it delivered.
const SCHEDULE_STATUS: &str = "SCHEDULE-STATUS";

/// Whether two iCalendar or vCard texts say the same, as a server may store what was sent:
/// read by calcard, so line endings, folding, escapes and the case of names do not count, nor
/// do the order of properties, parameters and components, the [`STAMPED`] and `X-` properties
/// (of a vCard: those not in a group) and the [`SCHEDULE_STATUS`] parameter. Text that calcard
/// cannot read as either is the same only if it is exactly equal.
pub(crate) fn same_content(left: &str, right: &str) -> bool {
    match (content(left), content(right)) {
        (Some(Content::Calendar(mine)), Some(Content::Calendar(theirs))) => mine == theirs,
        (Some(Content::Card(mine)), Some(Content::Card(theirs))) => same_entries(&mine, &theirs),
        _ => left == right,
    }
}

/// An item's content as [`same_content`] compares it.
enum Content {
    Calendar(Component),
    Card(Vec<VCardEntry>),
}

/// An iCalendar component as [`same_content`] compares it: its kept properties and its inner
/// components, each sorted.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Component {
    kind: ICalendarComponentType,
    entries: Vec<ICalendarEntry>,
    inner: Vec<Component>,
}

/// How deep components may nest in an item [`same_content`] reads: a calendar needs three
/// (VCALENDAR, VEVENT, VALARM); deeper text from a server is compared as text, not followed
/// down until the stack runs out.
const MAX_DEPTH: usize = 8;

/// The text read as an iCalendar or vCard object; None for what calcard cannot read.
fn content(text: &str) -> Option<Content> {
    match calcard::Parser::new(text).entry() {
        Entry::ICalendar(calendar) => component(&calendar, 0, 0).map(Content::Calendar),
        Entry::VCard(card) => Some(Content::Card(
            card.entries.iter().filter_map(card_entry).collect(),
        )),
        _ => None,
    }
}

/// The component at `index` of the calendar, `depth` deep, with its inner ones, normalised;
/// None if it nests deeper than [`MAX_DEPTH`].
fn component(calendar: &ICalendar, index: u32, depth: usize) -> Option<Component> {
    if depth >= MAX_DEPTH {
        return None;
    }
    let node = calendar.components.get(usize::try_from(index).ok()?)?;
    let mut kind = node.component_type.clone();
    if let ICalendarComponentType::Other(name) = &mut kind {
        name.make_ascii_uppercase();
    }
    let mut entries: Vec<ICalendarEntry> = node.entries.iter().filter_map(calendar_entry).collect();
    entries.sort();
    let mut inner: Vec<Component> = node
        .component_ids
        .iter()
        .map(|id| component(calendar, *id, depth + 1))
        .collect::<Option<_>>()?;
    inner.sort();
    Some(Component {
        kind,
        entries,
        inner,
    })
}

/// An iCalendar property with its names in upper case, its parameters sorted, without the
/// [`SCHEDULE_STATUS`] and its text without trailing white space; None for one [`left_out`].
fn calendar_entry(entry: &ICalendarEntry) -> Option<ICalendarEntry> {
    if left_out(entry.name.as_str()) {
        return None;
    }
    let mut entry = entry.clone();
    if let ICalendarProperty::Other(name) = &mut entry.name {
        name.make_ascii_uppercase();
    }
    entry.params.retain(|parameter| {
        !parameter
            .name
            .as_str()
            .eq_ignore_ascii_case(SCHEDULE_STATUS)
    });
    for parameter in &mut entry.params {
        if let ICalendarParameterName::Other(name) = &mut parameter.name {
            name.make_ascii_uppercase();
        }
    }
    entry.params.sort();
    for value in &mut entry.values {
        if let ICalendarValue::Text(text) = value {
            trim_end(text);
        }
    }
    Some(entry)
}

/// A vCard property with its group and names in upper case, its parameters sorted, without the
/// [`SCHEDULE_STATUS`] and its text without trailing white space; None for one [`left_out`]
/// that is in no group.
fn card_entry(entry: &VCardEntry) -> Option<VCardEntry> {
    if entry.group.is_none() && left_out(entry.name.as_str()) {
        return None;
    }
    let mut entry = entry.clone();
    if let Some(group) = &mut entry.group {
        group.make_ascii_uppercase();
    }
    if let VCardProperty::Other(name) = &mut entry.name {
        name.make_ascii_uppercase();
    }
    entry.params.retain(|parameter| {
        !parameter
            .name
            .as_str()
            .eq_ignore_ascii_case(SCHEDULE_STATUS)
    });
    for parameter in &mut entry.params {
        if let VCardParameterName::Other(name) = &mut parameter.name {
            name.make_ascii_uppercase();
        }
    }
    entry.params.sort();
    for value in &mut entry.values {
        match value {
            VCardValue::Text(text) => trim_end(text),
            VCardValue::Component(parts) => parts.iter_mut().for_each(trim_end),
            _ => {}
        }
    }
    Some(entry)
}

/// Drops the white space at the end of a value, which a server may trim from what it stores.
fn trim_end(text: &mut String) {
    text.truncate(text.trim_end().len());
}

/// Whether [`same_content`] leaves out a property of this name: the [`STAMPED`] and `X-` ones.
fn left_out(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.starts_with("X-") || STAMPED.contains(&name.as_str())
}

/// Whether two lists of vCard properties hold the same ones, in any order (calcard's vCard
/// values cannot be sorted).
fn same_entries(left: &[VCardEntry], right: &[VCardEntry]) -> bool {
    let mut unmatched: Vec<&VCardEntry> = right.iter().collect();
    left.len() == right.len()
        && left.iter().all(|entry| {
            unmatched
                .iter()
                .position(|other| *other == entry)
                .map(|index| unmatched.swap_remove(index))
                .is_some()
        })
}

/// Sends a deletion (failures as for [`push_save`]); gone already counts as done.
pub(crate) async fn push_delete<B: CollectionBackend>(
    backend: &mut B,
    collection: &str,
    deleted: &Deleted,
) -> Result<Pushed, Error> {
    of_this_change(send_delete(backend, collection, deleted).await)
}

async fn send_delete<B: CollectionBackend>(
    backend: &mut B,
    collection: &str,
    deleted: &Deleted,
) -> Result<Pushed, Error> {
    let mut item = ItemVersion {
        id: deleted.id.clone(),
        version: deleted.version.clone(),
    };
    if let Some(marked) = &deleted.marked {
        match backend.update(collection, &item, marked).await {
            Ok(saved) => item.version = saved.version,
            Err(BackendError::NotFound) => return Ok(Pushed::Deleted),
            Err(BackendError::Conflict) => match their_copy(backend, collection, &deleted.id)
                .await?
            {
                None => return Ok(Pushed::Deleted),
                // The marked copy went before, and the deletion after it did not: it goes now.
                Some(theirs) if same_content(&theirs.data, marked) => item.version = theirs.version,
                theirs => return Ok(Pushed::Problem(Problem::Conflict { theirs })),
            },
            Err(error) => return settle(error),
        }
    }
    match backend.delete(collection, &item).await {
        Ok(()) | Err(BackendError::NotFound) => Ok(Pushed::Deleted),
        Err(BackendError::Conflict) => match their_copy(backend, collection, &deleted.id).await? {
            None => Ok(Pushed::Deleted),
            theirs => Ok(Pushed::Problem(Problem::Conflict { theirs })),
        },
        Err(error) => settle(error),
    }
}

async fn their_copy<B: CollectionBackend>(
    backend: &mut B,
    collection: &str,
    id: &str,
) -> Result<Option<Theirs>, Error> {
    Ok(backend
        .fetch(collection, &[id.to_owned()])
        .await?
        .into_iter()
        .find(|item| item.id == id)
        .map(|item| Theirs {
            version: item.version,
            data: item.data,
        }))
}

/// A refusal of this one change parks it; anything else (offline, a refused login, a failure
/// of the server) is an error, and the change is tried again later.
fn settle(error: BackendError) -> Result<Pushed, Error> {
    match error {
        BackendError::Server(_)
        | BackendError::NotFound
        | BackendError::Configuration(_)
        | BackendError::Redirected { .. } => Ok(Pushed::Problem(Problem::Refused {
            reason: error.to_string(),
        })),
        other => Err(other.into()),
    }
}

/// Parks the change for the user with `problem`, keeping its payload as stored now (the
/// replay's copy may be older: a moved item's deletion released meanwhile, a deletion that
/// follows a save made meanwhile); nothing if the change is gone. Read and written on the
/// store's one writer thread, so nothing changes it in between.
pub(crate) fn park(
    store: &Store,
    operation: &QueuedOperation,
    problem: Problem,
) -> Result<(), Error> {
    let Some(current) = store.operation(operation.id)? else {
        return Ok(());
    };
    let mut payload = payload(&current)?;
    payload.problem = Some(problem);
    store.replace_operation(current.id, &current.kind, &json(&payload)?)?;
    Ok(())
}

/// Parks every waiting change of the account for the user, because the account now points at
/// `url`, which nothing shows to serve the collections the changes were made for.
pub(crate) fn park_all(store: &Store, account: &AccountId, url: &str) -> Result<Vec<i64>, Error> {
    let mut parked = Vec::new();
    for (operation, _, payload) in queued(store, account)? {
        if payload.problem.is_none() {
            parked.push(operation.id);
            park(
                store,
                &operation,
                Problem::Refused {
                    reason: format!(
                        "the account moved to {url}; keep this change to send it there, or \
                         take the server's version"
                    ),
                },
            )?;
        }
    }
    Ok(parked)
}

/// Makes the changes `operations` (parked by [`park_all`]) wait to be sent again.
pub(crate) fn unpark(store: &Store, account: &AccountId, operations: &[i64]) -> Result<(), Error> {
    for (operation, _, mut payload) in queued(store, account)? {
        if operations.contains(&operation.id) {
            payload.problem = None;
            store.replace_operation(operation.id, &operation.kind, &json(&payload)?)?;
        }
    }
    Ok(())
}

/// The waiting changes of the account in order, with their payloads.
pub(crate) fn queued(
    store: &Store,
    account: &AccountId,
) -> Result<Vec<(QueuedOperation, Change, Payload)>, Error> {
    let mut changes = Vec::new();
    for operation in store.account_operations(account)? {
        if let Some(change) = Change::of(&operation) {
            let payload = payload(&operation)?;
            changes.push((operation, change, payload));
        }
    }
    Ok(changes)
}

/// The parked changes of the account, for the user.
pub(crate) fn conflicts(store: &Store, account: &AccountId) -> Result<Vec<DavConflict>, Error> {
    Ok(queued(store, account)?
        .into_iter()
        .filter_map(|(operation, change, payload)| {
            let problem = match payload.problem? {
                Problem::Conflict { theirs: Some(_) } => DavProblem::ChangedThere,
                Problem::Conflict { theirs: None } => DavProblem::DeletedThere,
                Problem::Refused { reason } => DavProblem::Refused(reason),
            };
            let item = change.item();
            Some(DavConflict {
                id: operation.id,
                account: account.to_string(),
                kind: item.kind(),
                item: match (change, item) {
                    (Change::Delete(_), _) => None,
                    (Change::Save(_), Item::Contact(id)) => Some(id.0),
                    (Change::Save(_), Item::Event(id)) => Some(id.0),
                },
                title: payload.title,
                deletion: matches!(change, Change::Delete(_)),
                keeps_their_changes: matches!(change, Change::Save(Item::Contact(_)))
                    && payload.base.is_some(),
                moved_to_local: payload.moved_to_local,
                problem,
            })
        })
        .collect())
}

/// What settling a conflict needs from the caller: the item rebuilt from the server's text.
pub(crate) trait Rebuild {
    fn contact(&self, remote_id: String, version: String, data: String) -> NewContact;
    fn event(&self, remote_id: String, version: String, data: String) -> NewEvent;
}

/// Builds stored items with the engine's readers (vCard fields, expanded occurrences).
pub(crate) struct Readers {
    pub(crate) window: (i64, i64),
}

impl Rebuild for Readers {
    fn contact(&self, remote_id: String, version: String, data: String) -> NewContact {
        NewContact {
            fields: vcard::fields(&data).unwrap_or_default(),
            remote_id,
            version,
            vcard: data,
        }
    }

    fn event(&self, remote_id: String, version: String, data: String) -> NewEvent {
        let read = ical::read(&data, self.window);
        NewEvent {
            remote_id,
            version,
            uid: read.uid,
            window: self.window,
            occurrences: read.occurrences,
            ical: data,
        }
    }
}

/// The user's event whose parked save `id` carries mail to its attendees, if it is one.
pub(crate) fn mailing_event(store: &Store, id: i64) -> Result<Option<EventId>, Error> {
    let Some(operation) = store.operation(id)? else {
        return Ok(None);
    };
    let Some(Change::Save(Item::Event(event))) = Change::of(&operation) else {
        return Ok(None);
    };
    let mails = payload(&operation)?
        .invitations
        .is_some_and(|invitations| !invitations.mail.is_empty());
    Ok(mails.then_some(event))
}

/// Settles the parked change `id` the user's way, in one transaction; `kept` runs in it after
/// the user's change was kept.
pub(crate) fn resolve(
    store: &Store,
    id: i64,
    choice: ConflictChoice,
    rebuild: &impl Rebuild,
    kept: impl FnOnce(&Store) -> Result<(), Error>,
) -> Result<(), Error> {
    store.atomically(|store| {
        let operation = store
            .operation(id)?
            .ok_or_else(|| Error::DavChange("this change is no longer waiting".to_owned()))?;
        let change = Change::of(&operation)
            .ok_or_else(|| Error::DavChange("this change cannot be settled here".to_owned()))?;
        if let Change::Save(item) = change
            && stored_text(store, item).is_none()
        {
            // The item is gone here (its address book or calendar went): nothing to settle.
            return Ok(store.remove_operation(operation.id)?);
        }
        let mut payload = payload(&operation)?;
        let problem = payload.problem.take().ok_or_else(|| {
            Error::DavChange("this change waits for the server, not for you".to_owned())
        })?;
        match choice {
            ConflictChoice::KeepMine => {
                keep_mine(store, &operation, change, payload, problem)?;
                kept(store)
            }
            ConflictChoice::TakeTheirs => {
                store.remove_operation(operation.id)?;
                take_theirs(store, change, &payload, problem, rebuild)
            }
        }
    })
}

/// Sends the change again, based on the server's current version (or creating the item anew
/// if it is gone there).
fn keep_mine(
    store: &Store,
    operation: &QueuedOperation,
    change: Change,
    mut payload: Payload,
    problem: Problem,
) -> Result<(), Error> {
    let theirs = match problem {
        Problem::Conflict { theirs } => theirs,
        Problem::Refused { .. } => {
            return Ok(store.replace_operation(operation.id, &operation.kind, &json(&payload)?)?);
        }
    };
    match (change, theirs) {
        (Change::Delete(_), None) => store.remove_operation(operation.id)?,
        (Change::Delete(_), Some(theirs)) => {
            if let Some(deleted) = &mut payload.deleted {
                deleted.version = theirs.version;
            }
            store.replace_operation(operation.id, &operation.kind, &json(&payload)?)?;
        }
        (Change::Save(Item::Contact(id)), Some(theirs)) => {
            // Their changes to the fields the user did not edit stay.
            let stored = store.contact(id)?;
            let merged = payload
                .base
                .as_deref()
                .and_then(|base| vcard::merge(base, &stored.vcard, &theirs.data))
                .unwrap_or(stored.vcard);
            let contact = NewContact {
                remote_id: stored.remote_id,
                version: theirs.version,
                fields: vcard::fields(&merged).unwrap_or_default(),
                vcard: merged,
            };
            store.update_contact(id, &contact)?;
            payload.base = Some(theirs.data);
            store.replace_operation(operation.id, &operation.kind, &json(&payload)?)?;
        }
        (Change::Save(item), theirs) => {
            if let (Item::Event(id), Some(theirs), Some(invitations)) =
                (item, theirs.as_ref(), payload.invitations.as_ref())
            {
                raise_sequence(store, id, sequence_over(&theirs.data, invitations))?;
            }
            let (remote_id, version) = match theirs {
                Some(theirs) => (None, theirs.version),
                None => (Some(pending_id(store)?), String::new()),
            };
            rebase(store, item, remote_id, version)?;
            store.replace_operation(operation.id, &operation.kind, &json(&payload)?)?;
        }
    }
    Ok(())
}

/// The least SEQUENCE the user's own event may go to the server with over `theirs` (another
/// client changed it meanwhile): above theirs and above what the attendees last heard if they
/// are told of the change (by mail or by the server), so that they take it (RFC 5546,
/// 2.1.4); else not below theirs.
fn sequence_over(theirs: &str, invitations: &Invitations) -> i64 {
    let sequence = |text: &str| {
        calcard::icalendar::ICalendar::parse(text)
            .map_or(0, |object| crate::imip::sequence(&object))
    };
    let theirs = sequence(theirs);
    if !invitations.significant && invitations.mail.is_empty() {
        return theirs;
    }
    let heard = invitations.base.as_deref().map_or(0, sequence);
    theirs.max(heard) + 1
}

/// Raises the SEQUENCE of the stored event to `least`, if it is lower.
fn raise_sequence(store: &Store, id: EventId, least: i64) -> Result<(), Error> {
    let stored = store.event(id)?;
    let Ok(mut object) = calcard::icalendar::ICalendar::parse(&stored.ical) else {
        return Ok(());
    };
    if crate::imip::sequence(&object) >= least {
        return Ok(());
    }
    crate::organizer::set_sequence(&mut object, least);
    let event = Readers {
        window: ical::window_around(hermod_protocol::unix_now()),
    }
    .event(stored.remote_id, stored.version, object.to_string());
    store.update_event(id, &event)?;
    Ok(())
}

/// Bases the stored item on another server version (and remote id), keeping its text.
fn rebase(
    store: &Store,
    item: Item,
    remote_id: Option<String>,
    version: String,
) -> Result<(), Error> {
    match item {
        Item::Contact(id) => {
            let stored = store.contact(id)?;
            let contact = NewContact {
                remote_id: remote_id.unwrap_or(stored.remote_id),
                version,
                fields: vcard::fields(&stored.vcard).unwrap_or_default(),
                vcard: stored.vcard,
            };
            store.update_contact(id, &contact)?;
        }
        Item::Event(id) => {
            let stored = store.event(id)?;
            let event = Readers {
                window: ical::window_around(hermod_protocol::unix_now()),
            }
            .event(remote_id.unwrap_or(stored.remote_id), version, stored.ical);
            store.update_event(id, &event)?;
        }
    }
    Ok(())
}

/// Drops the user's change: the item becomes the server's copy (or goes, if it is gone there).
fn take_theirs(
    store: &Store,
    change: Change,
    payload: &Payload,
    problem: Problem,
    rebuild: &impl Rebuild,
) -> Result<(), Error> {
    let theirs = match problem {
        Problem::Conflict { theirs } => theirs,
        // The server's copy is not here: the next sync lists the collection in full and
        // fetches it again.
        Problem::Refused { .. } => return forget_version(store, change, payload),
    };
    match (change, theirs) {
        (Change::Save(Item::Contact(id)), Some(theirs)) => {
            let stored = store.contact(id)?;
            store.update_contact(
                id,
                &rebuild.contact(stored.remote_id, theirs.version, theirs.data),
            )?;
        }
        (Change::Save(Item::Event(id)), Some(theirs)) => {
            let stored = store.event(id)?;
            store.update_event(
                id,
                &rebuild.event(stored.remote_id, theirs.version, theirs.data),
            )?;
        }
        (Change::Save(Item::Contact(id)), None) => store.remove_contact(id)?,
        (Change::Save(Item::Event(id)), None) => store.remove_event(id)?,
        (Change::Delete(item), Some(theirs)) => {
            let deleted = payload
                .deleted
                .clone()
                .ok_or_else(|| Error::DavChange("the deletion names no item".to_owned()))?;
            match item {
                Item::Contact(_) => {
                    store.insert_contact(
                        AddressBookId(deleted.collection),
                        &rebuild.contact(deleted.id, theirs.version, theirs.data),
                    )?;
                }
                Item::Event(_) => {
                    store.insert_event(
                        CalendarId(deleted.collection),
                        &rebuild.event(deleted.id, theirs.version, theirs.data),
                    )?;
                }
            }
        }
        (Change::Delete(_), None) => {}
    }
    Ok(())
}

/// After a refused change is dropped: the stored item (or the deleted one) is fetched again by
/// the next sync, which lists its collection in full.
pub(crate) fn forget_version(
    store: &Store,
    change: Change,
    payload: &Payload,
) -> Result<(), Error> {
    match change {
        Change::Save(Item::Contact(id)) => {
            let stored = store.contact(id)?;
            if stored.remote_id.starts_with(PENDING) {
                return Ok(store.remove_contact(id)?);
            }
            store.set_sync_token(stored.address_book, None)?;
            let contact = NewContact {
                version: String::new(),
                fields: vcard::fields(&stored.vcard).unwrap_or_default(),
                remote_id: stored.remote_id,
                vcard: stored.vcard,
            };
            store.update_contact(id, &contact)?;
        }
        Change::Save(Item::Event(id)) => {
            let stored = store.event(id)?;
            if stored.remote_id.starts_with(PENDING) {
                return Ok(store.remove_event(id)?);
            }
            store.set_calendar_sync_token(stored.calendar, None)?;
            let mut event = Readers {
                window: ical::window_around(hermod_protocol::unix_now()),
            }
            .event(stored.remote_id, String::new(), stored.ical);
            event.version = String::new();
            store.update_event(id, &event)?;
        }
        Change::Delete(item) => {
            if let Some(deleted) = &payload.deleted {
                match item {
                    Item::Contact(_) => {
                        store.set_sync_token(AddressBookId(deleted.collection), None)?;
                    }
                    Item::Event(_) => {
                        store.set_calendar_sync_token(CalendarId(deleted.collection), None)?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// After the server took a save: the stored item is based on the server's copy, and the change
/// is done; if the user changed the item meanwhile (its text is no longer what was sent), only
/// its remote id and version follow the server and the change stays queued. If the user
/// deleted it meanwhile, the deletion follows the server's new copy (see [`follow_deletion`]).
pub(crate) fn finish_save(
    store: &Store,
    operation: &QueuedOperation,
    item: Item,
    sent: &Sending,
    saved: RemoteItem,
) -> Result<(), Error> {
    let readers = Readers {
        window: ical::window_around(hermod_protocol::unix_now()),
    };
    // The invitation mail goes once the server has exactly what it tells of: not if the item
    // changed meanwhile (its mail then waits with the change still queued) or is gone.
    let mail = match (store.operation(operation.id)?, stored_text(store, item)) {
        (Some(current), Some(stored)) if stored == sent.data => payload(&current)?
            .invitations
            .map_or_else(Vec::new, |invitations| invitations.mail),
        _ => Vec::new(),
    };
    let finish = |store: &Store| -> Result<(), Error> {
        // A moved item's copy is on the server now: the original may go.
        crate::dav_move::release(store, operation.id)?;
        let Some(stored) = stored_text(store, item) else {
            return follow_deletion(store, operation, item, sent, &saved);
        };
        let unchanged = stored == sent.data;
        if !mail.is_empty() {
            queue_mail(store, &mail)?;
        }
        if holder(store, item, sent.collection_id, &saved.id)?.is_some() {
            return keep_holder(store, operation, item, unchanged);
        }
        let text = if unchanged {
            saved.data.clone()
        } else {
            stored
        };
        let (id, version) = (saved.id.clone(), saved.version.clone());
        match item {
            Item::Contact(contact) => {
                store.update_contact(contact, &readers.contact(id, version, text))?;
            }
            Item::Event(event) => store.update_event(event, &readers.event(id, version, text))?,
        }
        if unchanged {
            store.remove_operation(operation.id)?;
        } else if let (Item::Contact(_), Some(queued)) = (
            item,
            store.latest_operation_of(&item.target(), item.save_kind())?,
        ) {
            // The waiting change now starts from what the server has.
            let mut payload = payload(&queued)?;
            payload.base = Some(saved.data);
            store.replace_operation(queued.id, &queued.kind, &json(&payload)?)?;
        }
        Ok(())
    };
    if mail.is_empty() {
        store.atomically(finish)
    } else {
        store.durably(finish)
    }
}

/// Another stored item of the collection that has the remote id; a creation the server had
/// already (see `already_created`) may have been synced here meanwhile.
fn holder(
    store: &Store,
    item: Item,
    collection: i64,
    remote_id: &str,
) -> Result<Option<Item>, Error> {
    let found = match item {
        Item::Contact(_) => store
            .contact_by_remote_id(AddressBookId(collection), remote_id)?
            .map(Item::Contact),
        Item::Event(_) => store
            .event_by_remote_id(CalendarId(collection), remote_id)?
            .map(Item::Event),
    };
    Ok(found.filter(|found| *found != item))
}

/// The server's item is stored here already as another item: the new one is a duplicate of
/// it and goes, with its save. If it was changed while the save was on the way, it stays with
/// its save, which the server then refuses as another item with the same UID, for the user.
fn keep_holder(
    store: &Store,
    operation: &QueuedOperation,
    item: Item,
    unchanged: bool,
) -> Result<(), Error> {
    if !unchanged {
        return Ok(());
    }
    store.remove_operation(operation.id)?;
    match item {
        Item::Contact(id) => store.remove_contact(id)?,
        Item::Event(id) => store.remove_event(id)?,
    }
    Ok(())
}

/// The stored item's text; None if it is gone.
fn stored_text(store: &Store, item: Item) -> Option<String> {
    match item {
        Item::Contact(id) => store.contact(id).ok().map(|contact| contact.vcard),
        Item::Event(id) => store.event(id).ok().map(|event| event.ical),
    }
}

/// The item was deleted here while its save was on the way, so the server has the copy just
/// saved: a queued deletion is based on it, and a new item (whose deletion was not queued, as
/// the server did not have it yet) gets a deletion, so it does not stay on the server.
fn follow_deletion(
    store: &Store,
    operation: &QueuedOperation,
    item: Item,
    sent: &Sending,
    saved: &RemoteItem,
) -> Result<(), Error> {
    store.remove_operation(operation.id)?;
    let target = item.target();
    if let Some(queued) = store.latest_operation_of(&target, item.delete_kind())? {
        let mut payload = payload(&queued)?;
        if let Some(deleted) = &mut payload.deleted
            && deleted.id == sent.remote_id
            && deleted.version == sent.version
        {
            saved.id.clone_into(&mut deleted.id);
            saved.version.clone_into(&mut deleted.version);
            if let Some(base) = &mut payload.base {
                saved.data.clone_into(base);
            }
            store.replace_operation(queued.id, &queued.kind, &json(&payload)?)?;
        }
        return Ok(());
    }
    if !sent.remote_id.starts_with(PENDING) {
        return Ok(());
    }
    let deletion = json(&Payload {
        title: payload(operation)?.title,
        deleted: Some(Deleted {
            collection: sent.collection_id,
            id: saved.id.clone(),
            version: saved.version.clone(),
            marked: None,
        }),
        ..Payload::default()
    })?;
    enqueue(store, &sent.account, item.delete_kind(), &target, &deletion)
}

/// The stored item as the replay sends it; None if it is gone (deleted meanwhile).
pub(crate) fn sending(store: &Store, item: Item) -> Result<Option<Sending>, Error> {
    match item {
        Item::Contact(id) => {
            let Ok(contact) = store.contact(id) else {
                return Ok(None);
            };
            let book = store.address_book(contact.address_book)?;
            Ok(Some(Sending {
                account: book.account,
                collection: book.remote_id,
                collection_id: book.id.0,
                read_only: book.read_only,
                name: vcard::uid(&contact.vcard).unwrap_or_else(|| "contact".to_owned()),
                remote_id: contact.remote_id,
                version: contact.version,
                data: contact.vcard,
            }))
        }
        Item::Event(id) => {
            let Ok(event) = store.event(id) else {
                return Ok(None);
            };
            let calendar = store.calendar(event.calendar)?;
            Ok(Some(Sending {
                account: calendar.account,
                collection: calendar.remote_id,
                collection_id: calendar.id.0,
                read_only: calendar.read_only,
                name: event.uid.clone().unwrap_or_else(|| "event".to_owned()),
                remote_id: event.remote_id,
                version: event.version,
                data: event.ical,
            }))
        }
    }
}

/// The remote id of the collection a deletion is in; None if the collection is gone.
pub(crate) fn deletion_collection(store: &Store, item: Item, deleted: &Deleted) -> Option<String> {
    match item {
        Item::Contact(_) => store
            .address_book(AddressBookId(deleted.collection))
            .ok()
            .map(|book| book.remote_id),
        Item::Event(_) => store
            .calendar(CalendarId(deleted.collection))
            .ok()
            .map(|calendar| calendar.remote_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:eve\r\nFN:Eve\r\nEND:VCARD\r\n";

    #[test]
    fn what_a_server_stamps_on_an_item_does_not_make_it_another() {
        let sent = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Hermod//EN\r\nBEGIN:VEVENT\r\n\
                    UID:a\r\nDTSTAMP:20260101T000000Z\r\nSEQUENCE:1\r\nSUMMARY:Planning\r\n\
                    ATTENDEE;CN=Bob;RSVP=TRUE:mailto:bob@example.invalid\r\n\
                    END:VEVENT\r\nEND:VCALENDAR\r\n";
        // Its own stamps, a scheduling status, another order, folded lines, LF endings.
        let kept = "BEGIN:VCALENDAR\nPRODID:-//Server//EN\nVERSION:2.0\nBEGIN:VEVENT\n\
                    SUMMARY:Planning\nUID:a\nDTSTAMP:20991231T000000Z\nLAST-MODIFIED:20991231T0\
                    00000Z\nX-SERVER-ID:7\nSEQUENCE:1\nATTENDEE;rsvp=TRUE;SCHEDULE-STATUS=1.2;CN\
                    =Bob:mailto:bob@exam\n ple.invalid\nEND:VEVENT\nEND:VCALENDAR\n";
        assert!(same_content(sent, kept));
        assert!(!same_content(
            sent,
            &sent.replace("SEQUENCE:1", "SEQUENCE:2")
        ));
        assert!(!same_content(
            sent,
            &sent.replace("Planning", "Their title")
        ));
        assert!(!same_content(
            sent,
            &sent.replace("RSVP=TRUE", "RSVP=TRUE;PARTSTAT=ACCEPTED")
        ));
    }

    #[test]
    fn the_components_of_an_event_count_in_any_order_and_spelling() {
        let sent = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n\
                    END:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:a\r\nSUMMARY:Planning\r\n\
                    BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
                    END:VEVENT\r\nEND:VCALENDAR\r\n";
        let kept = "begin:vcalendar\nbegin:vevent\nbegin:valarm\ntrigger:-PT15M\n\
                    action:DISPLAY\nend:valarm\nsummary:Plan\n ning\nuid:a\nend:vevent\n\
                    begin:vtimezone\ntzid:Europe/Berlin\nend:vtimezone\nversion:2.0\n\
                    end:vcalendar\n";
        assert!(same_content(sent, kept));
        assert!(!same_content(sent, &sent.replace("-PT15M", "-PT30M")));
        assert!(!same_content(
            sent,
            &sent.replace(
                "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n",
                ""
            )
        ));
        assert!(!same_content(sent, &sent.replace("Planning", "planning")));
        assert!(same_content(sent, &sent.replace("Planning", "Planning \t")));
    }

    #[test]
    fn what_a_server_writes_into_a_card_does_not_make_it_another() {
        let sent = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:eve\r\nFN:Eve\r\n\
                    EMAIL;TYPE=work;PREF=1:eve@example.invalid\r\n\
                    item1.X-ABLabel:Home\r\nEND:VCARD\r\n";
        // Its stamps and extensions, another order and case, a folded line, LF endings.
        let kept = "BEGIN:VCARD\nVERSION:3.0\nPRODID:-//Server//EN\nREV:20991231T000000Z\n\
                    X-SERVER-ID:7\nITEM1.x-ablabel:Home\nemail;pref=1;type=WORK:eve@exam\n \
                    ple.invalid\nfn:E\n ve\nuid:eve\nEND:VCARD\n";
        assert!(same_content(sent, kept));
        assert!(!same_content(sent, &sent.replace("FN:Eve", "FN:Eva")));
        assert!(same_content(sent, &sent.replace("FN:Eve", "FN:Eve ")));
        assert!(!same_content(sent, &sent.replace("TYPE=work", "TYPE=home")));
        // A labelled property is the user's own, extension or not.
        assert!(!same_content(sent, &sent.replace(":Home", ":Work")));
        assert!(!same_content(
            sent,
            &sent.replace("FN:Eve\r\n", "FN:Eve\r\nFN:Eve\r\n")
        ));
        assert!(!same_content(sent, CARD));
    }

    #[test]
    fn text_neither_a_card_nor_a_calendar_is_the_same_only_as_itself() {
        assert!(same_content("not a card", "not a card"));
        assert!(!same_content("not a card", "not a card either"));
        assert!(!same_content("not a card", CARD));
    }

    #[test]
    fn components_nested_too_deep_are_compared_as_text() {
        let deep = format!(
            "BEGIN:VCALENDAR\r\n{}{}END:VCALENDAR\r\n",
            "BEGIN:X\r\n".repeat(100_000),
            "END:X\r\n".repeat(100_000)
        );
        assert!(same_content(&deep, &deep));
        assert!(!same_content(
            &deep,
            &deep.replacen("BEGIN:X", "BEGIN:x", 1)
        ));
    }

    /// A store with a contact made here and its queued save, as the replay took it.
    fn created() -> (
        tempfile::TempDir,
        Store,
        ContactId,
        QueuedOperation,
        Sending,
    ) {
        let directory = tempfile::TempDir::new().expect("temp dir");
        let store = Store::open(directory.path()).expect("store");
        let account = AccountId::new("cloud").expect("account");
        store.upsert_account(&account).expect("account");
        let book = store
            .upsert_address_book(&account, "/books/main/", None)
            .expect("book");
        let contact = NewContact {
            remote_id: pending_id(&store).expect("id"),
            version: String::new(),
            fields: vcard::fields(CARD).expect("fields"),
            vcard: CARD.to_owned(),
        };
        let id = store.insert_contact(book, &contact).expect("contact");
        queue_save(&store, &account, Item::Contact(id), "Eve", None).expect("queue");
        let (operation, _, _) = queued(&store, &account).expect("queued").remove(0);
        let sending = sending(&store, Item::Contact(id))
            .expect("sending")
            .expect("stored");
        (directory, store, id, operation, sending)
    }

    #[test]
    fn a_new_item_deleted_while_its_creation_is_on_the_way_is_deleted_there_too() {
        let (_directory, store, id, operation, sending) = created();
        let deletion = Deletion {
            account: &sending.account,
            item: Item::Contact(id),
            collection: sending.collection_id,
            remote_id: &sending.remote_id,
            version: &sending.version,
            title: "Eve",
            mail: Vec::new(),
            marked: None,
        };
        queue_delete(&store, &deletion).expect("delete here");
        assert_eq!(queued(&store, &sending.account).expect("queued").len(), 0);
        let saved = RemoteItem {
            id: "/books/main/eve.vcf".to_owned(),
            version: "\"1\"".to_owned(),
            data: CARD.to_owned(),
        };
        finish_save(&store, &operation, Item::Contact(id), &sending, saved).expect("finish");
        let changes = queued(&store, &sending.account).expect("queued");
        assert_eq!(changes.len(), 1, "{changes:?}");
        let (_, change, payload) = &changes[0];
        assert_eq!(*change, Change::Delete(Item::Contact(id)));
        assert_eq!(
            payload.deleted,
            Some(Deleted {
                collection: sending.collection_id,
                id: "/books/main/eve.vcf".to_owned(),
                version: "\"1\"".to_owned(),
                marked: None,
            })
        );
    }

    #[test]
    fn a_deletion_queued_while_a_save_is_on_the_way_follows_the_saved_version() {
        let (_directory, store, id, operation, mut sending) = created();
        // The item is on the server already: this save is an update of version 1.
        let stored = store.contact(id).expect("stored");
        let contact = NewContact {
            remote_id: "/books/main/eve.vcf".to_owned(),
            version: "\"1\"".to_owned(),
            fields: vcard::fields(&stored.vcard).expect("fields"),
            vcard: stored.vcard,
        };
        store.update_contact(id, &contact).expect("update");
        "/books/main/eve.vcf".clone_into(&mut sending.remote_id);
        "\"1\"".clone_into(&mut sending.version);
        let deletion = Deletion {
            account: &sending.account,
            item: Item::Contact(id),
            collection: sending.collection_id,
            remote_id: &sending.remote_id,
            version: &sending.version,
            title: "Eve",
            mail: Vec::new(),
            marked: None,
        };
        queue_delete(&store, &deletion).expect("delete here");
        let saved = RemoteItem {
            id: "/books/main/eve.vcf".to_owned(),
            version: "\"2\"".to_owned(),
            data: CARD.to_owned(),
        };
        finish_save(&store, &operation, Item::Contact(id), &sending, saved).expect("finish");
        let changes = queued(&store, &sending.account).expect("queued");
        assert_eq!(changes.len(), 1, "{changes:?}");
        let deleted = changes[0].2.deleted.clone().expect("a deletion");
        assert_eq!(deleted.version, "\"2\"");
    }
}
