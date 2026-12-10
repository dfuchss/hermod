//! Calendars, the agenda and invitations (iMIP).

use serde::{Deserialize, Serialize};

/// A synced calendar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSummary {
    pub id: i64,
    /// The DAV account.
    pub account: String,
    pub name: String,
    /// `#rrggbb`, checked.
    pub color: Option<String>,
    pub event_count: u64,
}

/// The time range of an agenda: `start..end` as UTC seconds, and the same range as wall-clock
/// seconds of the viewer's zone read as if UTC (`local_start..local_end`), where floating times
/// and all-day dates are placed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgendaQuery {
    pub start: i64,
    pub end: i64,
    pub local_start: i64,
    pub local_end: i64,
}

/// One occurrence of an event in the agenda.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgendaItem {
    pub event: i64,
    pub calendar: i64,
    pub calendar_name: String,
    pub color: Option<String>,
    /// UTC seconds; with `floating` wall-clock seconds read as if UTC (show them as they are).
    pub start: i64,
    pub end: i64,
    pub floating: bool,
    /// Whole days (`start` and `end` are midnights, `floating`).
    pub all_day: bool,
    pub summary: Option<String>,
    pub location: Option<String>,
    pub status: EventStatus,
}

/// STATUS of an event occurrence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventStatus {
    /// Confirmed, or not given.
    #[default]
    Confirmed,
    Tentative,
    Cancelled,
}
