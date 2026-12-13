//! Calendars, their events (raw iCalendar per calendar object) and the events' occurrences in
//! an expansion window, indexed for the agenda. Remote ids, versions and sync tokens are the
//! backend's opaque strings. The store does not read iCalendar: the caller expands events and
//! passes the occurrences.

use crate::{Error, Store};
use hermod_core::AccountId;
use hermod_core::calendar::{CalendarId, EventId};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashMap;

/// A calendar as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCalendar {
    pub id: CalendarId,
    pub account: AccountId,
    pub remote_id: String,
    pub display_name: Option<String>,
    /// `#rrggbb`.
    pub color: Option<String>,
    pub sync_token: Option<String>,
    pub event_count: u64,
    /// The server lets the user read but not change its events.
    pub read_only: bool,
}

/// One occurrence of an event. Times are seconds: UTC instants, or with `floating` the
/// wall-clock time read as if it were UTC (floating times and all-day dates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub start: i64,
    pub end: i64,
    pub floating: bool,
    pub all_day: bool,
    pub summary: Option<String>,
    pub location: Option<String>,
    pub status: Option<String>,
}

/// An event to store (or to replace the stored one with the same remote id), with its
/// occurrences in `window` (UTC seconds, start inclusive, end exclusive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    pub remote_id: String,
    pub version: String,
    pub ical: String,
    pub uid: Option<String>,
    pub window: (i64, i64),
    pub occurrences: Vec<Occurrence>,
}

/// A stored event (a calendar object).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEvent {
    pub id: EventId,
    pub calendar: CalendarId,
    pub remote_id: String,
    pub version: String,
    pub ical: String,
    pub uid: Option<String>,
}

/// The changes of one calendar from one sync step, stored in one transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventChanges {
    pub upserts: Vec<NewEvent>,
    /// Remote ids of events gone on the server.
    pub removals: Vec<String>,
}

/// The time range of an agenda query, as UTC instants and as wall-clock seconds (for floating
/// occurrences); both half-open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgendaRange {
    pub utc: (i64, i64),
    pub local: (i64, i64),
}

/// An occurrence in the agenda, with its event and calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgendaEntry {
    pub event: EventId,
    pub calendar: CalendarId,
    pub account: AccountId,
    pub calendar_name: Option<String>,
    pub color: Option<String>,
    pub occurrence: Occurrence,
}

impl Store {
    /// Creates the calendar `remote_id` of `account` or updates its name and color (`#rrggbb`
    /// or None); returns its id.
    pub fn upsert_calendar(
        &self,
        account: &AccountId,
        remote_id: &str,
        display_name: Option<&str>,
        color: Option<&str>,
    ) -> Result<CalendarId, Error> {
        let id = self.connection.query_row(
            "INSERT INTO calendars (account_id, remote_id, display_name, color)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (account_id, remote_id) DO UPDATE SET
                 display_name = excluded.display_name, color = excluded.color
             RETURNING id",
            params![account.to_string(), remote_id, display_name, color],
            |row| row.get(0),
        )?;
        Ok(CalendarId(id))
    }

    /// Whether the server lets the user change the calendar's events.
    pub fn set_calendar_read_only(
        &self,
        calendar: CalendarId,
        read_only: bool,
    ) -> Result<(), Error> {
        self.connection.execute(
            "UPDATE calendars SET read_only = ?2 WHERE id = ?1",
            params![calendar.0, read_only],
        )?;
        Ok(())
    }

