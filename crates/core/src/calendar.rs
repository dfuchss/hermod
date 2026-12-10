//! Calendars behind a backend (see [`crate::collections`]): calendars of iCalendar objects,
//! each one event with its recurrence overrides (RFC 4791 calendar object resources).

use crate::collections::{BackendError, CollectionBackend};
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
}

/// The calendars of an account; their items are iCalendar objects.
pub trait CalendarBackend: CollectionBackend {
    /// The calendars of the account.
    fn calendars(
        &mut self,
    ) -> impl Future<Output = Result<Vec<RemoteCalendar>, BackendError>> + Send;
}
