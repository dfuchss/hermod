//! Calendars of a DAV account: syncing the calendars that hold events into the store, with the
//! occurrences of every event expanded for the agenda window (see `ical.rs`; changes made here
//! are replayed by `dav_replay.rs`), and answering invitations through the backend. Objects that are no readable
//! iCalendar (or too large to expand) are stored without occurrences and counted as skipped.
//! Runs in the account's DAV actor, so it never overlaps with the account's other syncs or
//! changes.

use crate::collection_sync::{Collection, Failures, SyncState, ends_the_sync, sync_collection};
use crate::connector::Connector;
use crate::dav_actor::DavContext;
use crate::dav_queue::{self, CollectionRef};
use crate::error::Error;
use crate::ical;
use hermod_core::AccountId;
use hermod_core::calendar::{CalendarBackend, CalendarId, InvitationAnswer, RemoteCalendar};
use hermod_core::collections::{CollectionBackend, ItemVersion, RemoteItem};
use hermod_protocol::{EngineEvent, ItemCounts};
use hermod_store::{EventChanges, NewEvent, Store, StoredCalendar, StoredEvent};
use std::time::{SystemTime, UNIX_EPOCH};

/// A calendar backend and the calendars with events it found.
pub(crate) struct DiscoveredCalendars<Backend> {
    pub(crate) backend: Backend,
    calendars: Vec<RemoteCalendar>,
}

/// The backend in `slot` with its calendars, connecting and discovering first if needed.
pub(crate) async fn discovered<'slot, C: Connector>(
    slot: &'slot mut Option<DiscoveredCalendars<C::Calendars>>,
    context: &DavContext<C>,
) -> Result<&'slot mut DiscoveredCalendars<C::Calendars>, Error> {
    if let Some(ready) = slot.take() {
        return Ok(slot.insert(ready));
    }
    let mut backend = context
        .connector
        .connect_calendars(&context.account)
        .await?;
    let mut calendars = backend.calendars().await?;
    // Task lists and journals are not shown.
    calendars.retain(|calendar| calendar.has_events);
    Ok(slot.insert(DiscoveredCalendars { backend, calendars }))
}

/// Now as Unix seconds.
pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
        .unwrap_or_default()
}

/// Syncs every calendar of the account: one that fails is reported and the others go on,
/// unless the failure ends the sync (see [`ends_the_sync`]). Events expanded for a window that
/// is about to end are expanded anew first.
pub(crate) async fn sync_calendars<C: Connector>(
    slot: &mut Option<DiscoveredCalendars<C::Calendars>>,
    context: &DavContext<C>,
) -> Result<(), Error> {
    let window = ical::window_around(now());
    context
        .store
        .run(move |store| renew_occurrences(store, window))
        .await?;
    let discovered = discovered(slot, context).await?;
    let account = context.account.id.clone();
    let listed: Vec<String> = discovered
        .calendars
        .iter()
        .map(|calendar| calendar.id.clone())
        .collect();
    let calendars = discovered.calendars.clone();
    context
        .store
        .try_run(move |store| {
            let (_, waiting) = dav_queue::collections_with_changes(store, &account)?;
            let mut kept = listed;
            for calendar in store.calendars(&account)? {
                if waiting.contains(&calendar.id) {
                    kept.push(calendar.remote_id);
                }
            }
            Ok(store.remove_calendars_except(&account, &kept)?)
        })
        .await?;
    let mut failures = Failures::default();
    for calendar in calendars {
        let name = calendar
            .display_name
            .clone()
            .unwrap_or_else(|| calendar.id.clone());
        match sync_listed_calendar(&mut discovered.backend, context, &calendar, window).await {
            Ok(counts) => context.emit(EngineEvent::CalendarSynced {
                account: context.account_name(),
                calendar: name,
                counts,
            }),
            Err(error) if !ends_the_sync(&error) => {
                context.collection_failed(&name, &error);
                failures.add(name, &error);
            }
            Err(error) => return Err(error),
        }
    }
    failures.into_result()
}

/// Expands the events whose window ends within [`ical::WINDOW_RENEWAL`] for `window`.
fn renew_occurrences(store: &mut Store, window: (i64, i64)) -> Result<(), hermod_store::Error> {
    for (event, text) in store.events_expanded_before(window.1 - ical::WINDOW_RENEWAL)? {
        let read = ical::read(&text, window);
        store.replace_occurrences(event, window, &read.occurrences)?;
    }
    Ok(())
}

