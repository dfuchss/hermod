//! Reminders of calendar events: the alarms of the synced events (see `alarms.rs` for which
//! count) come due as [`EngineEvent::EventReminders`]; the app shows them as notifications.
//!
//! A [`ReminderScheduler`] reads the events with alarms near now from the store, works out
//! when their alarms are due ("plans", kept per event until its iCalendar changes) and checks
//! them against the clock: at the next due time, and at least every minute, so a jump of the
//! wall clock or a sleep of the machine delays an alarm by a minute at most. It reads the
//! store again after a sync or a local change of the calendars, at least every five minutes
//! (for changes another process made, such as the CLI; the plans of unchanged events stay), and
//! before it shows anything, so a deleted event shows nothing. Floating and all-day times
//! are placed in the local zone at each check, so a change of the time zone applies at once.
//!
//! The store is searched by occurrence: an alarm is found when its occurrence is within
//! [`alarms::MAX_LEAD`] of now. Alarms further from their occurrences (an absolute trigger, or
//! a relative one of weeks) are looked for separately, up to [`alarms::FAR_LEAD`]: once a day,
//! and after a change at most every [`FAR_AFTER_CHANGE`] (one another process made is found
//! within a day).
//!
//! Each alarm of each occurrence is shown once: the shown ones are remembered on disk (see
//! `fired.rs`). An alarm is shown up to [`GRACE`] after it was due; one missed while Hermod
//! was not running (or the machine slept) also later, until its occurrence starts. An alarm
//! that was already past when its event arrived (an event synced from elsewhere, a new
//! account) is not, beyond [`GRACE`]: no flood of old reminders. Of several alarms of one
//! occurrence due at once, only the latest is shown. At most one batch of reminders is
//! announced per [`ANNOUNCE_EVERY`], of at most [`MAX_SHOWN`] (those of the user's own
//! calendars first), so even a calendar made to flood shows a notification a minute. What
//! does not fit is not remembered: it is still due at the next check (and after a restart,
//! by the rules above), and for those of the user's own calendars the last check's time
//! stays before it.

mod alarms;
mod fired;

use crate::connector::Connector;
use crate::engine::Engine;
use alarms::{Moment, Planned, Window};
use chrono::{DateTime, LocalResult, Offset, TimeDelta, TimeZone};
use fired::{Fired, FiredKey};
use hermod_core::calendar::{CalendarId, EventId};
use hermod_protocol::{EngineEvent, EventReminder};
use hermod_store::{AgendaRange, StoredEvent};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

/// The memory of the shown alarms, in the data directory.
pub(crate) const FIRED_FILE: &str = "reminders-fired.json";

const DAY: i64 = 86_400;

/// How long after it was due an alarm is still shown.
pub(crate) const GRACE: i64 = 15 * 60;

/// Alarms due longer ago than this are not looked at: a missed one is shown up to this late.
const LOOKBACK: i64 = DAY;

/// How far ahead of the time they are made plans reach; they are made anew after a day.
const AHEAD: i64 = 2 * DAY;

/// The store is read again at least this often (seconds): changes another process (the CLI)
/// made reach the reminders this late at most.
const REFRESH: i64 = 5 * 60;

/// The longest wait between two checks.
const MAX_WAIT: i64 = 60;

/// The plans of the events of one calendar hold at most this many due times, shared out
/// among its events: to each in turn its time nearest to now. Whoever can write to a calendar
/// can crowd out its reminders, not those of another one.
const MAX_PLANNED_PER_CALENDAR: usize = 1_024;

/// Seconds between two announcements at least.
const ANNOUNCE_EVERY: i64 = 60;

/// Reminders of one announcement at most; the others wait for the next.
const MAX_SHOWN: usize = 64;

/// Events whose alarms may come due far from their occurrences that are followed at most.
const MAX_FAR: usize = 256;

/// Events the search for far alarms plans at most (of those whose text names such an
/// alarm), the user's own calendars first, then a calendar at a time in turn.
const MAX_FAR_EXAMINED: usize = 1_024;

