//! Reminders of calendar events: the alarms of the synced events (see `alarms.rs` for which
//! count) come due as [`EngineEvent::EventReminders`]; the app shows them as notifications.
//!
//! A [`ReminderScheduler`] reads the events with alarms near now from the store, works out
//! when their alarms are due ("plans", kept per event until its iCalendar changes) and checks
//! them against the clock: at the next due time, and at least every minute, so a jump of the
//! wall clock or a sleep of the machine delays an alarm by a minute at most. It reads the
//! store again after a sync or a local change of the calendars, and at least every five
//! minutes (for changes another process made, such as the CLI; the plans of unchanged events
//! stay); before it shows anything it reads those events again, so a deleted event shows
//! nothing. (Plans a calendar's budget cut short are made anew from their text after five
//! minutes, not sooner: in a flood that is the work of a reading every five minutes.)
//! Floating and all-day times are placed in the local zone at each check, so a change of the
//! time zone applies at once.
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
//! announced per [`ANNOUNCE_EVERY`], of at most [`MAX_SHOWN`] (one of each calendar in turn),
//! so even a calendar made to flood shows a notification a minute and delays the others' by a
//! minute at most. What does not fit is not remembered: it is still due at the next check
//! (and after a restart, by the rules above), and the last check's time of its calendar stays
//! before it.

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
use std::collections::{BTreeMap, HashMap, HashSet};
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

/// Events with far alarms due soon one calendar has at most (the nearest to now, by
/// [`alarms::far_alarm_nearness`]).
const MAX_FAR_PER_CALENDAR: usize = 64;