/// Stores the listed calendar and brings it up to date.
async fn sync_listed_calendar<B: CollectionBackend, C: Connector>(
    backend: &mut B,
    context: &DavContext<C>,
    calendar: &RemoteCalendar,
    window: (i64, i64),
) -> Result<ItemCounts, Error> {
    let account = context.account.id.clone();
    let remote = calendar.clone();
    let id = context
        .store
        .run(move |store| {
            let color = ical::calendar_color(remote.color.as_deref());
            let id = store.upsert_calendar(
                &account,
                &remote.id,
                remote.display_name.as_deref(),
                color.as_deref(),
            )?;
            store.set_calendar_read_only(id, remote.read_only)?;
            Ok(id)
        })
        .await?;
    let items = CalendarItems {
        id,
        account: context.account.id.clone(),
        window,
    };
    sync_collection(backend, &context.store, items, &calendar.id).await
}

/// The events of a stored calendar, expanded for `window`.
#[derive(Clone)]
struct CalendarItems {
    id: CalendarId,
    account: AccountId,
    window: (i64, i64),
}

impl Collection for CalendarItems {
    fn sync_state(&self, store: &Store) -> Result<SyncState, Error> {
        Ok(SyncState {
            token: store.calendar(self.id)?.sync_token,
            stored: store.event_versions(self.id)?,
            dirty: dav_queue::dirty_remote_ids(
                store,
                &self.account,
                CollectionRef::Calendar(self.id),
            )?,
        })
    }

    fn store_changes(
        &self,
        store: &mut Store,
        items: Vec<RemoteItem>,
        removals: Vec<String>,
    ) -> Result<u32, hermod_store::Error> {
        let mut skipped = 0;
        let upserts = items
            .into_iter()
            .map(|item| {
                let event = new_event(item, self.window);
                if event.1 {
                    skipped += 1;
                }
                event.0
            })
            .collect();
        store.apply_event_changes(self.id, &EventChanges { upserts, removals })?;
        Ok(skipped)
    }

    fn set_sync_token(
        &self,
        store: &Store,
        token: Option<&str>,
    ) -> Result<(), hermod_store::Error> {
        store.set_calendar_sync_token(self.id, token)
    }
}

/// The event to store for a fetched object, and whether it was unreadable.
fn new_event(item: RemoteItem, window: (i64, i64)) -> (NewEvent, bool) {
    let read = ical::read(&item.data, window);
    (
        NewEvent {
            remote_id: item.id,
            version: item.version,
            ical: item.data,
            uid: read.uid,
            window,
            occurrences: read.occurrences,
        },
        read.unreadable,
    )
}

/// An answer to an invitation for [`respond`]: the stored copy to replace (or None), the
/// user's copy and the iTIP reply.
pub(crate) struct Respond {
    pub(crate) calendar: StoredCalendar,
    pub(crate) event: Option<StoredEvent>,
    pub(crate) uid: String,
    pub(crate) copy: Option<String>,
    pub(crate) reply: String,
}

/// Answers an invitation through the calendar backend and stores the user's copy as the
/// backend keeps it; returns the reply the caller still has to mail, if any.
pub(crate) async fn respond<C: Connector>(
    slot: &mut Option<DiscoveredCalendars<C::Calendars>>,
    context: &DavContext<C>,
    respond: Respond,
) -> Result<Option<String>, Error> {
    let item = respond.event.as_ref().map(|event| ItemVersion {
        id: event.remote_id.clone(),
        version: event.version.clone(),
    });
    let answer = InvitationAnswer {
        collection: &respond.calendar.remote_id,
        item: item.as_ref(),
        name: &respond.uid,
        copy: respond.copy.as_deref(),
        reply: &respond.reply,
    };
    let backend = &mut discovered(slot, context).await?.backend;
    let responded = backend.respond(&answer).await?;
    if let Some(saved) = responded.item {
        let window = ical::window_around(now());
        let stored = new_event(saved, window).0;
        let calendar = respond.calendar.id;
        let existing = respond.event.as_ref().map(|event| event.id);
        context
            .store
            .run(move |store| match existing {
                Some(id) => store.update_event(id, &stored),
                None => store.insert_event(calendar, &stored).map(drop),
            })
            .await?;
    }
    Ok(responded.reply_by_mail)
}
