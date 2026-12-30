//! The engine façade for calendars: the synced calendars, the agenda, and saving or deleting
//! events (here at once, on the server through the account's op queue, guarded by the stored
//! version).

use crate::calendar_overrides::{Overrides, read_only_where};
use crate::connector::Connector;
use crate::dav_queue::{self, Deletion, Item};
use crate::engine::Engine;
use crate::error::Error;
use crate::events::{self, Organizing};
use crate::{ical, imip};
use calcard::icalendar::{ICalendar, ICalendarProperty};
use hermod_core::calendar::{CalendarId, EventId};
use hermod_protocol::{AgendaItem, AgendaQuery, CalendarSummary, EventStatus, unix_now};
use hermod_store::{AgendaEntry, AgendaRange, NewEvent, Store, StoredCalendar, StoredEvent};

/// Occurrences one agenda query returns at most.
const AGENDA_LIMIT: usize = 5_000;

impl<C: Connector> Engine<C> {
    /// The synced calendars of every DAV account.
    pub async fn calendars(&self) -> Result<Vec<CalendarSummary>, Error> {
        let accounts = self
            .dav_accounts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        self.store
            .run(move |store| {
                let mut calendars = Vec::new();
                for account in &accounts {
                    calendars.extend(
                        store
                            .calendars(&account.id)?
                            .into_iter()
                            .map(|calendar| calendar_summary(calendar, &account.collections)),
                    );
                }
                Ok(calendars)
            })
            .await
    }

    /// The occurrences overlapping the query's range in every calendar, by start.
    pub async fn agenda(&self, query: AgendaQuery) -> Result<Vec<AgendaItem>, Error> {
        let range = AgendaRange {
            utc: (query.start, query.end),
            local: (query.local_start, query.local_end),
        };
        let overrides = self.calendar_overrides();
        let entries = self
            .store
            .run(move |store| overrides.restyle(store, store.agenda(range, AGENDA_LIMIT)?))
            .await?;
        Ok(entries.into_iter().map(agenda_item).collect())
    }

    /// The stored event (its iCalendar as the server has it).
    pub async fn event(&self, event: EventId) -> Result<StoredEvent, Error> {
        self.store.run(move |store| store.event(event)).await
    }

    /// Creates an event from the iCalendar object `ical` in the calendar (`event` None; it
    /// needs a UID) or replaces the stored event: here at once, on the server when the
    /// account's waiting changes are replayed (guarded by the stored version; see
    /// `dav_queue.rs`).
    pub async fn save_event(
        &self,
        calendar: CalendarId,
        event: Option<EventId>,
        ical: String,
    ) -> Result<EventId, Error> {
        self.store_event(calendar, event, ical, None).await
    }

    /// [`Self::save_event`]; the user's own event (`organizing`) is readied in the same
    /// transaction, with the mail to its attendees waiting with the queued save (see
    /// [`Organizing::prepare`]).
    pub(crate) async fn store_event(
        &self,
        calendar: CalendarId,
        event: Option<EventId>,
        ical: String,
        organizing: Option<Organizing>,
    ) -> Result<EventId, Error> {
        let sending = organizing.as_ref().and_then(Organizing::sending_account);
        let window = ical::window_around(unix_now());
        let read = ical::read(&ical, window);
        if read.unreadable || read.uid.is_none() {
            return Err(Error::InvalidEvent(
                "the event is no valid iCalendar object with a UID".to_owned(),
            ));
        }
        let overrides = self.calendar_overrides();
        let (account, id, mailed) = self
            .store
            .try_run(move |store| {
                let calendar = writable_calendar(store, calendar, &overrides)?;
                let saving = Saving {
                    calendar: &calendar,
                    event,
                    read,
                    window,
                    organizing: organizing.as_ref(),
                };
                let (id, mailed) =
                    store.atomically(|store| store_and_queue(store, saving, ical))?;
                Ok((calendar.account, id, mailed))
            })
            .await?;
        match sending.filter(|_| mailed) {
            Some(sending) => self.nudge_dav_then_outbox(&account, &sending).await,
            None => self.nudge_dav(&account).await,
        }
        Ok(id)
    }

    /// Deletes the event here at once and on the server when the account's waiting changes
    /// are replayed (if the server still has the stored version; else the user chooses).
    /// The attendees of the user's own event get a cancellation once the server deleted it.
    pub async fn delete_event(&self, event: EventId) -> Result<(), Error> {
        self.remove_event(event, false).await
    }

    /// [`Self::delete_event`] of an invitation its organizer `cancelled`: a scheduling server
    /// is kept from declining it (see [`events::unanswering_copy`]).
    pub(crate) async fn remove_event(&self, event: EventId, cancelled: bool) -> Result<(), Error> {
        let organizing = self.organizing_event(event).await?;
        let sending = organizing.as_ref().and_then(Organizing::sending_account);
        let overrides = self.calendar_overrides();
        let choices = self.invitation_choices();
        let account = self
            .store
            .try_run(move |store| {
                let stored = store.event(event)?;
                let calendar = writable_calendar(store, stored.calendar, &overrides)?;
                let title = summary_of(&stored.ical);
                let (mail, marked) = match &organizing {
                    Some(organizing) => organizing.cancellations(store, &stored)?,
                    None if cancelled => (
                        Vec::new(),
                        events::unanswering_copy(store, &stored, &choices)?,
                    ),
                    None => (Vec::new(), None),
                };
                let deletion = Deletion {
                    account: &calendar.account,
                    item: Item::Event(event),
                    collection: calendar.id.0,
                    remote_id: &stored.remote_id,
                    version: &stored.version,
                    title: &title,
                    mail,
                    marked,
                };
                dav_queue::queue_delete(store, &deletion)?;
                Ok(calendar.account)
            })
            .await?;
        match sending {
            Some(sending) => self.nudge_dav_then_outbox(&account, &sending).await,
            None => self.nudge_dav(&account).await,
        }
        Ok(())
    }
}