    /// The calendars of `account`, by name.
    pub fn calendars(&self, account: &AccountId) -> Result<Vec<StoredCalendar>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT calendars.id, calendars.remote_id, calendars.display_name, color, sync_token,
                 COUNT(events.id), read_only
             FROM calendars LEFT JOIN events ON events.calendar_id = calendars.id
             WHERE account_id = ?1 GROUP BY calendars.id
             ORDER BY calendars.display_name COLLATE NOCASE, calendars.remote_id",
        )?;
        let calendars = statement
            .query_map([account.to_string()], |row| {
                Ok(StoredCalendar {
                    id: CalendarId(row.get(0)?),
                    account: account.clone(),
                    remote_id: row.get(1)?,
                    display_name: row.get(2)?,
                    color: row.get(3)?,
                    sync_token: row.get(4)?,
                    event_count: row.get(5)?,
                    read_only: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(calendars)
    }

    pub fn calendar(&self, id: CalendarId) -> Result<StoredCalendar, Error> {
        let account: String = self
            .connection
            .query_row(
                "SELECT account_id FROM calendars WHERE id = ?1",
                [id.0],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::UnknownCalendar(id))?;
        let account = AccountId::new(account).map_err(|_| Error::UnknownCalendar(id))?;
        self.calendars(&account)?
            .into_iter()
            .find(|calendar| calendar.id == id)
            .ok_or(Error::UnknownCalendar(id))
    }

    /// Deletes the calendars of `account` whose remote ids are not in `kept` (gone on the
    /// server, or no longer synced) with their events; returns how many.
    pub fn remove_calendars_except(
        &mut self,
        account: &AccountId,
        kept: &[String],
    ) -> Result<usize, Error> {
        let stored = self.calendars(account)?;
        let transaction = self.connection.transaction()?;
        let mut removed = 0;
        for calendar in stored
            .iter()
            .filter(|calendar| !kept.contains(&calendar.remote_id))
        {
            removed +=
                transaction.execute("DELETE FROM calendars WHERE id = ?1", [calendar.id.0])?;
        }
        transaction.commit()?;
        Ok(removed)
    }

    /// Where the next sync of the calendar continues (None: list everything again).
    pub fn set_calendar_sync_token(
        &self,
        calendar: CalendarId,
        token: Option<&str>,
    ) -> Result<(), Error> {
        let updated = self.connection.execute(
            "UPDATE calendars SET sync_token = ?2 WHERE id = ?1",
            params![calendar.0, token],
        )?;
        if updated == 0 {
            return Err(Error::UnknownCalendar(calendar));
        }
        Ok(())
    }

    /// The stored version of each event of the calendar, by remote id.
    pub fn event_versions(&self, calendar: CalendarId) -> Result<HashMap<String, String>, Error> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT remote_id, version FROM events WHERE calendar_id = ?1")?;
        let versions = statement
            .query_map([calendar.0], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<HashMap<_, _>, _>>()?;
        Ok(versions)
    }

    /// Stores the changes in one transaction; returns the ids of the upserted events.
    pub fn apply_event_changes(
        &mut self,
        calendar: CalendarId,
        changes: &EventChanges,
    ) -> Result<Vec<EventId>, Error> {
        let transaction = self.connection.transaction()?;
        for remote_id in &changes.removals {
            transaction.execute(
                "DELETE FROM events WHERE calendar_id = ?1 AND remote_id = ?2",
                params![calendar.0, remote_id],
            )?;
        }
        let ids = changes
            .upserts
            .iter()
            .map(|event| upsert_event(&transaction, calendar, event))
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit()?;
        Ok(ids)
    }

    pub fn event(&self, id: EventId) -> Result<StoredEvent, Error> {
        self.connection
            .query_row(
                &format!("SELECT {EVENT_COLUMNS} FROM events WHERE id = ?1"),
                [id.0],
                stored_event,
            )
            .optional()?
            .ok_or(Error::UnknownEvent(id))
    }

    /// The stored event with this remote id in the calendar.
    pub fn event_by_remote_id(
        &self,
        calendar: CalendarId,
        remote_id: &str,
    ) -> Result<Option<EventId>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT id FROM events WHERE calendar_id = ?1 AND remote_id = ?2",
                params![calendar.0, remote_id],
                |row| row.get(0).map(EventId),
            )
            .optional()?)
    }

    /// The stored events with this UID, in every calendar of every account.
    pub fn events_by_uid(&self, uid: &str) -> Result<Vec<StoredEvent>, Error> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS} FROM events WHERE uid = ?1 ORDER BY id"
        ))?;
        let events = statement
            .query_map([uid], stored_event)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(events)
    }

    /// Events whose occurrences were expanded for a window ending before `end` (UTC seconds):
    /// their ids and iCalendar, to expand them again.
    pub fn events_expanded_before(&self, end: i64) -> Result<Vec<(EventId, String)>, Error> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT id, ical FROM events WHERE window_end < ?1")?;
        let events = statement
            .query_map([end], |row| Ok((EventId(row.get(0)?), row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(events)
    }

    /// The events with an alarm (a VALARM in their iCalendar) and an occurrence overlapping
    /// `range` (floating occurrences by their wall-clock time in `range.local`), by id: those
    /// whose reminders may come due around now.
    pub fn events_with_alarms(&self, range: AgendaRange) -> Result<Vec<StoredEvent>, Error> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS} FROM events
             WHERE id IN (SELECT event_id FROM occurrences
                     WHERE (floating = 0 AND end >= ?1 AND start < ?2)
                        OR (floating = 1 AND end >= ?3 AND start < ?4))
                 AND ical LIKE '%BEGIN:VALARM%'
             ORDER BY id"
        ))?;
        let events = statement
            .query_map(
                params![range.utc.0, range.utc.1, range.local.0, range.local.1],
                stored_event,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(events)
    }

    /// Replaces the occurrences of a stored event with those of a new `window`.
    pub fn replace_occurrences(
        &mut self,
        event: EventId,
        window: (i64, i64),
        occurrences: &[Occurrence],
    ) -> Result<(), Error> {
        let transaction = self.connection.transaction()?;
        let updated = transaction.execute(
            "UPDATE events SET window_start = ?2, window_end = ?3 WHERE id = ?1",
            params![event.0, window.0, window.1],
        )?;
        if updated == 0 {
            return Err(Error::UnknownEvent(event));
        }
        insert_occurrences(&transaction, event.0, occurrences)?;
        transaction.commit()?;
        Ok(())
    }

    /// Stores a new event in the calendar (e.g. one made here, not yet on the server); runs in
    /// the caller's transaction if there is one.
    pub fn insert_event(&self, calendar: CalendarId, event: &NewEvent) -> Result<EventId, Error> {
        self.in_transaction(|store| upsert_event(&store.connection, calendar, event))
    }

    /// Replaces the stored event `id` in place (its id stays) with its occurrences; runs in
    /// the caller's transaction if there is one.
    pub fn update_event(&self, id: EventId, event: &NewEvent) -> Result<(), Error> {
        self.in_transaction(|store| {
            let updated = store.connection.execute(
                "UPDATE events SET remote_id = ?2, version = ?3, ical = ?4, uid = ?5,
                     window_start = ?6, window_end = ?7
                 WHERE id = ?1",
                params![
                    id.0,
                    event.remote_id,
                    event.version,
                    event.ical,
                    event.uid,
                    event.window.0,
                    event.window.1
                ],
            )?;
            if updated == 0 {
                return Err(Error::UnknownEvent(id));
            }
            insert_occurrences(&store.connection, id.0, &event.occurrences)
        })
    }

    /// Deletes an event (after it was deleted on the server).
    pub fn remove_event(&self, id: EventId) -> Result<(), Error> {
        self.connection
            .execute("DELETE FROM events WHERE id = ?1", [id.0])?;
        Ok(())
    }

    /// The occurrences overlapping `range` in every calendar (one without duration counts at
    /// its start), by start; at most `limit`.
    pub fn agenda(&self, range: AgendaRange, limit: usize) -> Result<Vec<AgendaEntry>, Error> {
        let mut statement = self.connection.prepare_cached(
            "SELECT events.id, calendars.id, calendars.account_id, calendars.display_name,
                 calendars.color, start, end, floating, all_day, summary, location, status
             FROM occurrences
             JOIN events ON events.id = occurrences.event_id
             JOIN calendars ON calendars.id = events.calendar_id
             WHERE (floating = 0 AND start < ?2 AND (end > ?1 OR (end = start AND start >= ?1)))
                OR (floating = 1 AND start < ?4 AND (end > ?3 OR (end = start AND start >= ?3)))
             ORDER BY CASE floating WHEN 0 THEN start ELSE start - ?5 END, all_day DESC,
                 summary COLLATE NOCASE
             LIMIT ?6",
        )?;
        // Floating times sort among the others by their wall-clock time in the range's zone.
        let offset = range.local.0 - range.utc.0;
        let entries = statement
            .query_map(
                params![
                    range.utc.0,
                    range.utc.1,
                    range.local.0,
                    range.local.1,
                    offset,
                    limit
                ],
                agenda_entry,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(entries)
    }
}

