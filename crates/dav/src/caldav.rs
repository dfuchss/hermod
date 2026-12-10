//! Calendars of a [`CalDavBackend`].

use crate::backend::{CalDavBackend, display_name, property, timed};
use crate::error::from_webdav;
use hermod_core::calendar::{CalendarBackend, RemoteCalendar};
use hermod_core::collections::BackendError;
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
                    id: collection.href,
                });
            }
        }
        Ok(calendars)
    }
}
