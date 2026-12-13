//! Calendars of a [`CalDavBackend`].

use crate::backend::{CalDavBackend, display_name, is_read_only, property, timed};
use crate::error::from_webdav;
use hermod_core::calendar::{
    CalendarBackend, InvitationAnswer, RemoteCalendar, Responded, Scheduling,
};
use hermod_core::collections::{BackendError, CollectionBackend, ItemVersion};
use http::Uri;
use libdav::caldav::{CalendarComponent, FindCalendars, GetSupportedComponents, GetUserAddressSet};
use libdav::names;

/// The compliance class of a server that schedules itself (RFC 6638, 2.1).
const AUTO_SCHEDULE: &str = "calendar-auto-schedule";

/// The email address of a `mailto:` calendar address, lowercase; None for other kinds (a
/// principal URL, `urn:uuid:`).
fn mailto(address: &str) -> Option<String> {
    let address = address.trim();
    let (scheme, rest) = address.split_once(':')?;
    let email = rest.trim().to_ascii_lowercase();
    (scheme.eq_ignore_ascii_case("mailto") && email.contains('@')).then_some(email)
}

/// Whether `url` is on Google's CalDAV servers (see [`is_google`]).
#[must_use]
pub fn is_google_url(url: &str) -> bool {
    crate::normalized_url(url)
        .parse::<Uri>()
        .is_ok_and(|uri| is_google(&uri))
}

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
    /// Whether the server schedules (Google always does; others say so in the `DAV` header of
    /// the calendar home) and the user's calendar addresses there. Best effort: None if the
    /// server did not answer, so that what was found before stays.
    async fn find_scheduling(&self, homes: &[Uri]) -> Option<Scheduling> {
        let google = homes.iter().any(|home| is_google(&self.absolute(home)));
        let server = if google {
            true
        } else {
            self.compliance(homes.first()?)
                .await?
                .iter()
                .any(|class| class == AUTO_SCHEDULE)
        };
        if !server {
            return Some(Scheduling::default());
        }
        let principal = self.current_principal().await?;
        let addresses = timed(self.client.request(GetUserAddressSet::new(&principal)))
            .await
            .ok()?
            .ok()?
            .addresses;
        Some(Scheduling {
            server,
            addresses: addresses
                .iter()
                .filter_map(|address| mailto(address))
                .collect(),
        })
    }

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
        self.scheduling = self.find_scheduling(&homes).await;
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

    fn scheduling(&self) -> Option<Scheduling> {
        self.scheduling.clone()
    }

    /// iTIP over iMIP: the user's copy is PUT (guarded like any change), and the reply is left
    /// to the caller to mail. A copy with SCHEDULE-AGENT=CLIENT on the organizer keeps a
    /// scheduling server (RFC 6638) from sending a reply of its own; without it, the server
    /// sends the reply, and the caller mails none. A new copy for the server to answer from is
    /// created unanswered first, then answered (see [`InvitationAnswer::unanswered`]).
    async fn respond(&mut self, answer: &InvitationAnswer<'_>) -> Result<Responded, BackendError> {
        let item = match (answer.copy, answer.item) {
            (Some(copy), Some(item)) => Some(self.update(answer.collection, item, copy).await?),
            (Some(copy), None) => {
                let first = answer.unanswered.unwrap_or(copy);
                let created = self.create(answer.collection, answer.name, first).await?;
                if answer.unanswered.is_none() {
                    Some(created)
                } else {
                    let item = ItemVersion {
                        id: created.id.clone(),
                        version: created.version.clone(),
                    };
                    match self.update(answer.collection, &item, copy).await {
                        Ok(answered) => Some(answered),
                        // The copy is there, unanswered: the caller keeps it, so that answering
                        // again simply answers it.
                        Err(_) => {
                            return Ok(Responded {
                                item: Some(created),
                                reply_by_mail: None,
                                unanswered_only: true,
                            });
                        }
                    }
                }
            }
            (None, _) => None,
        };
        Ok(Responded {
            item,
            reply_by_mail: Some(answer.reply.to_owned()),
            unanswered_only: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{is_google, is_google_url, mailto};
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
        assert!(is_google_url("apidata.googleusercontent.com/caldav/v2/"));
    }

    #[test]
    fn only_mail_addresses_count_as_calendar_addresses() {
        assert_eq!(
            mailto(" MAILTO:Ada@Example.org "),
            Some("ada@example.org".to_owned())
        );
        assert_eq!(mailto("/remote.php/dav/principals/users/ada/"), None);
        assert_eq!(mailto("urn:uuid:1234"), None);
    }
}