/// An event to store: where, replacing which, as read for the agenda, and (the user's own
/// event) who organizes it.
struct Saving<'a> {
    calendar: &'a StoredCalendar,
    event: Option<EventId>,
    read: ical::ReadObject,
    window: (i64, i64),
    organizing: Option<&'a Organizing>,
}

/// Stores `ical` and queues its save (call inside a transaction); the user's own event is
/// readied first, with the mail to its attendees waiting with the save. Returns the event and
/// whether mail waits with it.
fn store_and_queue(
    store: &Store,
    saving: Saving<'_>,
    ical: String,
) -> Result<(EventId, bool), Error> {
    let calendar = saving.calendar;
    let (remote_id, version, existing) = match saving.event {
        Some(id) => {
            let stored = store.event(id)?;
            if stored.calendar != calendar.id {
                return Err(Error::InvalidEvent(
                    "the event is in another calendar".to_owned(),
                ));
            }
            (stored.remote_id, stored.version, Some(id))
        }
        None => (dav_queue::pending_id(store)?, String::new(), None),
    };
    // The user's own event: the mail that waits with the change (None: none, also none from
    // an earlier change); someone else's: what waits is left alone.
    let (ical, invitations) = match saving.organizing {
        Some(organizing) => {
            let prepared = organizing.prepare(store, (calendar.id, existing), ical, true)?;
            (prepared.text, Some(prepared.invitations))
        }
        None => (ical, None),
    };
    let title = summary_of(&ical);
    let new = NewEvent {
        remote_id,
        version,
        ical,
        uid: saving.read.uid,
        window: saving.window,
        occurrences: saving.read.occurrences,
    };
    let id = match existing {
        Some(id) => {
            store.update_event(id, &new)?;
            id
        }
        None => store.insert_event(calendar.id, &new)?,
    };
    dav_queue::queue_save(store, &calendar.account, Item::Event(id), &title, None)?;
    let mailed = invitations
        .as_ref()
        .and_then(Option::as_ref)
        .is_some_and(|invitations| !invitations.mail.is_empty());
    if let Some(invitations) = invitations {
        dav_queue::set_invitations(store, Item::Event(id), invitations)?;
    }
    Ok((id, mailed))
}

/// The calendar of a DAV account (as the user set it up, see [`Overrides::apply`]), if
/// Hermod may change it: the server lets the user, and the user did not make it read-only here.
pub(crate) fn writable_calendar(
    store: &Store,
    calendar: CalendarId,
    overrides: &Overrides,
) -> Result<StoredCalendar, Error> {
    let calendar = overrides.apply(store.calendar(calendar)?);
    if !overrides.has_account(&calendar.account) {
        return Err(Error::UnknownAccount(calendar.account.to_string()));
    }
    if calendar.read_only {
        return Err(Error::DavChange(format!(
            "The calendar “{}” is read-only {}, so its events cannot be changed.",
            calendar
                .display_name
                .as_deref()
                .unwrap_or(&calendar.remote_id),
            read_only_where(overrides.read_only_here(&calendar))
        )));
    }
    Ok(calendar)
}

/// The event's title for the list of waiting changes.
pub(crate) fn summary_of(text: &str) -> String {
    ICalendar::parse(text)
        .ok()
        .and_then(|calendar| {
            let event = imip::master(&calendar)?;
            ical::text(event, &ICalendarProperty::Summary)
        })
        .filter(|summary| !summary.trim().is_empty())
        .unwrap_or_else(|| "Event".to_owned())
}

/// The calendar (as the server lists it) as Hermod shows it, with the user's settings of it in
/// `choices` ([`crate::calendar_overrides::effective`]).
pub(crate) fn calendar_summary(
    calendar: StoredCalendar,
    choices: &crate::config::DavCollections,
) -> CalendarSummary {
    let calendar = crate::calendar_overrides::effective(choices, calendar);
    CalendarSummary {
        id: calendar.id.0,
        default: crate::dav_collections::is_default(
            choices,
            hermod_protocol::DavCollectionKind::Calendar,
            &calendar.remote_id,
            calendar.read_only,
        ),
        account: calendar.account.to_string(),
        name: calendar.display_name.unwrap_or(calendar.remote_id),
        color: calendar.color,
        event_count: calendar.event_count,
        read_only: calendar.read_only,
    }
}

fn agenda_item(entry: AgendaEntry) -> AgendaItem {
    let occurrence = entry.occurrence;
    AgendaItem {
        event: entry.event.0,
        calendar: entry.calendar.0,
        calendar_name: entry.calendar_name.unwrap_or_default(),
        color: entry.color,
        start: occurrence.start,
        end: occurrence.end,
        floating: occurrence.floating,
        all_day: occurrence.all_day,
        status: match occurrence.status.as_deref() {
            Some("CANCELLED") => EventStatus::Cancelled,
            Some("TENTATIVE") => EventStatus::Tentative,
            _ => EventStatus::Confirmed,
        },
        summary: occurrence.summary,
        location: occurrence.location,
    }
}