/// After a change the search for far alarms runs again this long after the last at the
/// earliest (seconds); it runs at least once a day.
const FAR_AFTER_CHANGE: i64 = 15 * 60;

/// How often the memory is saved when only its time moved on (seconds).
const SAVE_EVERY: i64 = 5 * 60;

/// The time and the local time zone as the reminders read them; tests bring their own.
pub trait ReminderClock: Send + Sync {
    /// Now, as UTC seconds.
    fn now(&self) -> i64;
    /// The UTC instant of a wall-clock time of the local zone (seconds read as if UTC).
    fn instant_of_local(&self, local: i64) -> i64;
    /// The wall-clock time of the local zone (seconds read as if UTC) at a UTC instant.
    fn local_of_instant(&self, instant: i64) -> i64;
}

/// The system's clock and time zone, read anew each time (a changed zone applies at once).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl ReminderClock for SystemClock {
    fn now(&self) -> i64 {
        crate::calendar::now()
    }

    fn instant_of_local(&self, local: i64) -> i64 {
        instant_in(&chrono::Local, local)
    }

    fn local_of_instant(&self, instant: i64) -> i64 {
        local_in(&chrono::Local, instant)
    }
}

/// The UTC instant of the wall-clock time `local` (seconds read as if UTC) in `zone`: the
/// earlier of a time that exists twice, and a time that does not exist (the hour skipped when
/// daylight saving time begins) moved forward by the gap.
pub fn instant_in<Z: TimeZone>(zone: &Z, local: i64) -> i64 {
    let Some(wall) = DateTime::from_timestamp(local, 0).map(|time| time.naive_utc()) else {
        return local;
    };
    match zone.from_local_datetime(&wall) {
        LocalResult::Single(time) | LocalResult::Ambiguous(time, _) => time.timestamp(),
        // In a gap the offset before it applies.
        LocalResult::None => {
            let before = zone.offset_from_utc_datetime(&(wall - TimeDelta::days(1)));
            local - i64::from(before.fix().local_minus_utc())
        }
    }
}

/// The wall-clock time in `zone` (seconds read as if UTC) at the UTC instant `instant`.
pub fn local_in<Z: TimeZone>(zone: &Z, instant: i64) -> i64 {
    DateTime::from_timestamp(instant, 0).map_or(instant, |time| {
        let offset = zone.offset_from_utc_datetime(&time.naive_utc());
        instant + i64::from(offset.fix().local_minus_utc())
    })
}

/// What the engine keeps for the reminders: where the memory is, and the signal of changed
/// calendars.
#[derive(Debug, Default)]
pub(crate) struct ReminderState {
    file: Option<PathBuf>,
    changed: Notify,
}

impl ReminderState {
    pub(crate) fn new(file: Option<PathBuf>) -> Self {
        Self {
            file,
            changed: Notify::new(),
        }
    }

    /// The events changed here: the scheduler reads them again.
    pub(crate) fn calendars_changed(&self) {
        self.changed.notify_one();
    }
}

/// The alarms of one event near now.
struct Plan {
    /// The hash of the iCalendar the plan was made from.
    hash: u64,
    uid: String,
    /// When it was made (UTC seconds).
    made: i64,
    /// Made for alarms far from their occurrences ([`alarms::planned_far`]).
    far: bool,
    calendar: CalendarId,
    /// Of a calendar the user can change, not a read-only (subscribed or shared) one.
    own: bool,
    /// Cut short by [`MAX_PLANNED_PER_CALENDAR`]: made anew at the next reading.
    truncated: bool,
    planned: Vec<Planned>,
}

/// An alarm due now, not shown yet.
struct Due {
    key: FiredKey,
    event: EventId,
    /// The occurrence's start as a UTC instant.
    start: i64,
    calendar: CalendarId,
    /// Of the user's own calendar ([`Plan::own`]).
    own: bool,
    occurrence: hermod_store::Occurrence,
}

