//! Calendars of a [`CalDavBackend`].

use crate::backend::{CalDavBackend, display_name, is_read_only, property, timed};
use crate::error::from_webdav;
use hermod_core::calendar::{CalendarBackend, InvitationAnswer, RemoteCalendar, Responded};
use hermod_core::collections::{BackendError, CollectionBackend};
use libdav::caldav::{CalendarComponent, FindCalendars, GetSupportedComponents};
use libdav::names;

impl CalDavBackend {
    /// Whether the calendar may hold events: its `supported-calendar-component-set` lists
    /// VEVENT, or it has none (RFC 4791, 5.2.3: then any component is allowed). A server that
    /// cannot answer is taken at its word that it is a calendar.
    async fn has_events(&self, href: &str) -> Result<bool, BackendError> {
        match timed(self.client.request(GetSupportedComponents::new(href))).await? {
            Ok(response) => Ok(response.components.is_empty()
                || response.components.contains(&CalendarComponent::VEvent)),
            Err(error) => match from_webdav(error) {
                BackendError::Unauthorized => Err(BackendError::Unauthorized),
                BackendError::Unavailable(reason) => Err(BackendError::Unavailable(reason)),
                _ => Ok(true),
            },
        }
    }
}

impl CalendarBackend for CalDavBackend {
    async fn calendars(&mut self) -> Result<Vec<RemoteCalendar>, BackendError> {
        let mut calendars: Vec<RemoteCalendar> = Vec::new();
        for home in self.home_sets().await? {
            let found = timed(self.client.request(FindCalendars::new(home.path())))
                .await?
                .map_err(from_webdav)?
                .calendars;
            let read_only = self.read_only_collections(home.path()).await?;
            for collection in found {
                if calendars.iter().any(|known| known.id == collection.href) {
                    continue;
                }
                let has_events = self.has_events(&collection.href).await?;
                self.sync_support
                    .insert(collection.href.clone(), collection.supports_sync);
                calendars.push(RemoteCalendar {
                    display_name: display_name(&collection.properties),
                    color: property(&collection.properties, &names::CALENDAR_COLOUR),
                    has_events,
                    read_only: is_read_only(&read_only, &collection.href),
                    id: collection.href,
                });
            }
        }
        Ok(calendars)
    }

    /// iTIP over iMIP: the user's copy is PUT (guarded like any change), and the reply is left
    /// to the caller to mail. The copy keeps SCHEDULE-AGENT=CLIENT on the organizer, so a
    /// scheduling server (RFC 6638) does not send a reply of its own.
    async fn respond(&mut self, answer: &InvitationAnswer<'_>) -> Result<Responded, BackendError> {
        let item = match (answer.copy, answer.item) {
            (Some(copy), Some(item)) => Some(self.update(answer.collection, item, copy).await?),
            (Some(copy), None) => Some(self.create(answer.collection, answer.name, copy).await?),
            (None, _) => None,
        };
        Ok(Responded {
            item,
            reply_by_mail: Some(answer.reply.to_owned()),
        })
    }
}
