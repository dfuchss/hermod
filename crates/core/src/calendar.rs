//! Calendars behind a backend (see [`crate::collections`]): calendars of iCalendar objects,
//! each one event with its recurrence overrides (RFC 4791 calendar object resources).

use crate::collections::{BackendError, CollectionBackend, ItemVersion, RemoteItem};
use serde::{Deserialize, Serialize};
use std::future::Future;

/// Store-assigned identifier of a calendar of a DAV account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CalendarId(pub i64);

/// Store-assigned identifier of a stored calendar object (an event with its overrides).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventId(pub i64);

/// A calendar as the backend lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCalendar {
    /// Opaque id of the calendar, stable while it exists.
    pub id: String,
    pub display_name: Option<String>,
    /// The color the server keeps for it, as the server wrote it (e.g. `#0082C9FF`).
    pub color: Option<String>,
    /// Whether it may hold events (VEVENT); a task list (VTODO only) does not.
    pub has_events: bool,
    /// The server lets the user read but not change its events (e.g. a shared calendar).
    pub read_only: bool,
}

/// How a calendar server handles the events the user organizes (RFC 6638).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scheduling {
    /// The server delivers invitations, updates and cancellations itself.
    pub server: bool,
    /// The user's calendar addresses on the server (its `calendar-user-address-set`), as
    /// lowercase email addresses: it schedules only for an ORGANIZER among them.
    pub addresses: Vec<String>,
}

/// The user's answer to an invitation, as [`CalendarBackend::respond`] takes it. The caller
/// has written both the user's copy and the iTIP reply (RFC 5546); the backend decides how the
/// answer reaches the organizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvitationAnswer<'a> {
    /// The calendar the user's copy is kept in.
    pub collection: &'a str,
    /// The stored copy to replace, guarded by its version; None: a new item named `name`.
    pub item: Option<&'a ItemVersion>,
    /// The name of a new item (the event's UID).
    pub name: &'a str,
    /// The user's copy with the answer (iCalendar); None: none is kept (a declined
    /// invitation that is not in the calendar).
    pub copy: Option<&'a str>,
    /// For a new item on a server that sends the answer itself (RFC 6638): `copy` without the
    /// answer (the user's PARTSTAT=NEEDS-ACTION), created first so that the answer reaches the
    /// server as a change. sabre/vobject before 4.5.8 (Nextcloud before 33) replies only to a
    /// changed copy, newer ones also to a new answered one, but none to a new unanswered one,
    /// so either sends exactly one reply.
    pub unanswered: Option<&'a str>,
    /// The iTIP REPLY for the organizer; with a RECURRENCE-ID if it answers one occurrence.
    pub reply: &'a str,
}

/// What [`CalendarBackend::respond`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Responded {
    /// The user's copy as the backend keeps it; None if none was kept.
    pub item: Option<RemoteItem>,
    /// The reply the caller still has to mail to the organizer (iMIP, RFC 6047); None if the
    /// backend delivered the answer itself (e.g. Microsoft Graph's accept and decline calls).
    pub reply_by_mail: Option<String>,
    /// The copy was created unanswered (see [`InvitationAnswer::unanswered`]), but the
    /// answer could not be saved on it: `item` is that unanswered copy, and nothing is sent.
    pub unanswered_only: bool,
}

/// The calendars of an account; their items are iCalendar objects.
pub trait CalendarBackend: CollectionBackend {
    /// The calendars of the account.
    fn calendars(
        &mut self,
    ) -> impl Future<Output = Result<Vec<RemoteCalendar>, BackendError>> + Send;

    /// Answers an invitation: keeps the user's copy (guarded by its version, see
    /// [`CollectionBackend::update`]) and gets the answer to the organizer, or says that the
    /// caller has to mail it.
    fn respond(
        &mut self,
        answer: &InvitationAnswer<'_>,
    ) -> impl Future<Output = Result<Responded, BackendError>> + Send;

    /// Whether the server delivers the invitations, updates and cancellations of events the
    /// user organizes itself (RFC 6638 scheduling), and for which addresses, as the last
    /// [`Self::calendars`] found out; None if it has not asked or got no answer.
    fn scheduling(&self) -> Option<Scheduling> {
        None
    }
}