/// Finds the due alarms and announces them; see the module documentation.
pub struct ReminderScheduler<'engine, C: Connector> {
    engine: &'engine Engine<C>,
    clock: Arc<dyn ReminderClock>,
    plans: HashMap<EventId, Plan>,
    /// When the plans were read from the store; None: not yet, or the calendars changed.
    refreshed: Option<i64>,
    fired: Fired,
    /// When the memory was last saved; None: not yet (the first check saves it).
    saved: Option<i64>,
    /// Events with alarms far from their occurrences, due soon: read by id at each refresh,
    /// as their occurrences may be too far off to be found.
    far: HashSet<EventId>,
    /// When [`Self::far`] was found; None: not yet.
    far_found: Option<i64>,
    /// The calendars changed since [`Self::far`] was found.
    far_changed: bool,
    /// Alarms were due that the last check could not announce.
    waiting: bool,
    /// The last reading of the store succeeded: only then do the checks count as having looked
    /// at the alarms. (Alarms a calendar's budget cut off count as looked at: those to come
    /// cannot have been missed, and the past ones are its own flood's loss.)
    read: bool,
    /// When reminders were last announced.
    announced: Option<i64>,
}

impl<C: Connector> Engine<C> {
    /// Announces due reminders of calendar events until the engine is gone, on the system's
    /// clock and time zone.
    pub async fn run_reminders(&self) {
        self.reminder_scheduler(Arc::new(SystemClock)).run().await;
    }

    /// A scheduler of reminders on `clock`; its first check reads the memory of the reminders
    /// shown before.
    pub fn reminder_scheduler(&self, clock: Arc<dyn ReminderClock>) -> ReminderScheduler<'_, C> {
        ReminderScheduler {
            engine: self,
            clock,
            plans: HashMap::new(),
            refreshed: None,
            fired: Fired::unloaded(self.reminders.file.clone()),
            saved: None,
            far: HashSet::new(),
            far_found: None,
            far_changed: false,
            waiting: false,
            read: false,
            announced: None,
        }
    }

    /// The user's addresses (of every account), lowercase: who "me" is among the attendees.
    fn own_calendar_addresses(&self) -> Vec<String> {
        let mut addresses: Vec<String> = self
            .account_configs()
            .iter()
            .flat_map(Self::own_addresses)
            .collect();
        addresses.extend(
            self.dav_accounts
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|account| account.username.trim().to_ascii_lowercase())
                .filter(|address| address.contains('@')),
        );
        addresses.sort_unstable();
        addresses.dedup();
        addresses
    }
}

