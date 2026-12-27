//! The DAV actor's replay of the waiting changes to contacts and events (see `dav_queue.rs`):
//! in order, each guarded by its version; a change the server does not take is parked for
//! the user and holds back later changes of the same item, while the others go on. So does a
//! change the server fails on (e.g. 500), but it waits for the next replay. Going offline (or
//! a refused login) ends the replay; the changes wait for the next one.

use crate::calendar::{self, DiscoveredCalendars};
use crate::connector::Connector;
use crate::contacts::{self, DiscoveredBooks};
use crate::dav_actor::DavContext;
use crate::dav_move::{self, Gate};
use crate::dav_queue::{self, Change, Item, Payload, Pushed};
use crate::error::Error;
use crate::store_handle::StoreHandle;
use hermod_protocol::EngineEvent;
use hermod_store::QueuedOperation;
use std::collections::HashSet;

/// The backends of a DAV account as its actor keeps them.
pub(crate) struct Backends<'actor, C: Connector> {
    pub(crate) contacts: &'actor mut Option<DiscoveredBooks<C::Contacts>>,
    pub(crate) calendars: &'actor mut Option<DiscoveredCalendars<C::Calendars>>,
    pub(crate) context: &'actor DavContext<C>,
}

/// What a replay did that went through all waiting changes.
#[derive(Debug, Default)]
pub(crate) struct Replayed {
    /// How many changes reached the server.
    saved: u32,
    /// The first change the server failed on, and why; it still waits.
    failed: Option<Error>,
}

impl Replayed {
    /// How many changes reached the server; an error if it failed on one.
    pub(crate) fn into_result(self) -> Result<u32, Error> {
        self.failed.map_or(Ok(self.saved), Err)
    }
}

/// What became of one change.
enum Outcome {
    Done,
    /// The server did not take it: it is parked with the problem.
    Refused(dav_queue::Problem),
    /// The server failed on it, and why.
    Failed(String),
}

/// Replays the account's waiting changes; an error if the replay ended early.
pub(crate) async fn replay<C: Connector>(backends: Backends<'_, C>) -> Result<Replayed, Error> {
    let context = backends.context;
    let account = context.account.id.clone();
    let changes = context
        .store
        .try_run(move |store| dav_queue::queued(store, &account))
        .await?;
    let mut held: HashSet<Item> = HashSet::new();
    let mut replayed = Replayed::default();
    let mut backends = backends;
    for (operation, change, payload) in changes {
        let item = change.item();
        if payload.problem.is_some() || held.contains(&item) {
            held.insert(item);
            continue;
        }
        let Some(payload) = ready(context, &operation, change, payload).await? else {
            continue;
        };
        match replay_one(&mut backends, &operation, change, &payload).await? {
            Outcome::Refused(problem) => {
                held.insert(item);
                let parked = operation.clone();
                context
                    .store
                    .try_run(move |store| dav_queue::park(store, &parked, problem))
                    .await?;
                context.emit(EngineEvent::DavConflict {
                    account: context.account_name(),
                    title: payload.title,
                });
            }
            Outcome::Failed(reason) => {
                held.insert(item);
                replayed.failed.get_or_insert_with(|| {
                    Error::DavChange(format!(
                        "the change of “{}” is not on the server yet and will be tried again: \
                         {reason}",
                        payload.title
                    ))
                });
            }
            Outcome::Done => replayed.saved += 1,
        }
    }
    if replayed.saved > 0 {
        context.emit(EngineEvent::DavChangesSaved {
            account: context.account_name(),
            saved: replayed.saved,
        });
    }
    Ok(replayed)
}