const EVENT_COLUMNS: &str = "id, calendar_id, remote_id, version, ical, uid";

fn stored_event(row: &Row<'_>) -> rusqlite::Result<StoredEvent> {
    Ok(StoredEvent {
        id: EventId(row.get(0)?),
        calendar: CalendarId(row.get(1)?),
        remote_id: row.get(2)?,
        version: row.get(3)?,
        ical: row.get(4)?,
        uid: row.get(5)?,
    })
}

fn agenda_entry(row: &Row<'_>) -> rusqlite::Result<AgendaEntry> {
    let account: String = row.get(2)?;
    Ok(AgendaEntry {
        event: EventId(row.get(0)?),
        calendar: CalendarId(row.get(1)?),
        account: AccountId::new(account).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, error.into())
        })?,
        calendar_name: row.get(3)?,
        color: row.get(4)?,
        occurrence: Occurrence {
            start: row.get(5)?,
            end: row.get(6)?,
            floating: row.get(7)?,
            all_day: row.get(8)?,
            summary: row.get(9)?,
            location: row.get(10)?,
            status: row.get(11)?,
        },
    })
}

/// Inserts or replaces the event with its occurrences.
fn upsert_event(
    transaction: &Connection,
    calendar: CalendarId,
    event: &NewEvent,
) -> Result<EventId, Error> {
    let id: i64 = transaction
        .prepare_cached(
            "INSERT INTO events
                 (calendar_id, remote_id, version, ical, uid, window_start, window_end)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (calendar_id, remote_id) DO UPDATE SET version = excluded.version,
                 ical = excluded.ical, uid = excluded.uid,
                 window_start = excluded.window_start, window_end = excluded.window_end
             RETURNING id",
        )?
        .query_row(
            params![
                calendar.0,
                event.remote_id,
                event.version,
                event.ical,
                event.uid,
                event.window.0,
                event.window.1
            ],
            |row| row.get(0),
        )?;
    insert_occurrences(transaction, id, &event.occurrences)?;
    Ok(EventId(id))
}

/// Replaces the occurrences of the event `id`.
fn insert_occurrences(
    transaction: &Connection,
    id: i64,
    occurrences: &[Occurrence],
) -> Result<(), Error> {
    transaction
        .prepare_cached("DELETE FROM occurrences WHERE event_id = ?1")?
        .execute([id])?;
    let mut insert = transaction.prepare_cached(
        "INSERT INTO occurrences
             (event_id, start, end, floating, all_day, summary, location, status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for occurrence in occurrences {
        insert.execute(params![
            id,
            occurrence.start,
            occurrence.end,
            occurrence.floating,
            occurrence.all_day,
            occurrence.summary,
            occurrence.location,
            occurrence.status
        ])?;
    }
    Ok(())
}