impl<C: Connector> ReminderScheduler<'_, C> {
    /// Checks until the engine is gone: when the next alarm is due, at least every minute,
    /// and when the calendars change.
    pub async fn run(mut self) {
        let engine = self.engine;
        let mut events = engine.subscribe();
        loop {
            let wait = self.check().await;
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = engine.reminders.changed.notified() => self.changed(),
                received = events.recv() => match received {
                    Ok(event) if !changes_calendars(&event) => {}
                    Ok(_) | Err(RecvError::Lagged(_)) => self.changed(),
                    Err(RecvError::Closed) => return,
                },
            }
        }
    }

    /// The calendars changed: the next check reads them again.
    fn changed(&mut self) {
        self.refreshed = None;
        self.far_changed = true;
    }

    /// Announces the alarms due now that were not shown before (one
    /// [`EngineEvent::EventReminders`]) and returns how long to wait for the next check.
    pub async fn check(&mut self) -> Duration {
        if !self.fired.loaded() {
            self.fired = Fired::load(self.engine.reminders.file.clone()).await;
        }
        let now = self.clock.now();
        let mut fresh = false;
        if self
            .refreshed
            .is_none_or(|refreshed| now - refreshed >= REFRESH || now < refreshed - MAX_WAIT)
        {
            fresh = self.refresh(now).await;
        }
        let mut due = self.due(now);
        if !due.is_empty() && !fresh {
            // Nothing for an event deleted or changed since the plans were made.
            self.refresh(now).await;
            due = self.due(now);
        }
        self.handle(now, due);
        self.save(now).await;
        self.wait(now)
    }

    /// Reads the events with alarms near `now` and makes the plans of those that changed;
    /// false if the store could not be read (the old plans stay).
    async fn refresh(&mut self, now: i64) -> bool {
        let far_age = self.far_found.map_or(i64::MAX, |found| now - found);
        if !(0..DAY).contains(&far_age) || self.far_changed && far_age >= FAR_AFTER_CHANGE {
            self.find_far(now).await;
        }
        let window = Window {
            from: now - LOOKBACK,
            now,
            to: now + AHEAD,
        };
        let Some((events, read_only)) = self.events(window).await else {
            self.read = false;
            return false;
        };
        let calendars: HashMap<EventId, CalendarId> = events
            .iter()
            .map(|event| (event.id, event.calendar))
            .collect();
        let mut kept = HashMap::new();
        let mut stale = Vec::new();
        for event in events {
            let hash = hash_of(&event.ical);
            match self.plans.remove(&event.id) {
                Some(plan)
                    if plan.hash == hash
                        && !plan.truncated
                        && plan.far == self.far.contains(&event.id)
                        && !self.outdated(&plan, now) =>
                {
                    kept.insert(event.id, plan);
                }
                _ => stale.push((event, hash)),
            }
        }
        let me = self.engine.own_calendar_addresses();
        let far = self.far.clone();
        let made = tokio::task::spawn_blocking(move || make_plans(stale, window, &me, &far))
            .await
            .unwrap_or_default();
        kept.extend(made);
        for (id, plan) in &mut kept {
            if let Some(calendar) = calendars.get(id) {
                plan.calendar = *calendar;
                plan.own = !read_only.contains(calendar);
            }
        }
        limit(&mut kept, now);
        self.read = true;
        self.plans = kept;
        self.refreshed = Some(now);
        true
    }

    /// Whether a plan must be made anew: after a day, and when it holds the most due times
    /// an object plans ([`alarms::MAX_PLANNED`]) and all have passed, as there may be more.
    fn outdated(&self, plan: &Plan, now: i64) -> bool {
        let capped = plan.planned.len() >= alarms::MAX_PLANNED;
        now - plan.made >= DAY
            || now < plan.made
            || capped
                && plan
                    .planned
                    .iter()
                    .all(|planned| self.instant(planned.due) <= now)
    }

    /// The events with alarms near `window` and the [`Self::far`] ones, by id, and which of
    /// their calendars are read-only; None if the store could not be read.
    async fn events(&self, window: Window) -> Option<(Vec<StoredEvent>, HashSet<CalendarId>)> {
        let range = range_around(window, alarms::MAX_LEAD);
        let far: Vec<EventId> = self.far.iter().copied().collect();
        let mut events = self
            .engine
            .store
            .read(move |store| {
                let mut events = store.events_with_alarms(range)?;
                // A deleted one is gone.
                events.extend(far.into_iter().filter_map(|id| store.event(id).ok()));
                let read_only = read_only_calendars(store, &events);
                Ok((events, read_only))
            })
            .await
            .ok()?;
        events.0.sort_by_key(|event| event.id.0);
        events.0.dedup_by_key(|event| event.id);
        Some(events)
    }

    /// Finds the events (at most [`MAX_FAR`]) with an alarm due within a day and the plans'
    /// reach that is further than [`alarms::MAX_LEAD`] from its occurrence. It reads the
    /// events of a year: once a day, and after a change at most every [`FAR_AFTER_CHANGE`];
    /// of those whose text names a far alarm it plans [`MAX_FAR_EXAMINED`] at most.
    async fn find_far(&mut self, now: i64) {
        let window = Window {
            from: now - LOOKBACK,
            now,
            to: now + DAY + AHEAD,
        };
        let range = range_around(window, alarms::FAR_LEAD);
        let Ok(candidates) = self
            .engine
            .store
            .read(move |store| {
                let mut events = store.events_with_alarms(range)?;
                events.retain(|event| alarms::may_reach_far(&event.ical));
                let read_only = read_only_calendars(store, &events);
                Ok(in_turn(events, &read_only))
            })
            .await
        else {
            return;
        };
        let me = self.engine.own_calendar_addresses();
        let found = tokio::task::spawn_blocking(move || {
            candidates
                .into_iter()
                .take(MAX_FAR_EXAMINED)
                .filter(|event| !alarms::planned_far(&event.ical, window, &me).is_empty())
                .map(|event| event.id)
                .take(MAX_FAR)
                .collect::<HashSet<_>>()
        })
        .await;
        if let Ok(far) = found {
            self.far = far;
            self.far_found = Some(now);
            self.far_changed = false;
        }
    }

    /// A time of a plan as a UTC instant.
    fn instant(&self, moment: Moment) -> i64 {
        let placed = if moment.floating {
            self.clock.instant_of_local(moment.seconds)
        } else {
            moment.seconds
        };
        placed + moment.exact
    }

    /// The alarms due by `now` that were not shown and are still worth showing: due within
    /// [`GRACE`], or missed while Hermod was not running (due after the last check, of an
    /// occurrence that has not started). Others are not remembered: they age out by
    /// themselves, and come again if the clock goes back to their time.
    fn due(&self, now: i64) -> Vec<Due> {
        // None: the first check ever, which has missed nothing.
        let checked = self.fired.checked_until().unwrap_or(now);
        let mut due = Vec::new();
        for (event, plan) in &self.plans {
            for planned in &plan.planned {
                let at = self.instant(planned.due);
                if at > now || at <= now - LOOKBACK {
                    continue;
                }
                let occurrence = &planned.occurrence;
                let start = self.instant(Moment::at(occurrence.start, occurrence.floating));
                let missed = at > checked && now < start;
                if now - at > GRACE && !missed {
                    continue;
                }
                let key = FiredKey {
                    uid: plan.uid.clone(),
                    recurrence: planned.recurrence,
                    due: at,
                };
                if !self.fired.contains(&key) {
                    due.push(Due {
                        key,
                        event: *event,
                        start,
                        calendar: plan.calendar,
                        own: plan.own,
                        occurrence: occurrence.clone(),
                    });
                }
            }
        }
        due
    }

    /// Announces the due alarms, the latest of each occurrence, unless the last announcement
    /// was less than [`ANNOUNCE_EVERY`] ago: at most [`MAX_SHOWN`] occurrences, those of the
    /// user's own calendars first, then one of each calendar in turn, by start. Only the
    /// announced ones are remembered; the last check's time stays before those left.
    fn handle(&mut self, now: i64, due: Vec<Due>) {
        let mut occurrences: HashMap<(String, Option<i64>), Vec<Due>> = HashMap::new();
        for alarm in due {
            let occurrence = (alarm.key.uid.clone(), alarm.key.recurrence);
            occurrences.entry(occurrence).or_default().push(alarm);
        }
        let mut occurrences: Vec<Vec<Due>> = occurrences.into_values().collect();
        for alarms in &mut occurrences {
            alarms.sort_by_key(|alarm| alarm.key.due);
        }
        let mut occurrences = in_turn_by_calendar(occurrences);
        let recent = self
            .announced
            .is_some_and(|at| now >= at && now - at < ANNOUNCE_EVERY);
        let shown = if recent { 0 } else { MAX_SHOWN };
        let left: Vec<Vec<Due>> = occurrences.split_off(shown.min(occurrences.len()));
        self.waiting = !left.is_empty();
        // Only the user's own calendars hold the time back: another one could flood for ever.
        let first_left = left
            .iter()
            .flatten()
            .filter(|alarm| alarm.own)
            .map(|alarm| alarm.key.due)
            .min();
        let checked = first_left.map_or(now, |first| now.min(first - 1));
        if self.read {
            let checked = self
                .fired
                .checked_until()
                .map_or(checked, |was| was.max(checked));
            self.fired.set_checked_until(checked);
        }
        self.fired.prune(now - LOOKBACK);
        self.announce(now, occurrences);
    }

    /// Announces the latest alarm of each of `occurrences` and remembers all of them.
    fn announce(&mut self, now: i64, occurrences: Vec<Vec<Due>>) {
        if occurrences.is_empty() {
            return;
        }
        let mut reminders = Vec::new();
        for mut alarms in occurrences {
            for alarm in &alarms {
                let expires = (alarm.key.due + GRACE).max(alarm.start);
                self.fired.insert(alarm.key.clone(), expires);
            }
            if let Some(latest) = alarms.pop() {
                reminders.push(self.reminder(now, latest));
            }
        }
        self.announced = Some(now);
        let _ = self
            .engine
            .events
            .send(EngineEvent::EventReminders { reminders });
    }

    fn reminder(&self, now: i64, alarm: Due) -> EventReminder {
        let occurrence = alarm.occurrence;
        let local = |seconds: i64| {
            if occurrence.floating {
                seconds
            } else {
                self.clock.local_of_instant(seconds)
            }
        };
        EventReminder {
            event: alarm.event.0,
            local_start: local(occurrence.start),
            local_end: local(occurrence.end),
            summary: occurrence.summary,
            location: occurrence.location,
            all_day: occurrence.all_day,
            starts_in: alarm.start - now,
            local_now: self.clock.local_of_instant(now),
        }
    }

    /// Saves the memory if alarms were shown, or every [`SAVE_EVERY`] for its time.
    async fn save(&mut self, now: i64) {
        if !self.fired.changed()
            && self
                .saved
                .is_some_and(|saved| (now - saved).abs() < SAVE_EVERY)
        {
            return;
        }
        // A memory that cannot be written stays in memory and changed: the next check tries
        // again.
        if fired::save(self.fired.contents()).await.is_ok() {
            self.fired.saved();
            self.saved = Some(now);
        } else {
            self.saved = None;
        }
    }

    /// How long to wait for the next check: until the next alarm is due, a minute at most.
    fn wait(&self, now: i64) -> Duration {
        let next = self
            .plans
            .values()
            .flat_map(|plan| plan.planned.iter())
            .map(|planned| self.instant(planned.due))
            .chain(
                self.announced
                    .filter(|_| self.waiting)
                    .map(|at| at + ANNOUNCE_EVERY),
            )
            .filter(|at| *at > now)
            .min()
            .map_or(MAX_WAIT, |at| at - now);
        Duration::from_secs(next.clamp(1, MAX_WAIT).unsigned_abs())
    }
}

