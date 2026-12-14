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
    /// The server lets the user read but not change it.
    pub read_only: bool,
    /// New events go here (the default the user chose; it is synced and writable).
    #[serde(default)]
    pub default: bool,
}

/// A calendar of a DAV account as the accounts file names it: by the account and the
/// calendar's URL (compared as `collection_key` does), not by a display name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCalendar {
    /// The DAV account.
    pub account: String,
    /// The calendar's URL or path as the server lists it.
    pub href: String,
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

/// An alarm (VALARM) of an event occurrence that came due: what its notification shows. The
/// `local_*` times are wall-clock seconds of the local zone read as if UTC, as the engine saw
/// them when the alarm came due.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventReminder {
    pub event: i64,
    pub summary: Option<String>,
    pub location: Option<String>,
    /// Whole days (`local_start` and `local_end` are midnights).
    pub all_day: bool,
    /// Seconds from now to the start; negative once it has begun.
    pub starts_in: i64,
    pub local_now: i64,
    pub local_start: i64,
    pub local_end: i64,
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
    /// Acting on it would change the event in the user's calendars, but Hermod can't verify the
    /// message came from the organizer (for a reply: the answering attendee): its `From` is
    /// not that address, or its domain is not authenticated. Acting needs an explicit override.
    pub unverified: bool,
    /// Other events at the same time.
    pub conflicts: Vec<AgendaItem>,
    /// The calendar the mail account chose for invitations, if it exists, is synced and can
    /// be written: where a new event goes unless the user picks another (None: the default).
    #[serde(default)]
    pub target_calendar: Option<i64>,
    /// The calendars (ids) whose server sends the user's answer itself (RFC 6638): for a
    /// stored event at most its calendar (none if it is read-only), else each writable one a
    /// new copy could go to. Hermod mails
    /// the answer for any other, and a decline of an event that is not stored always.
    #[serde(default)]
    pub server_answers: Vec<i64>,
}

/// How often a repeating event repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Frequency {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// When a repeating event stops.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind", content = "value")]
pub enum RepeatEnd {
    #[default]
    Never,
    /// After this local day (`YYYY-MM-DD`), inclusive.
    Until(String),
    /// After this many occurrences.
    Count(u32),
}

/// The recurrence rule the editor offers (RRULE); other rules are shown but kept as they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repeat {
    pub frequency: Frequency,
    /// Every `interval` days, weeks, months or years (at least 1).
    pub interval: u32,
    /// Weekly: the days, 0 = Monday … 6 = Sunday; empty: the start's weekday.
    pub weekdays: Vec<u8>,
    pub end: RepeatEnd,
}

/// The fields of an event the app edits; everything else in the iCalendar object is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventDraft {
    pub calendar: i64,
    pub summary: String,
    pub location: String,
    pub description: String,
    pub all_day: bool,
    /// Wall-clock `YYYY-MM-DDTHH:MM` in `time_zone`, or for all-day events the first day
    /// `YYYY-MM-DD`.
    pub start: String,
    /// Wall-clock end, or for all-day events the last day (inclusive).
    pub end: String,
    /// IANA name of the zone of a timed event (stored as TZID); None: floating time.
    pub time_zone: Option<String>,
    /// None: it does not repeat.
    pub repeat: Option<Repeat>,
    /// The series repeats by a rule the editor cannot show (kept unless `repeat` is set).
    pub custom_repeat: bool,
    /// A display alarm this many minutes before the start; None: no alarm (other alarms are
    /// kept).
    pub reminder_minutes: Option<u32>,
    /// The people invited (ATTENDEE), the same for every event of a series; the user's own
    /// event with others here gets them invitations by mail. Their answers are kept.
    #[serde(default)]
    pub attendees: Vec<Person>,
}

/// The mail a change of the user's own event with attendees sends once the server has it
/// (iTIP over iMIP: RFC 5546, RFC 6047), for the user to confirm first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationPlan {
    /// Who the mail comes from (the organizer); None if nothing is sent.
    pub from: Option<Person>,
    /// Attendees who get their first invitation.
    pub invited: Vec<Person>,
    /// Attendees invited before who get the changed event.
    pub updated: Vec<Person>,
    /// Attendees removed (or all of them, when the event is deleted) who get a cancellation.
    pub cancelled: Vec<Person>,
    /// The calendar server delivers them (it schedules itself, RFC 6638); else Hermod mails
    /// them from `from`.
    #[serde(default)]
    pub by_server: bool,
    /// The calendar server schedules, but not for `from` (not one of the user's addresses
    /// there), so Hermod mails them.
    #[serde(default)]
    pub organizer_unknown: bool,
    /// The calendar is on Google, which sends them itself as the calendar's owner (whoever
    /// `from` would be) and cannot leave them to Hermod.
    #[serde(default)]
    pub as_calendar_owner: bool,
}

impl InvitationPlan {
    /// Whether anyone is told (by Hermod's mail or by the server).
    #[must_use]
    pub fn sends(&self) -> bool {
        !(self.invited.is_empty() && self.updated.is_empty() && self.cancelled.is_empty())
    }
}

/// One occurrence of an event, as the agenda lists it (`AgendaItem::start` and `floating`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OccurrenceRef {
    pub start: i64,
    pub floating: bool,
}

/// An attendee of an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attendee {
    pub person: Person,
    pub participation: Participation,
}

/// A stored event (or one occurrence of it) with what the editor needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventDetails {
    pub event: i64,
    pub calendar_name: String,
    /// The fields of the series, or of the occurrence asked for.
    pub draft: EventDraft,
    /// The event repeats.
    pub recurring: bool,
    /// The occurrence asked for is changed from the series (it has an override).
    pub changed_occurrence: bool,
    pub organizer: Option<Person>,
    pub attendees: Vec<Attendee>,
    /// The user's PARTSTAT, if they are an attendee and someone else organizes it.
    pub my_participation: Option<Participation>,
    /// Why the user cannot change it (a read-only calendar, someone else's invitation, or
    /// attendees Hermod cannot notify yet); None: they can.
    pub locked: Option<String>,
    /// A change waits to be saved on the server (offline, or a conflict to resolve).
    pub pending: bool,
    /// Who sends the user's answer to this invitation.
    #[serde(default)]
    pub answered_by: AnswerSender,
}

/// Who sends the user's answer to an invitation to the organizer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AnswerSender {
    /// Hermod, by mail (iMIP).
    #[default]
    Hermod,
    /// The calendar server (RFC 6638), from the user's copy in the calendar.
    Server,
    /// The event's calendar is read-only: only a decline can be sent, by Hermod (mail), and
    /// the copy stays as it is.
    DeclineOnly,
}
