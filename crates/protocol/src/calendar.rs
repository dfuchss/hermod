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

/// The iTIP method of an invitation mail (RFC 5546).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InvitationMethod {
    /// An invitation, or an update of one.
    Request,
    /// The organizer cancelled the event.
    Cancel,
    /// An attendee answered an event the user organizes.
    Reply,
}

/// PARTSTAT of an attendee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Participation {
    NeedsAction,
    Accepted,
    Tentative,
    Declined,
    Delegated,
}

/// The user's answer to an invitation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InvitationResponse {
    Accept,
    Tentative,
    Decline,
}

/// What to do with a cancelled event in the calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CancelAction {
    /// Delete it.
    Remove,
    /// Keep it, marked as cancelled.
    MarkCancelled,
}

/// Whether an invitation is about a single event, a series, or one occurrence of a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Recurrence {
    Single,
    /// The event repeats.
    Series,
    /// Only one occurrence of a series is meant (RECURRENCE-ID).
    Occurrence,
}

/// An organizer or attendee.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub name: Option<String>,
    pub email: String,
}

/// When an event takes place (its first occurrence for a series).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTime {
    /// UTC seconds; with `floating` wall-clock seconds read as if UTC.
    pub start: i64,
    pub end: i64,
    pub floating: bool,
    pub all_day: bool,
}

/// The copy of the invited event in one of the user's calendars.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCopy {
    pub event: i64,
    pub calendar: i64,
    pub calendar_name: String,
    pub sequence: i64,
    /// The user's PARTSTAT there (an invitation), or the replying attendee's (a reply).
    pub participation: Option<Participation>,
    pub cancelled: bool,
}

/// A calendar invitation (or cancellation, or reply) found in a message (iMIP, RFC 6047).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invitation {
    pub method: InvitationMethod,
    pub uid: String,
    pub sequence: i64,
    pub summary: Option<String>,
    pub location: Option<String>,
    /// None if the event has no readable time.
    pub time: Option<EventTime>,
    pub recurrence: Recurrence,
    pub organizer: Option<Person>,
    /// The message's sender is not the organizer (for a reply: not the replying attendee).
    /// Shown as a warning: anyone can send an invitation in someone else's name.
    pub sender_mismatch: bool,
    pub sender: Option<String>,
    /// The user's address among the attendees (matched against the account's addresses);
    /// None: the user is not invited and cannot respond.
    pub me: Option<Person>,
    /// The user's PARTSTAT in the invitation.
    pub my_participation: Option<Participation>,
    /// A reply: who answered and how.
    pub replier: Option<Person>,
    pub reply: Option<Participation>,
    /// The event in the user's calendars, if there.
    pub stored: Option<StoredCopy>,
    /// The stored copy is newer than this message (a higher SEQUENCE): acting on it is refused.
    pub outdated: bool,
    /// Other events at the same time.
    pub conflicts: Vec<AgendaItem>,
}