/// The plans of the events `stale` (with the hashes of their iCalendar); `far`: the events
/// planned for alarms far from their occurrences.
fn make_plans(
    stale: Vec<(StoredEvent, u64)>,
    window: Window,
    me: &[String],
    far: &HashSet<EventId>,
) -> Vec<(EventId, Plan)> {
    stale
        .into_iter()
        .map(|(event, hash)| {
            let is_far = far.contains(&event.id);
            let planned = if is_far {
                alarms::planned_far(&event.ical, window, me)
            } else {
                alarms::planned(&event.ical, window, me)
            };
            let plan = Plan {
                hash,
                uid: event.uid.unwrap_or_else(|| format!("#{}", event.id.0)),
                made: window.now,
                far: is_far,
                calendar: event.calendar,
                own: false,
                truncated: false,
                planned,
            };
            (event.id, plan)
        })
        .collect()
}

/// Whether the event may have changed stored events.
fn changes_calendars(event: &EngineEvent) -> bool {
    match event {
        EngineEvent::CalendarSynced { counts, .. } => {
            counts.changed + counts.removed > 0 || counts.reset
        }
        EngineEvent::DavChangesSaved { .. } | EngineEvent::DavConflict { .. } => true,
        _ => false,
    }
}

/// The calendars of `events` that are read-only on the server.
fn read_only_calendars(store: &hermod_store::Store, events: &[StoredEvent]) -> HashSet<CalendarId> {
    let calendars: HashSet<CalendarId> = events.iter().map(|event| event.calendar).collect();
    calendars
        .into_iter()
        .filter(|id| store.calendar(*id).is_ok_and(|calendar| calendar.read_only))
        .collect()
}

