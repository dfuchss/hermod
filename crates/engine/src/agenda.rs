//! The engine façade for calendars: the synced calendars, the agenda, and saving or deleting
//! events (on the server, guarded by the stored version).

use crate::connector::Connector;
use crate::dav_actor::DavCommand;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::calendar::{CalendarId, EventId};
use hermod_protocol::{AgendaItem, AgendaQuery, CalendarSummary, EventStatus};
use hermod_store::{AgendaEntry, AgendaRange, StoredCalendar, StoredEvent};
use tokio::sync::oneshot;

/// Occurrences one agenda query returns at most.
const AGENDA_LIMIT: usize = 5_000;

impl<C: Connector> Engine<C> {
    /// The synced calendars of every DAV account.
    pub async fn calendars(&self) -> Result<Vec<CalendarSummary>, Error> {
        let accounts = self.dav_account_ids();
        self.store
            .run(move |store| {
                let mut calendars = Vec::new();
                for account in &accounts {
                    calendars.extend(store.calendars(account)?.into_iter().map(calendar_summary));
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
        let entries = self
            .store
            .run(move |store| store.agenda(range, AGENDA_LIMIT))
            .await?;
        Ok(entries.into_iter().map(agenda_item).collect())
    }

    /// The stored event (its iCalendar as the server has it).
    pub async fn event(&self, event: EventId) -> Result<StoredEvent, Error> {
        self.store.run(move |store| store.event(event)).await
    }

    /// Creates an event from the iCalendar object `ical` in the calendar (`event` None) or
    /// replaces the stored event, on the server first. The server's copy must still be the
    /// stored version, else this fails with a conflict (sync, then try again).
    pub async fn save_event(
        &self,
        calendar: CalendarId,
        event: Option<EventId>,
        ical: String,
    ) -> Result<EventId, Error> {
        let (calendar, event) = self
            .store
            .run(move |store| {
                let stored = event.map(|id| store.event(id)).transpose()?;
                Ok((store.calendar(calendar)?, stored))
            })
            .await?;
        if event
            .as_ref()
            .is_some_and(|event| event.calendar != calendar.id)
        {
            return Err(Error::InvalidEvent(
                "the event is in another calendar".to_owned(),
            ));
        }
        let account = calendar.account.clone();
        let (reply, response) = oneshot::channel();
        let command = DavCommand::SaveEvent {
            calendar,
            event,
            ical,
            reply,
        };
        self.send_dav_command(&account, command).await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }

    /// Deletes the event on the server (if it is still the stored version, else this fails
    /// with a conflict) and here.
    pub async fn delete_event(&self, event: EventId) -> Result<(), Error> {
        let (calendar, event) = self
            .store
            .run(move |store| {
                let event = store.event(event)?;
                Ok((store.calendar(event.calendar)?, event))
            })
            .await?;
        let account = calendar.account.clone();
        let (reply, response) = oneshot::channel();
        let command = DavCommand::DeleteEvent {
            calendar,
            event,
            reply,
        };
        self.send_dav_command(&account, command).await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }
}

pub(crate) fn calendar_summary(calendar: StoredCalendar) -> CalendarSummary {
    CalendarSummary {
        id: calendar.id.0,
        account: calendar.account.to_string(),
        name: calendar.display_name.unwrap_or(calendar.remote_id),
        color: calendar.color,
        event_count: calendar.event_count,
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