/// The change with its payload, if it may be sent now: a moved item's deletion waits until the
/// server has its copy (see `dav_move.rs`), and is read again, as the copy may have been saved
/// earlier in this replay.
async fn ready<C: Connector>(
    context: &DavContext<C>,
    operation: &QueuedOperation,
    change: Change,
    payload: Payload,
) -> Result<Option<Payload>, Error> {
    if payload.waits_for.is_none() {
        return Ok(Some(payload));
    }
    let (id, item) = (operation.id, change.item());
    let gate = context
        .store
        .try_run(move |store| dav_move::gate(store, id, item))
        .await?;
    Ok(match gate {
        Gate::Send(payload) => Some(*payload),
        Gate::Wait | Gate::Dropped => None,
    })
}

/// Sends one change; one that is done leaves the queue.
async fn replay_one<C: Connector>(
    backends: &mut Backends<'_, C>,
    operation: &QueuedOperation,
    change: Change,
    payload: &Payload,
) -> Result<Outcome, Error> {
    let pushed = match change {
        Change::Save(item) => replay_save(backends, operation, item).await?,
        Change::Delete(item) => replay_delete(backends, item, payload).await?,
    };
    match pushed {
        Some(Pushed::Problem(problem)) => Ok(Outcome::Refused(problem)),
        Some(Pushed::Failed(reason)) => Ok(Outcome::Failed(reason)),
        // Saved: `replay_save` has settled it.
        Some(Pushed::Saved(_)) => Ok(Outcome::Done),
        Some(Pushed::Deleted) | None => {
            drop_change(&backends.context.store, operation, change).await?;
            Ok(Outcome::Done)
        }
    }
}

/// Sends a save and stores what the server made of it; None if the item is gone.
async fn replay_save<C: Connector>(
    backends: &mut Backends<'_, C>,
    operation: &QueuedOperation,
    item: Item,
) -> Result<Option<Pushed>, Error> {
    let store = &backends.context.store;
    let Some(sending) = store
        .try_run(move |store| dav_queue::sending(store, item))
        .await?
    else {
        return Ok(None);
    };
    let pushed = match item {
        Item::Contact(_) => {
            let discovered = contacts::discovered(backends.contacts, backends.context).await?;
            dav_queue::push_save(&mut discovered.backend, &sending).await?
        }
        Item::Event(_) => {
            let discovered = calendar::discovered(backends.calendars, backends.context).await?;
            dav_queue::push_save(&mut discovered.backend, &sending).await?
        }
    };
    let Pushed::Saved(remote) = pushed else {
        return Ok(Some(pushed));
    };
    let finished = operation.clone();
    let reported = remote.clone();
    store
        .try_run(move |store| dav_queue::finish_save(store, &finished, item, &sending, remote))
        .await?;
    Ok(Some(Pushed::Saved(reported)))
}

/// Sends a deletion; None if there is nothing (left) to delete.
async fn replay_delete<C: Connector>(
    backends: &mut Backends<'_, C>,
    item: Item,
    payload: &Payload,
) -> Result<Option<Pushed>, Error> {
    let Some(deleted) = payload.deleted.clone() else {
        return Ok(None);
    };
    let lookup = deleted.clone();
    let Some(collection) = backends
        .context
        .store
        .try_run(move |store| Ok(dav_queue::deletion_collection(store, item, &lookup)))
        .await?
    else {
        return Ok(None);
    };
    let pushed = match item {
        Item::Contact(_) => {
            let discovered = contacts::discovered(backends.contacts, backends.context).await?;
            dav_queue::push_delete(&mut discovered.backend, &collection, &deleted).await?
        }
        Item::Event(_) => {
            let discovered = calendar::discovered(backends.calendars, backends.context).await?;
            dav_queue::push_delete(&mut discovered.backend, &collection, &deleted).await?
        }
    };
    Ok(Some(pushed))
}

/// Removes a change that is done (or about something that is gone); a deletion's
/// cancellations go to the outbox with it.
async fn drop_change(
    store: &StoreHandle,
    operation: &QueuedOperation,
    change: Change,
) -> Result<(), Error> {
    let id = operation.id;
    store
        .try_run(move |store| dav_queue::finish_change(store, id, change))
        .await
}