/// `events` in turn: those of the user's own calendars first, then those of the `read_only`
/// ones; within each, one event of each calendar after the other.
fn in_turn(events: Vec<StoredEvent>, read_only: &HashSet<CalendarId>) -> Vec<StoredEvent> {
    let mut seen: HashMap<CalendarId, usize> = HashMap::new();
    let mut ranked: Vec<((bool, usize, i64, i64), StoredEvent)> = events
        .into_iter()
        .map(|event| {
            let index = seen.entry(event.calendar).or_default();
            let rank = (
                read_only.contains(&event.calendar),
                *index,
                event.calendar.0,
                event.id.0,
            );
            *index += 1;
            (rank, event)
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, event)| event).collect()
}

/// The stored occurrences `lead` around `window` (floating ones by their wall-clock times,
/// whatever the zone).
fn range_around(window: Window, lead: i64) -> AgendaRange {
    let reach = (window.from - lead, window.to + lead);
    AgendaRange {
        utc: reach,
        local: (reach.0 - DAY, reach.1 + DAY),
    }
}

/// Where an occurrence comes in [`in_turn_by_calendar`]: not of the user's own calendar, its
/// place within its calendar, its start and event.
type Turn = (bool, usize, i64, i64);

/// Orders the due alarms of `occurrences` (each sorted by due time) for announcing: those of
/// the user's own calendars first; within those and the others, the first (by start) of each
/// calendar, then the second of each, and so on.
fn in_turn_by_calendar(mut occurrences: Vec<Vec<Due>>) -> Vec<Vec<Due>> {
    occurrences.sort_by_key(|alarms| {
        alarms
            .last()
            .map(|alarm| (alarm.calendar.0, alarm.start, alarm.event.0))
    });
    let mut places: HashMap<CalendarId, usize> = HashMap::new();
    let mut ranked: Vec<(Turn, Vec<Due>)> = occurrences
        .into_iter()
        .filter_map(|alarms| {
            let rank = {
                let alarm = alarms.last()?;
                let place = places.entry(alarm.calendar).or_default();
                *place += 1;
                (!alarm.own, *place, alarm.start, alarm.event.0)
            };
            Some((rank, alarms))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, alarms)| alarms).collect()
}