/// Events of one calendar the search for far alarms plans at most to find them.
const MAX_FAR_PLANNED_PER_CALENDAR: usize = 512;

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
        hermod_protocol::unix_now()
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
            let day_before = wall.checked_sub_signed(TimeDelta::days(1)).unwrap_or(wall);
            let before = zone.offset_from_utc_datetime(&day_before);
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
    /// Cut short by [`MAX_PLANNED_PER_CALENDAR`]: made anew after [`REFRESH`].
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
    /// Of a calendar the user can change, not a read-only (subscribed or shared) one.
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
    /// The calendars of the plans that are read-only on the server.
    read_only: HashSet<CalendarId>,
    /// The last reading of the store succeeded: only then do the checks count as having looked
    /// at the alarms. (Alarms a calendar's budget cut off count as looked at: those to come
    /// cannot have been missed, and the past ones are its own flood's loss.)
    read: bool,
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
            read_only: HashSet::new(),
            read: false,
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
        // While the data directory moves, nothing is shown or written; Hermod restarts after.
        if self.engine.is_relocating() {
            return Duration::from_secs(MAX_WAIT.unsigned_abs());
        }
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
        let recent = self
            .fired
            .announced()
            // A time read from the file: no arithmetic that could overflow.
            .is_some_and(|at| {
                now.checked_sub(at)
                    .is_some_and(|ago| (0..ANNOUNCE_EVERY).contains(&ago))
            });
        if recent {
            // Nothing can be announced yet: no need to look.
            self.save(now).await;
            return self.wait(now);
        }
        let (mut shown, mut left) = in_turn(self.due(now));
        if !shown.is_empty() && !fresh {
            // Nothing for an event deleted or changed since the plans were made: the event of
            // each alarm to show is read again, and only those are shown now.
            let ids: HashSet<EventId> = shown
                .iter()
                .filter_map(|alarms| alarms.last().map(|alarm| alarm.event))
                .collect();
            if self.reread(ids.clone(), now).await {
                (shown, left) = in_turn(self.due(now));
                let (read, unread): (Vec<_>, Vec<_>) = shown.into_iter().partition(|alarms| {
                    alarms
                        .last()
                        .is_some_and(|alarm| ids.contains(&alarm.event))
                });
                shown = read;
                left.extend(unread);
            }
        }
        self.handle(now, shown, &left);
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
        let mut kept = HashMap::new();
        let mut stale = Vec::new();
        for event in events {
            let hash = hash_of(&event.ical);
            match self.plans.remove(&event.id) {
                Some(plan)
                    if plan.hash == hash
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
        limit(&mut kept, now);
        self.read_only = read_only;
        self.read = true;
        self.plans = kept;
        self.refreshed = Some(now);
        true
    }

    /// Whether a plan must be made anew: after a day; after [`REFRESH`] if its calendar's
    /// budget cut it short; and when it holds the most due times an object plans
    /// ([`alarms::MAX_PLANNED`]) and all have passed, as there may be more.
    fn outdated(&self, plan: &Plan, now: i64) -> bool {
        let capped = plan.planned.len() >= alarms::MAX_PLANNED;
        now - plan.made >= DAY
            || now < plan.made
            || plan.truncated && now - plan.made >= REFRESH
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

    /// Finds the events with an alarm due within a day and the plans' reach that is further
    /// than [`alarms::MAX_LEAD`] from its occurrence. It reads the events of a year: once a
    /// day, and after a change at most every [`FAR_AFTER_CHANGE`]; of each calendar it finds
    /// [`MAX_FAR_PER_CALENDAR`] and plans [`MAX_FAR_PLANNED_PER_CALENDAR`] at most.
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
                let events = store.events_with_alarms(range)?;
                Ok(nearest_per_calendar(events, window))
            })
            .await
        else {
            return;
        };
        let me = self.engine.own_calendar_addresses();
        let found = tokio::task::spawn_blocking(move || {
            let mut found: HashMap<CalendarId, usize> = HashMap::new();
            candidates
                .into_iter()
                .filter(|event| {
                    let count = found.entry(event.calendar).or_default();
                    let more = *count < MAX_FAR_PER_CALENDAR
                        && !alarms::planned_far(&event.ical, window, &me).is_empty();
                    *count += usize::from(more);
                    more
                })
                .map(|event| event.id)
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
        let mut due = Vec::new();
        for (event, plan) in &self.plans {
            // None: the first check ever, which has missed nothing.
            let checked = self.fired.checked_until_in(plan.calendar.0).unwrap_or(now);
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
                    start,
                    due: at,
                };
                if !self.fired.contains(&key) {
                    due.push(Due {
                        key,
                        event: *event,
                        start,
                        calendar: plan.calendar,
                        own: !self.read_only.contains(&plan.calendar),
                        occurrence: occurrence.clone(),
                    });
                }
            }
        }
        due
    }

    /// Announces the occurrences `shown` and remembers that the alarms `left` wait for the
    /// next announcement: the time of the last check of their calendars stays before them.
    fn handle(&mut self, now: i64, shown: Vec<Vec<Due>>, left: &[Vec<Due>]) {
        if self.read {
            let held_back = self.held_back(now, left);
            self.fired.set_checked_until(now, held_back);
        }
        self.fired.prune(now - LOOKBACK);
        self.announce(now, shown);
    }

    /// Reads the events `ids` again and plans those that changed anew (within the budgets of
    /// their calendars); true if any changed or is gone.
    async fn reread(&mut self, ids: HashSet<EventId>, now: i64) -> bool {
        let ids: Vec<EventId> = ids.into_iter().collect();
        let Ok(events) = self
            .engine
            .store
            .read(move |store| {
                Ok(ids
                    .into_iter()
                    .map(|id| (id, store.event(id).ok()))
                    .collect::<Vec<_>>())
            })
            .await
        else {
            return false;
        };
        let mut gone = false;
        let mut stale = Vec::new();
        for (id, event) in events {
            let Some(event) = event else {
                gone |= self.plans.remove(&id).is_some();
                continue;
            };
            let hash = hash_of(&event.ical);
            if self.plans.get(&id).is_some_and(|plan| plan.hash != hash) {
                stale.push((event, hash));
            }
        }
        if stale.is_empty() {
            return gone;
        }
        let window = Window {
            from: now - LOOKBACK,
            now,
            to: now + AHEAD,
        };
        let me = self.engine.own_calendar_addresses();
        let far = self.far.clone();
        let made = tokio::task::spawn_blocking(move || make_plans(stale, window, &me, &far))
            .await
            .unwrap_or_default();
        self.plans.extend(made);
        limit(&mut self.plans, now);
        true
    }

    /// Until when the calendars with alarms `left` for the next announcement count as looked
    /// at: just before the first of theirs (only moving on, unless the clock went back). A
    /// calendar holds back only its own time, so one flooded for ever holds back no other.
    fn held_back(&self, now: i64, left: &[Vec<Due>]) -> BTreeMap<i64, i64> {
        let mut first: BTreeMap<i64, i64> = BTreeMap::new();
        for alarm in left.iter().flatten() {
            let at = first.entry(alarm.calendar.0).or_insert(alarm.key.due);
            *at = (*at).min(alarm.key.due);
        }
        first
            .into_iter()
            .map(|(calendar, at)| {
                let checked = now.min(at - 1);
                let checked = match self.fired.checked_until_in(calendar) {
                    Some(was) if was <= now => was.max(checked),
                    _ => checked,
                };
                (calendar, checked)
            })
            .collect()
    }

    /// Announces the last alarm of each of `occurrences` and remembers all of them.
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
        self.fired.set_announced(now);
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
        // again. One the data move held back is written once the move ends (it restarts the
        // app on success).
        match fired::save(self.fired.contents(), self.engine.relocating.clone()).await {
            Ok(true) => {
                self.fired.saved();
                self.saved = Some(now);
            }
            Ok(false) => {}
            Err(_) => self.saved = None,
        }
    }

    /// How long to wait for the next check: until the next alarm is due, a minute at most.
    fn wait(&self, now: i64) -> Duration {
        let next = self
            .plans
            .values()
            .flat_map(|plan| plan.planned.iter())
            .map(|planned| self.instant(planned.due))
            // Alarms may wait for the next announcement.
            .chain(
                self.fired
                    .announced()
                    .map(|at| at.saturating_add(ANNOUNCE_EVERY)),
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

/// Of `events`, those with a far alarm ([`alarms::far_alarm_nearness`]), at most
/// [`MAX_FAR_PLANNED_PER_CALENDAR`] of each calendar, by calendar and nearest first.
fn nearest_per_calendar(events: Vec<StoredEvent>, window: Window) -> Vec<StoredEvent> {
    let mut ranked: Vec<(i64, StoredEvent)> = events
        .into_iter()
        .filter_map(|event| Some((alarms::far_alarm_nearness(&event.ical, window)?, event)))
        .collect();
    ranked.sort_by_key(|(nearness, event)| (event.calendar.0, *nearness, event.id.0));
    let mut taken: HashMap<CalendarId, usize> = HashMap::new();
    ranked
        .into_iter()
        .filter(|(_, event)| {
            let count = taken.entry(event.calendar).or_default();
            *count += 1;
            *count <= MAX_FAR_PLANNED_PER_CALENDAR
        })
        .map(|(_, event)| event)
        .collect()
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

/// The due alarms by occurrence, in the order they are announced ([`in_turn_by_calendar`]):
/// those of the next announcement (at most [`MAX_SHOWN`] occurrences) and those left. One
/// occurrence, also when it is in several calendars (a meeting in the user's own and a
/// team's): by UID, instance and start, so events of feeds that reuse a UID stay apart; of
/// its alarms the latest of the user's own calendars (if it is in one) is shown.
fn in_turn(due: Vec<Due>) -> (Vec<Vec<Due>>, Vec<Vec<Due>>) {
    let mut occurrences: HashMap<(String, Option<i64>, i64), Vec<Due>> = HashMap::new();
    for alarm in due {
        let occurrence = (alarm.key.uid.clone(), alarm.key.recurrence, alarm.key.start);
        occurrences.entry(occurrence).or_default().push(alarm);
    }
    let mut occurrences: Vec<Vec<Due>> = occurrences.into_values().collect();
    for alarms in &mut occurrences {
        // The one shown last.
        alarms.sort_by_key(|alarm| (alarm.own, alarm.key.due));
    }
    let mut shown = in_turn_by_calendar(occurrences);
    let left = shown.split_off(MAX_SHOWN.min(shown.len()));
    (shown, left)
}

/// Where an occurrence comes in [`in_turn_by_calendar`]: its place within its calendar, not
/// of the user's own calendar, its start and event.
type Turn = (usize, bool, i64, i64);

/// Orders the due alarms of `occurrences` (each with the one to show last, which places it)
/// for announcing: the first
/// (by start) of each calendar, then the second of each, and so on; within a round those of
/// the user's own calendars first.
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
                (*place, !alarm.own, alarm.start, alarm.event.0)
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
        share_out(group, MAX_PLANNED_PER_CALENDAR, &mut shares);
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
fn share_out(group: &[(EventId, usize)], mut budget: usize, shares: &mut HashMap<EventId, usize>) {
    let mut round = 0;
    while budget > 0 && group.iter().any(|(_, count)| *count > round) {
        for (id, _) in group.iter().filter(|(_, count)| *count > round) {
            if budget == 0 {
                break;
            }
            *shares.entry(*id).or_default() += 1;
            budget -= 1;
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
