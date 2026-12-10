//! Calendars of a DAV account: syncing the calendars that hold events into the store, with the
//! occurrences of every event expanded for the agenda window (see `ical.rs`), and saving or
//! deleting events on the server, guarded by the stored version. Objects that are no readable
//! iCalendar (or too large to expand) are stored without occurrences and counted as skipped.
//! Runs in the account's DAV actor, so it never overlaps with the account's other syncs or
//! changes.

use crate::collection_sync::{Collection, Failures, ends_the_sync, sync_collection};
use crate::connector::Connector;
use crate::dav_actor::DavContext;
use crate::error::Error;
use crate::ical;
use hermod_core::calendar::{CalendarBackend, CalendarId, EventId, RemoteCalendar};
use hermod_core::collections::{BackendError, CollectionBackend, ItemVersion, RemoteItem};
use hermod_protocol::{EngineEvent, ItemCounts};
use hermod_store::{EventChanges, NewEvent, Store, StoredCalendar, StoredEvent};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// A calendar backend and the calendars with events it found.
pub(crate) struct DiscoveredCalendars<Backend> {
    backend: Backend,
    calendars: Vec<RemoteCalendar>,
}

/// The backend in `slot` with its calendars, connecting and discovering first if needed.
async fn discovered<'slot, C: Connector>(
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
        .run(move |store| store.remove_calendars_except(&account, &listed))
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
    sync_collection(
        backend,
        &context.store,
        CalendarItems { id, window },
        &calendar.id,
    )
    .await
}

/// The events of a stored calendar, expanded for `window`.
#[derive(Clone)]
struct CalendarItems {
    id: CalendarId,
    window: (i64, i64),
}

impl Collection for CalendarItems {
    fn sync_state(
        &self,
        store: &Store,
    ) -> Result<(Option<String>, HashMap<String, String>), hermod_store::Error> {
        Ok((
            store.calendar(self.id)?.sync_token,
            store.event_versions(self.id)?,
        ))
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

/// Creates (`event` None) or replaces an event on the server, then stores it.
pub(crate) async fn save<C: Connector>(
    slot: &mut Option<DiscoveredCalendars<C::Calendars>>,
    context: &DavContext<C>,
    calendar: &StoredCalendar,
    event: Option<&StoredEvent>,
    text: &str,
) -> Result<EventId, Error> {
    let window = ical::window_around(now());
    let read = ical::read(text, window);
    let uid = match (&read.uid, read.unreadable) {
        (Some(uid), false) => uid.clone(),
        _ => {
            return Err(Error::InvalidEvent(
                "the event is no valid iCalendar object with a UID".to_owned(),
            ));
        }
    };
    let backend = &mut discovered(slot, context).await?.backend;
    let saved = if let Some(event) = event {
        let item = ItemVersion {
            id: event.remote_id.clone(),
            version: event.version.clone(),
        };
        backend.update(&calendar.remote_id, &item, text).await?
    } else {
        backend.create(&calendar.remote_id, &uid, text).await?
    };
    let changes = EventChanges {
        upserts: vec![new_event(saved, window).0],
        removals: Vec::new(),
    };
    let id = calendar.id;
    let ids = context
        .store
        .run(move |store| store.apply_event_changes(id, &changes))
        .await?;
    ids.into_iter()
        .next()
        .ok_or_else(|| Error::StoreTask("the saved event was not stored".to_owned()))
}

/// Deletes an event on the server, then here.
pub(crate) async fn delete<C: Connector>(
    slot: &mut Option<DiscoveredCalendars<C::Calendars>>,
    context: &DavContext<C>,
    calendar: &StoredCalendar,
    event: &StoredEvent,
) -> Result<(), Error> {
    let backend = &mut discovered(slot, context).await?.backend;
    let item = ItemVersion {
        id: event.remote_id.clone(),
        version: event.version.clone(),
    };
    match backend.delete(&calendar.remote_id, &item).await {
        // Gone already: deleted here as well.
        Ok(()) | Err(BackendError::NotFound) => {}
        Err(error) => return Err(error.into()),
    }
    let id = event.id;
    context.store.run(move |store| store.remove_event(id)).await
}