/// Cuts the plans of each calendar down to [`MAX_PLANNED_PER_CALENDAR`] due times: a time to
/// each of its events in turn, its nearest to `now` first, from the event whose nearest time
/// is nearest.
fn limit(plans: &mut HashMap<EventId, Plan>, now: i64) {
    for plan in plans.values_mut() {
        alarms::nearest_first(&mut plan.planned, now);
    }
    let mut calendars: HashMap<CalendarId, Vec<(EventId, usize)>> = HashMap::new();
    for (id, plan) in plans.iter() {
        calendars
            .entry(plan.calendar)
            .or_default()
            .push((*id, plan.planned.len()));
    }
    let mut shares: HashMap<EventId, usize> = HashMap::new();
    for group in calendars.values_mut() {
        group.sort_by_key(|(id, _)| {
            let nearest = plans[id].planned.first();
            (nearest.map(|planned| alarms::nearness(planned, now)), id.0)
        });
        let mut budget = MAX_PLANNED_PER_CALENDAR;
        share_out(group, &mut budget, &mut shares);
    }
    for (id, plan) in plans.iter_mut() {
        let share = shares.get(id).copied().unwrap_or_default();
        if share < plan.planned.len() {
            plan.planned.truncate(share);
            plan.truncated = true;
        }
    }
}

/// Gives the events of `group` (with how many times each has) one time each in turn until
/// `budget` is spent, adding to `shares`.
fn share_out(group: &[(EventId, usize)], budget: &mut usize, shares: &mut HashMap<EventId, usize>) {
    let mut round = 0;
    while *budget > 0 && group.iter().any(|(_, count)| *count > round) {
        for (id, _) in group.iter().filter(|(_, count)| *count > round) {
            if *budget == 0 {
                break;
            }
            *shares.entry(*id).or_default() += 1;
            *budget -= 1;
        }
        round += 1;
    }
}

fn hash_of(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests;
