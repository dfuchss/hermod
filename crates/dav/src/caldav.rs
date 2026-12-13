//! Calendars of a [`CalDavBackend`].

use crate::backend::{CalDavBackend, display_name, is_read_only, property, timed};
use crate::error::from_webdav;
use hermod_core::calendar::{CalendarBackend, InvitationAnswer, RemoteCalendar, Responded};
use hermod_core::collections::{BackendError, CollectionBackend};
use http::Uri;
use libdav::caldav::{CalendarComponent, FindCalendars, GetSupportedComponents};
use libdav::names;

/// The compliance class of a server that schedules itself (RFC 6638, 2.1).
const AUTO_SCHEDULE: &str = "calendar-auto-schedule";

/// Whether `home` is on Google's CalDAV servers, which deliver the invitations of the events
/// they keep themselves (and do not honour SCHEDULE-AGENT=CLIENT), without saying so.
fn is_google(home: &Uri) -> bool {
    home.host().is_some_and(|host| {
        let host = host.to_ascii_lowercase();
        host == "apidata.googleusercontent.com"
            || host == "google.com"
            || host.ends_with(".google.com")
    })
}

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
        let homes = self.home_sets().await?;
        let mut schedules = homes.iter().any(|home| is_google(&self.absolute(home)));
        if let Some(home) = homes.first().filter(|_| !schedules) {
            schedules = self
                .compliance(home)
                .await?
                .iter()
                .any(|class| class == AUTO_SCHEDULE);
        }
        self.server_schedules = Some(schedules);
        for home in homes {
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

    fn server_schedules(&self) -> Option<bool> {
        self.server_schedules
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

#[cfg(test)]
mod tests {
    use super::is_google;
    use http::Uri;

    #[test]
    fn google_is_told_by_its_host() {
        let google = |url: &str| is_google(&url.parse::<Uri>().expect("url"));
        assert!(google(
            "https://apidata.googleusercontent.com/caldav/v2/ada%40example.invalid/events/"
        ));
        assert!(google(
            "https://calendar.google.com/calendar/dav/ada/events/"
        ));
        assert!(!google(
            "https://cloud.example.org/remote.php/dav/calendars/ada/"
        ));
        assert!(!google("https://notgoogle.com/dav/"));
    }
}
