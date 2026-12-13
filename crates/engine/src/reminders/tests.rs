//! Alarms and their reminders on a clock the tests set: triggers relative to the start or end
//! and absolute ones, series with exceptions and overrides, all-day events at local midnight,
//! time zones, repetitions, whose alarms count, and the scheduler's memory across restarts
//! and its grace window. Nothing is shown: the reminders are engine events the tests read.

use super::alarms::{MAX_PLANNED, Moment, Window};
use super::*;
use crate::EngineSettings;
use crate::fake::{FakeConnector, FakeServer, PLAIN};
use crate::ical;
use calcard::common::timezone::Tz;
use chrono::NaiveDateTime;
use hermod_core::AccountId;
use hermod_store::NewEvent;
use std::str::FromStr;
use std::sync::atomic::{AtomicI64, Ordering};
use tempfile::TempDir;
use tokio::sync::broadcast;

const BERLIN: &str = "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n\
    BEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nTZNAME:CEST\r\n\
    DTSTART:19700329T020000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\n\
    BEGIN:STANDARD\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nTZNAME:CET\r\n\
    DTSTART:19701025T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\n\
    END:VTIMEZONE\r\n";

fn object(events: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n{BERLIN}{events}END:VCALENDAR\r\n"
    )
}

/// Seconds of `text` (`2026-03-10 09:00`) read as UTC.
fn utc(text: &str) -> i64 {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
        .expect("test date")
        .and_utc()
        .timestamp()
}

/// A plan's window around `now`, as the scheduler makes it.
fn window(now: &str) -> Window {
    Window {
        from: utc(now) - LOOKBACK,
        now: utc(now),
        to: utc(now) + AHEAD,
    }
}

/// [`alarms::planned`] by due time.
fn planned(text: &str, window: Window, me: &[String]) -> Vec<Planned> {
    let mut planned = alarms::planned(text, window, me);
    planned.sort_by_key(|planned| planned.due.seconds + planned.due.exact);
    planned
}

fn dues(planned: &[Planned]) -> Vec<i64> {
    planned
        .iter()
        .map(|planned| planned.due.seconds + planned.due.exact)
        .collect()
}

fn alarm(trigger: &str) -> String {
    format!("BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Reminder\r\n{trigger}\r\nEND:VALARM\r\n")
}

/// A meeting on 10 March 2026, 09:00 to 10:00 in Berlin (08:00 to 09:00 UTC).
fn meeting(extra: &str) -> String {
    object(&format!(
        "BEGIN:VEVENT\r\nUID:meeting\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART;TZID=Europe/Berlin:20260310T090000\r\n\
         DTEND;TZID=Europe/Berlin:20260310T100000\r\n\
         SUMMARY:Planning\r\nLOCATION:Room 4\r\n{extra}END:VEVENT\r\n"
    ))
}

#[test]
fn triggers_count_from_the_start_the_end_or_an_absolute_time() {
    let text = meeting(&format!(
        "{}{}{}",
        alarm("TRIGGER:-PT15M"),
        alarm("TRIGGER;RELATED=END:-PT5M"),
        alarm("TRIGGER;VALUE=DATE-TIME:20260310T070000Z"),
    ));
    let planned = planned(&text, window("2026-03-10 06:00"), &[]);
    assert_eq!(
        dues(&planned),
        [
            utc("2026-03-10 07:00"),
            utc("2026-03-10 07:45"),
            utc("2026-03-10 08:55")
        ]
    );
    assert!(planned.iter().all(|planned| !planned.due.floating));
    assert_eq!(planned[0].recurrence, None);
    assert_eq!(planned[0].occurrence.summary.as_deref(), Some("Planning"));
    assert_eq!(planned[0].occurrence.location.as_deref(), Some("Room 4"));
}

#[test]
fn audio_alarms_count_and_repeat_but_email_alarms_do_not() {
    let text = meeting(
        "BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT10M\r\nREPEAT:2\r\nDURATION:PT5M\r\n\
         END:VALARM\r\n\
         BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT1H\r\nSUMMARY:x\r\nDESCRIPTION:x\r\n\
         ATTENDEE:mailto:ada@example.org\r\nEND:VALARM\r\n",
    );
    let planned = planned(&text, window("2026-03-10 06:00"), &[]);
    assert_eq!(
        dues(&planned),
        [
            utc("2026-03-10 07:50"),
            utc("2026-03-10 07:55"),
            utc("2026-03-10 08:00")
        ]
    );
}

#[test]
fn alarms_outside_the_window_and_acknowledged_ones_are_left_out() {
    let text = meeting(&alarm("TRIGGER:-PT15M"));
    assert_eq!(
        planned(&text, window("2026-03-20 06:00"), &[]),
        Vec::<Planned>::new()
    );
    let acknowledged = meeting(&alarm("TRIGGER:-PT15M\r\nACKNOWLEDGED:20260310T074600Z"));
    assert_eq!(
        planned(&acknowledged, window("2026-03-10 06:00"), &[]),
        Vec::<Planned>::new()
    );
}

/// Weekly from 10 March 2026 at 09:00 Berlin, four times: the second excluded, the third
/// moved to 14:00 by an override with an alarm of its own, the fourth cancelled.
fn series() -> String {
    object(&format!(
        "BEGIN:VEVENT\r\nUID:series\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART;TZID=Europe/Berlin:20260310T090000\r\n\
         DTEND;TZID=Europe/Berlin:20260310T100000\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\nEXDATE;TZID=Europe/Berlin:20260317T090000\r\n\
         SUMMARY:Planning\r\n{}END:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:series\r\nDTSTAMP:20260101T000000Z\r\n\
         RECURRENCE-ID;TZID=Europe/Berlin:20260324T090000\r\n\
         DTSTART;TZID=Europe/Berlin:20260324T140000\r\n\
         DTEND;TZID=Europe/Berlin:20260324T150000\r\n\
         SUMMARY:Planning (afternoon)\r\n{}END:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:series\r\nDTSTAMP:20260101T000000Z\r\n\
         RECURRENCE-ID;TZID=Europe/Berlin:20260331T090000\r\n\
         DTSTART;TZID=Europe/Berlin:20260331T090000\r\n\
         DTEND;TZID=Europe/Berlin:20260331T100000\r\n\
         STATUS:CANCELLED\r\nSUMMARY:Planning\r\n{}END:VEVENT\r\n",
        alarm("TRIGGER:-PT10M"),
        alarm("TRIGGER:-PT30M"),
        alarm("TRIGGER:-PT10M"),
    ))
}

#[test]
fn each_occurrence_of_a_series_has_the_alarms_of_its_component() {
    let planned = planned(
        &series(),
        Window {
            from: utc("2026-03-01 00:00"),
            now: utc("2026-03-01 00:00"),
            to: utc("2026-04-30 00:00"),
        },
        &[],
    );
    // 09:00 CET is 08:00 UTC; the override at 14:00 CET is 13:00 UTC. From 29 March on it
    // would be summer time, but the last instance is cancelled.
    assert_eq!(
        dues(&planned),
        [utc("2026-03-10 07:50"), utc("2026-03-24 12:30")]
    );
    assert_eq!(planned[0].recurrence, Some(utc("2026-03-10 09:00")));
    assert_eq!(planned[1].recurrence, Some(utc("2026-03-24 09:00")));
    assert_eq!(
        planned[1].occurrence.summary.as_deref(),
        Some("Planning (afternoon)")
    );
}

#[test]
fn an_all_day_event_counts_from_local_midnight() {
    let text = object(&format!(
        "BEGIN:VEVENT\r\nUID:birthday\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART;VALUE=DATE:20260310\r\nDTEND;VALUE=DATE:20260311\r\n\
         SUMMARY:Birthday\r\n{}{}END:VEVENT\r\n",
        alarm("TRIGGER:-PT15H"),
        alarm("TRIGGER:-P1D"),
    ));
    let planned = planned(&text, window("2026-03-09 06:00"), &[]);
    assert_eq!(
        planned
            .iter()
            .map(|planned| planned.due)
            .collect::<Vec<_>>(),
        [
            Moment {
                seconds: utc("2026-03-09 00:00"),
                floating: true,
                exact: 0
            },
            Moment {
                seconds: utc("2026-03-10 00:00"),
                floating: true,
                exact: -15 * 3_600
            }
        ]
    );
    assert!(planned[0].occurrence.all_day);
    // Midnight in Berlin (CET) is 23:00 UTC the day before; in New York (EDT since 8 March)
    // 04:00 UTC.
    let berlin = Tz::from_str("Europe/Berlin").expect("zone");
    let new_york = Tz::from_str("America/New_York").expect("zone");
    let due = planned[1].due;
    assert_eq!(
        instant_in(&berlin, due.seconds) + due.exact,
        utc("2026-03-09 08:00")
    );
    assert_eq!(
        instant_in(&new_york, due.seconds) + due.exact,
        utc("2026-03-09 13:00")
    );
}

#[tokio::test]
async fn the_time_of_a_trigger_is_exact_across_the_change_to_summer_time() {
    // 03:30 on 29 March 2026 is 01:30 UTC in Berlin (CEST); 45 minutes before is 00:45 UTC
    // (01:45 CET), not 02:45 on the wall clock, which does not exist.
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    let early = meeting(&alarm("TRIGGER:-PT45M"))
        .replace(
            "DTSTART;TZID=Europe/Berlin:20260310T090000",
            "DTSTART:20260329T033000",
        )
        .replace(
            "DTEND;TZID=Europe/Berlin:20260310T100000",
            "DTEND:20260329T040000",
        );
    setup.store("early.ics", &early).await;
    let clock = TestClock::at("2026-03-29 00:44");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());
    clock.set("2026-03-29 00:45");
    scheduler.check().await;
    let reminders = announced(&mut events);
    assert_eq!(summaries(&reminders), ["Planning"]);
    assert_eq!(reminders[0].starts_in, 45 * 60);
}

#[test]
fn the_days_of_a_trigger_are_wall_clock_days_in_the_events_zone() {
    // 09:00 CEST on 29 March 2026 is 07:00 UTC; a day before is 09:00 CET, 08:00 UTC (24
    // hours would be 07:00 UTC, 08:00 CET).
    let text = meeting(&alarm("TRIGGER:-P1D"))
        .replace("20260310T090000", "20260329T090000")
        .replace("20260310T100000", "20260329T100000");
    assert_eq!(
        dues(&planned(&text, window("2026-03-28 06:00"), &[])),
        [utc("2026-03-28 08:00")]
    );
}

#[test]
fn a_local_time_in_the_gap_of_summer_time_moves_forward() {
    let berlin = Tz::from_str("Europe/Berlin").expect("zone");
    // 02:30 on 29 March 2026 does not exist in Berlin: 03:30 CEST, 01:30 UTC.
    assert_eq!(
        instant_in(&berlin, utc("2026-03-29 02:30")),
        utc("2026-03-29 01:30")
    );
    assert_eq!(
        local_in(&berlin, utc("2026-03-29 01:30")),
        utc("2026-03-29 03:30")
    );
}

fn invitation(partstat: &str, organizer: &str) -> String {
    meeting(&format!(
        "ORGANIZER;CN=Olga:mailto:{organizer}\r\n\
         ATTENDEE;PARTSTAT={partstat}:mailto:Ada@Example.org\r\n{}",
        alarm("TRIGGER:-PT15M")
    ))
}

#[test]
fn only_the_users_own_alarms_of_events_they_take_part_in_count() {
    let me = ["ada@example.org".to_owned()];
    let count = |text: &str| planned(text, window("2026-03-10 06:00"), &me).len();
    // Answered: the copy carries the user's own alarms.
    assert_eq!(count(&invitation("ACCEPTED", "olga@example.org")), 1);
    assert_eq!(count(&invitation("TENTATIVE", "olga@example.org")), 1);
    assert_eq!(count(&invitation("DECLINED", "olga@example.org")), 0);
    // Not answered: the alarms are the organizer's.
    assert_eq!(count(&invitation("NEEDS-ACTION", "olga@example.org")), 0);
    // The user's own event, listing themselves.
    assert_eq!(count(&invitation("NEEDS-ACTION", "ada@example.org")), 1);
    // Someone else's address: the user takes no part, the calendar is theirs.
    let others = ["bob@example.org".to_owned()];
    assert_eq!(
        planned(
            &invitation("DECLINED", "olga@example.org"),
            window("2026-03-10 06:00"),
            &others
        )
        .len(),
        1
    );
}

/// A clock in Berlin the tests set.
struct TestClock {
    now: AtomicI64,
    zone: Tz,
}

impl TestClock {
    fn at(now: &str) -> Arc<Self> {
        Self::in_zone(now, "Europe/Berlin")
    }

    fn in_zone(now: &str, zone: &str) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicI64::new(utc(now)),
            zone: Tz::from_str(zone).expect("zone"),
        })
    }

    fn set(&self, now: &str) {
        self.now.store(utc(now), Ordering::SeqCst);
    }
}

impl ReminderClock for TestClock {
    fn now(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    fn instant_of_local(&self, local: i64) -> i64 {
        instant_in(&self.zone, local)
    }

    fn local_of_instant(&self, instant: i64) -> i64 {
        local_in(&self.zone, instant)
    }
}

struct Setup {
    directory: TempDir,
    /// None only while it restarts.
    running: Option<Engine<FakeConnector>>,
}

impl Setup {
    fn new() -> Self {
        let directory = TempDir::new().expect("test setup");
        let running = Some(open(&directory));
        Self { directory, running }
    }

    fn engine(&self) -> &Engine<FakeConnector> {
        self.running.as_ref().expect("running")
    }

    /// The engine on the same data directory, as after a restart (one process at a time
    /// has the store).
    fn restart(&mut self) {
        self.running = None;
        self.running = Some(open(&self.directory));
    }

    /// Stores the object as an event of a calendar, expanded for 2026.
    async fn store(&self, remote_id: &str, text: &str) -> EventId {
        let account = AccountId::new("cloud").expect("account id");
        let window = (utc("2026-01-01 00:00"), utc("2027-01-01 00:00"));
        let read = ical::read(text, window);
        let event = NewEvent {
            remote_id: remote_id.to_owned(),
            version: "1".to_owned(),
            ical: text.to_owned(),
            uid: read.uid,
            window,
            occurrences: read.occurrences,
        };
        self.engine()
            .store
            .run(move |store| {
                store.upsert_account(&account)?;
                let calendar = store.upsert_calendar(&account, "personal", None, None)?;
                store.insert_event(calendar, &event)
            })
            .await
            .expect("stored")
    }

    /// Stores `text` in the calendar `name` of the account, read-only on the server or not.
    async fn store_in(&self, name: &str, read_only: bool, remote_id: &str, text: &str) -> EventId {
        let account = AccountId::new("cloud").expect("account id");
        let window = (utc("2026-01-01 00:00"), utc("2027-01-01 00:00"));
        let read = ical::read(text, window);
        let event = NewEvent {
            remote_id: remote_id.to_owned(),
            version: "1".to_owned(),
            ical: text.to_owned(),
            uid: read.uid,
            window,
            occurrences: read.occurrences,
        };
        let name = name.to_owned();
        self.engine()
            .store
            .run(move |store| {
                store.upsert_account(&account)?;
                let calendar = store.upsert_calendar(&account, &name, None, None)?;
                store.set_calendar_read_only(calendar, read_only)?;
                store.insert_event(calendar, &event)
            })
            .await
            .expect("stored")
    }

    async fn remove(&self, event: EventId) {
        self.engine()
            .store
            .run(move |store| store.remove_event(event))
            .await
            .expect("removed");
    }
}

/// The reminders announced since the last call.
fn announced(events: &mut broadcast::Receiver<EngineEvent>) -> Vec<EventReminder> {
    let mut reminders = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::EventReminders { reminders: due } = event {
            reminders.extend(due);
        }
    }
    reminders
}

fn open(directory: &TempDir) -> Engine<FakeConnector> {
    Engine::open(
        directory.path(),
        Vec::new(),
        FakeConnector(FakeServer::new(PLAIN)),
        EngineSettings::default(),
    )
    .expect("test setup")
}

fn summaries(reminders: &[EventReminder]) -> Vec<&str> {
    reminders
        .iter()
        .filter_map(|reminder| reminder.summary.as_deref())
        .collect()
}

#[tokio::test]
async fn a_reminder_comes_once_when_due_also_across_a_restart() {
    let mut setup = Setup::new();
    let mut events = setup.engine().subscribe();
    setup
        .store("meeting.ics", &meeting(&alarm("TRIGGER:-PT15M")))
        .await;
    let clock = TestClock::at("2026-03-10 07:40");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    // Due at 07:45 UTC: the scheduler waits for it, a minute at most.
    assert_eq!(scheduler.check().await, Duration::from_mins(1));
    clock.set("2026-03-10 07:44");
    assert_eq!(scheduler.check().await, Duration::from_mins(1));
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());

    clock.set("2026-03-10 07:45");
    scheduler.check().await;
    let reminders = announced(&mut events);
    assert_eq!(
        reminders,
        [EventReminder {
            event: reminders[0].event,
            summary: Some("Planning".to_owned()),
            location: Some("Room 4".to_owned()),
            all_day: false,
            starts_in: 15 * 60,
            local_now: utc("2026-03-10 08:45"),
            local_start: utc("2026-03-10 09:00"),
            local_end: utc("2026-03-10 10:00"),
        }]
    );
    clock.set("2026-03-10 07:47");
    scheduler.check().await;
    assert_eq!(
        announced(&mut events),
        Vec::<EventReminder>::new(),
        "shown once"
    );

    drop(scheduler);
    setup.restart();
    let mut events = setup.engine().subscribe();
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(
        announced(&mut events),
        Vec::<EventReminder>::new(),
        "not again after a restart"
    );
}

#[tokio::test]
async fn only_the_next_due_time_is_waited_for() {
    let setup = Setup::new();
    setup
        .store("meeting.ics", &meeting(&alarm("TRIGGER:-PT15M")))
        .await;
    let clock = TestClock::at("2026-03-10 07:44");
    clock.now.fetch_add(30, Ordering::SeqCst);
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    assert_eq!(scheduler.check().await, Duration::from_secs(30));
}

#[tokio::test]
async fn reminders_missed_while_closed_come_until_their_event_starts() {
    let mut setup = Setup::new();
    // 08:00 UTC, due 07:00.
    let soon = meeting(&alarm("TRIGGER:-PT1H")).replace("Planning", "Soon");
    // 07:00 UTC, due 06:00.
    let begun = meeting(&alarm("TRIGGER:-PT1H"))
        .replace("UID:meeting", "UID:begun")
        .replace("20260310T090000", "20260310T080000")
        .replace("Planning", "Begun");
    setup.store("soon.ics", &soon).await;
    setup.store("begun.ics", &begun).await;
    // Hermod last ran at 05:00 UTC, then not until 07:30 UTC.
    let clock = TestClock::at("2026-03-10 05:00");
    setup
        .engine()
        .reminder_scheduler(clock.clone())
        .check()
        .await;
    setup.restart();
    let mut events = setup.engine().subscribe();
    clock.set("2026-03-10 07:30");
    setup
        .engine()
        .reminder_scheduler(clock.clone())
        .check()
        .await;
    // Soon has not started: shown late. Begun has: its reminder is too old.
    let reminders = announced(&mut events);
    assert_eq!(summaries(&reminders), ["Soon"]);
    assert_eq!(reminders[0].starts_in, 30 * 60);
}

#[tokio::test]
async fn an_alarm_already_past_when_its_event_arrives_comes_only_within_the_grace() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    let clock = TestClock::at("2026-03-10 06:00");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    clock.set("2026-03-10 07:40");
    scheduler.check().await;
    // Synced at 07:40 UTC: due 07:00 for 08:00 (no), and 07:30 for 08:00 (yes, within 15
    // minutes).
    setup
        .store(
            "early.ics",
            &meeting(&alarm("TRIGGER:-PT1H")).replace("Planning", "Early"),
        )
        .await;
    setup
        .store(
            "late.ics",
            &meeting(&alarm("TRIGGER:-PT30M"))
                .replace("UID:meeting", "UID:late")
                .replace("Planning", "Late"),
        )
        .await;
    // What a sync or a change here tells the scheduler.
    scheduler.refreshed = None;
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Late"]);
}

#[tokio::test]
async fn several_due_alarms_of_an_occurrence_show_once_and_a_deleted_event_never() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    let both = meeting(&format!(
        "{}{}",
        alarm("TRIGGER:-PT15M"),
        alarm("TRIGGER:-PT10M")
    ));
    setup.store("both.ics", &both).await;
    let gone = setup
        .store(
            "gone.ics",
            &meeting(&alarm("TRIGGER:-PT15M")).replace("UID:meeting", "UID:gone"),
        )
        .await;
    let clock = TestClock::at("2026-03-10 07:00");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    // Deleted without a word to the scheduler: it reads the store again before it shows.
    setup.remove(gone).await;
    clock.set("2026-03-10 07:52");
    scheduler.check().await;
    let reminders = announced(&mut events);
    assert_eq!(summaries(&reminders), ["Planning"]);
    assert_eq!(reminders[0].starts_in, 8 * 60);
}

#[tokio::test]
async fn floating_times_follow_the_local_zone() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    let floating = meeting(&alarm("TRIGGER:-PT15M"))
        .replace("DTSTART;TZID=Europe/Berlin:", "DTSTART:")
        .replace("DTEND;TZID=Europe/Berlin:", "DTEND:");
    setup.store("floating.ics", &floating).await;
    // 08:45 wall clock: 07:45 UTC in Berlin, 12:45 UTC in New York (EDT).
    let berlin = TestClock::at("2026-03-10 07:45");
    setup.engine().reminder_scheduler(berlin).check().await;
    let reminders = announced(&mut events);
    assert_eq!(summaries(&reminders), ["Planning"]);
    assert_eq!(reminders[0].local_start, utc("2026-03-10 09:00"));

    let new_york = TestClock::in_zone("2026-03-10 07:45", "America/New_York");
    let mut scheduler = setup.engine().reminder_scheduler(new_york.clone());
    scheduler.check().await;
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());
    new_york.set("2026-03-10 12:45");
    scheduler.check().await;
    let reminders = announced(&mut events);
    assert_eq!(summaries(&reminders), ["Planning"]);
    assert_eq!(reminders[0].local_now, utc("2026-03-10 08:45"));
}

#[tokio::test]
async fn a_memory_that_could_not_be_saved_is_saved_at_the_next_check() {
    let setup = Setup::new();
    setup
        .store("meeting.ics", &meeting(&alarm("TRIGGER:-PT15M")))
        .await;
    // A folder where the file goes: the write fails.
    let file = setup.directory.path().join(FIRED_FILE);
    std::fs::create_dir(&file).expect("test setup");
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert!(scheduler.fired.changed());
    std::fs::remove_dir(&file).expect("test setup");
    clock.set("2026-03-10 07:46");
    scheduler.check().await;
    assert!(!scheduler.fired.changed());
    let saved = std::fs::read_to_string(&file).expect("saved");
    assert!(saved.contains("meeting"), "{saved}");
}

#[tokio::test]
async fn an_event_another_process_stored_is_read_within_minutes() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    let clock = TestClock::at("2026-03-10 07:40");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    // Stored without a word to the scheduler (as the CLI would): due at 07:45.
    setup
        .store("meeting.ics", &meeting(&alarm("TRIGGER:-PT15M")))
        .await;
    clock.set("2026-03-10 07:45");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
}

#[tokio::test]
async fn a_clock_that_jumps_ahead_and_back_loses_no_reminder() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    setup
        .store("meeting.ics", &meeting(&alarm("TRIGGER:-PT30M")))
        .await;
    let clock = TestClock::at("2026-03-10 07:00");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    // Two hours ahead: due 07:30 for 08:00, which has begun; too late to show.
    clock.set("2026-03-10 09:00");
    scheduler.check().await;
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());
    // Back to the real time: it comes when due.
    clock.set("2026-03-10 07:20");
    scheduler.check().await;
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());
    let calendar = scheduler.plans.values().next().expect("a plan").calendar.0;
    assert_eq!(
        scheduler.fired.checked_until_in(calendar),
        Some(utc("2026-03-10 07:20"))
    );
    clock.set("2026-03-10 07:30");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
}

#[test]
fn an_object_made_to_flood_plans_a_bounded_number_of_reminders() {
    let at_once = |count: usize, extra: &str| {
        let alarms: String = (0..count)
            .map(|minutes| alarm(&format!("TRIGGER:-PT{}M{extra}", minutes + 1)))
            .collect();
        planned(&meeting(&alarms), window("2026-03-10 06:00"), &[])
    };
    // Eight alarms of a component count.
    assert_eq!(at_once(10, "").len(), 8);
    // Eight alarms repeated twelve times: the earliest 64 due times.
    let repeated = at_once(8, "\r\nREPEAT:50\r\nDURATION:PT1M");
    assert_eq!(repeated.len(), MAX_PLANNED);
    // Repetitions a second apart are a minute apart.
    let fast = planned(
        &meeting(&alarm("TRIGGER:-PT15M\r\nREPEAT:2\r\nDURATION:PT1S")),
        window("2026-03-10 06:00"),
        &[],
    );
    assert_eq!(
        dues(&fast),
        [
            utc("2026-03-10 07:45"),
            utc("2026-03-10 07:46"),
            utc("2026-03-10 07:47")
        ]
    );
}

#[tokio::test]
async fn reminders_are_announced_at_most_once_a_minute() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    setup
        .store("first.ics", &meeting(&alarm("TRIGGER:-PT15M")))
        .await;
    let second = meeting(&alarm("TRIGGER:-PT14M30S"))
        .replace("UID:meeting", "UID:second")
        .replace("Planning", "Second");
    setup.store("second.ics", &second).await;
    let third = meeting(&alarm("TRIGGER:-PT14M10S"))
        .replace("UID:meeting", "UID:third")
        .replace("Planning", "Third");
    setup.store("third.ics", &third).await;
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
    // Third due at 07:45:50, second at 07:45:30: both wait until a minute after the first.
    clock.now.fetch_add(30, Ordering::SeqCst);
    assert_eq!(scheduler.check().await, Duration::from_secs(20));
    clock.now.fetch_add(20, Ordering::SeqCst);
    assert_eq!(scheduler.check().await, Duration::from_secs(10));
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());
    clock.now.fetch_add(10, Ordering::SeqCst);
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Second", "Third"]);
}

#[test]
fn each_calendar_plans_a_bounded_number_of_times_shared_out_among_its_events() {
    let entry = planned(
        &meeting(&alarm("TRIGGER:-PT15M")),
        window("2026-03-10 06:00"),
        &[],
    )
    .remove(0);
    let plan = |count: usize, calendar: i64| Plan {
        hash: 0,
        uid: "x".to_owned(),
        made: 0,
        far: false,
        calendar: CalendarId(calendar),
        truncated: false,
        planned: vec![entry.clone(); count],
    };
    let mut plans = HashMap::from([
        (EventId(1), plan(MAX_PLANNED_PER_CALENDAR, 1)),
        (EventId(2), plan(MAX_PLANNED_PER_CALENDAR, 1)),
        (EventId(3), plan(100, 1)),
        (EventId(4), plan(100, 2)),
    ]);
    limit(&mut plans, utc("2026-03-10 06:00"));
    let kept = |id: i64| plans[&EventId(id)].planned.len();
    // The other calendar keeps all; within the crowded one each event has its turn.
    assert_eq!(kept(4), 100);
    assert!(!plans[&EventId(4)].truncated);
    assert_eq!(kept(3), 100);
    assert_eq!(kept(1) + kept(2), MAX_PLANNED_PER_CALENDAR - 100);
    assert_eq!(kept(1), kept(2));
    assert!(plans[&EventId(1)].truncated && plans[&EventId(2)].truncated);
}

#[tokio::test]
async fn alarms_far_from_their_event_come_when_due() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    // The meeting is on 10 March: one alarm at a fixed time and one six weeks before.
    let far = meeting(&format!(
        "{}{}",
        alarm("TRIGGER;VALUE=DATE-TIME:20260105T080000Z"),
        alarm("TRIGGER:-P6W")
    ));
    setup.store("meeting.ics", &far).await;
    let clock = TestClock::at("2026-01-05 07:59");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    clock.set("2026-01-05 08:00");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
    // Six weeks before 09:00 CET is 08:00 UTC on 27 January.
    clock.set("2026-01-27 08:00");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
}

/// [`alarms::far_alarm_nearness`] of the meeting with one alarm, at 06:00 on 5 January.
fn far_at(trigger: &str, action: &str) -> Option<i64> {
    let alarm = alarm(trigger).replace("ACTION:DISPLAY", action);
    alarms::far_alarm_nearness(&meeting(&alarm), window("2026-01-05 06:00"))
}

/// Whether the alarm of a weekly series (of which the start tells nothing) is far.
fn far(trigger: &str) -> bool {
    let weekly = meeting(&format!("RRULE:FREQ=WEEKLY\r\n{}", alarm(trigger)));
    alarms::far_alarm_nearness(&weekly, window("2026-01-05 06:00")).is_some()
}

#[test]
fn absolute_alarms_are_far_when_shown_and_near_now() {
    let at = "TRIGGER;VALUE=DATE-TIME:20260105T080000Z";
    assert_eq!(far_at(at, "ACTION:DISPLAY"), Some(2 * 3_600));
    assert!(far("trigger;value=date-time:20260105T080000Z"));
    assert!(far_at(at, "ACTION:AUDIO").is_some());
    // Not shown, or long past (Apple's "no alert").
    assert_eq!(far_at(at, "ACTION:NONE"), None);
    assert_eq!(far_at(at, "ACTION:EMAIL"), None);
    assert!(!far("TRIGGER;VALUE=DATE-TIME:19760401T005545Z"));
}

#[test]
fn relative_alarms_are_far_by_their_whole_duration() {
    assert!(far("TRIGGER:-P6W"));
    assert!(far("TRIGGER;RELATED=END:P45DT1H"));
    // 720 hours are 30 days.
    assert!(far("TRIGGER:-PT720H"));
    assert!(far("TRIGGER:-P29DT24H"));
    // Folded after the sign.
    assert!(far("TRIGGER:-\r\n P40D"));
    // Unreadable: may be anything.
    assert!(far("TRIGGER:-P1Y"));
    assert!(far("TRIGGER:soon"));
    assert!(!far("TRIGGER:-P1DT2H"));
    assert!(!far("TRIGGER:-PT15M"));
    assert!(!far("trigger:-pt15m"));
    assert!(!far("TRIGGER;RELATED=END:-P29D"));
}

/// Eight alarms of the meeting (08:00 UTC), an hour apart from 00:00, each with twelve
/// repetitions `minutes` apart.
fn crowded(minutes: u32) -> String {
    let alarms: String = (1..=8)
        .map(|hours| {
            alarm(&format!(
                "TRIGGER:-PT{hours}H\r\nREPEAT:12\r\nDURATION:PT{minutes}M"
            ))
        })
        .collect();
    meeting(&alarms)
}

#[test]
fn an_object_with_too_many_alarms_keeps_the_times_nearest_to_now() {
    // 104 due times from 00:00 to 08:00, 5 minutes apart within each hour; at 03:32 the 58
    // after it count first, then the latest past ones: 03:30 down to 03:05.
    let planned = planned(&crowded(5), window("2026-03-10 03:32"), &[]);
    let dues = dues(&planned);
    assert_eq!(dues.len(), MAX_PLANNED);
    assert_eq!(dues[0], utc("2026-03-10 03:05"));
    assert_eq!(dues[MAX_PLANNED - 1], utc("2026-03-10 08:00"));
}

#[tokio::test]
async fn a_plan_cut_short_is_made_anew_once_its_times_have_passed() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    // At midnight the plan holds the times up to 04:11, of 104 up to 08:12.
    setup.store("meeting.ics", &crowded(1)).await;
    let clock = TestClock::at("2026-03-10 00:00");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
    clock.set("2026-03-10 05:00");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
    // The alarm of 05:00 was in the new plan, not one of 04:11 in the old.
    assert!(scheduler.fired.contains(&FiredKey {
        uid: "meeting".to_owned(),
        recurrence: None,
        start: utc("2026-03-10 08:00"),
        due: utc("2026-03-10 05:00"),
    }));
}

#[test]
fn the_days_of_an_end_trigger_are_wall_clock_days_in_the_zone_of_the_end() {
    // A flight from New York (EDT since 8 March) to Berlin, landing 09:00 CEST on 29 March
    // (07:00 UTC); a day before is 09:00 CET, 08:00 UTC, by Berlin's clock (in New York, 24
    // hours before would be 07:00 UTC).
    let text = meeting(&alarm("TRIGGER;RELATED=END:-P1D"))
        .replace(
            "DTSTART;TZID=Europe/Berlin:20260310T090000",
            "DTSTART;TZID=America/New_York:20260328T190000",
        )
        .replace("20260310T100000", "20260329T090000");
    assert_eq!(
        dues(&planned(&text, window("2026-03-28 06:00"), &[])),
        [utc("2026-03-28 08:00")]
    );
}

#[tokio::test]
async fn a_plan_is_made_anew_when_the_event_turns_out_to_have_far_alarms() {
    let setup = Setup::new();
    // Weekly from 10 March, each reminded six weeks before: the alarms come on Tuesdays at
    // 08:00 UTC from 27 January.
    let weekly = meeting(&format!("RRULE:FREQ=WEEKLY\r\n{}", alarm("TRIGGER:-P6W")));
    let event = setup.store("weekly.ics", &weekly).await;
    // On Friday evening the next alarm (10 February) is too far off for the search of far
    // alarms (three days); the event is found by its first occurrence nonetheless.
    let clock = TestClock::at("2026-02-06 20:00");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert!(!scheduler.plans[&event].far);
    // On Saturday it is not: after a change elsewhere the plan is made for far alarms.
    clock.set("2026-02-07 12:00");
    scheduler.changed();
    scheduler.check().await;
    assert!(scheduler.plans[&event].far);
}

#[tokio::test]
async fn a_shared_calendar_full_of_alarms_leaves_the_users_own_reminders() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    // 65 events of 64 planned times each fill the plans of one reading, before the user's.
    for index in 0..65 {
        let crowded = crowded(1).replace("UID:meeting", &format!("UID:spam{index}"));
        setup
            .store_in("shared", true, &format!("spam{index}.ics"), &crowded)
            .await;
    }
    let own = meeting(&alarm("TRIGGER:-PT15M"))
        .replace("UID:meeting", "UID:own")
        .replace("Planning", "Own");
    setup.store_in("personal", false, "own.ics", &own).await;
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Own"]);
}

#[tokio::test]
async fn reminders_beyond_one_announcement_come_with_the_next_the_users_own_first() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    for index in 0..65 {
        let shared = meeting(&alarm("TRIGGER:-PT15M"))
            .replace("UID:meeting", &format!("UID:shared{index}"))
            .replace("Planning", "Shared");
        setup
            .store_in("shared", true, &format!("shared{index}.ics"), &shared)
            .await;
    }
    let own = meeting(&alarm("TRIGGER:-PT15M"))
        .replace("UID:meeting", "UID:own")
        .replace("Planning", "Own");
    setup.store_in("personal", false, "own.ics", &own).await;
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    let first = announced(&mut events);
    assert_eq!(first.len(), 64);
    assert_eq!(summaries(&first)[0], "Own");
    // The two left are neither lost nor shown before a minute has passed.
    clock.now.fetch_add(30, Ordering::SeqCst);
    assert_eq!(scheduler.check().await, Duration::from_secs(30));
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());
    clock.set("2026-03-10 07:46");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Shared", "Shared"]);
}

#[tokio::test]
async fn a_reminder_waiting_for_the_next_announcement_comes_after_a_restart() {
    let mut setup = Setup::new();
    let mut events = setup.engine().subscribe();
    setup
        .store("first.ics", &meeting(&alarm("TRIGGER:-PT15M")))
        .await;
    // At 10:00, reminded at 07:45:30.
    let later = meeting(&alarm("TRIGGER:-PT2H14M30S"))
        .replace("UID:meeting", "UID:later")
        .replace("Planning", "Later")
        .replace("20260310T090000", "20260310T110000")
        .replace("20260310T100000", "20260310T120000");
    setup.store("later.ics", &later).await;
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
    clock.now.fetch_add(30, Ordering::SeqCst);
    scheduler.check().await;
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());
    // Hermod quits before the next announcement and comes back after the grace time.
    drop(scheduler);
    setup.restart();
    let mut events = setup.engine().subscribe();
    clock.set("2026-03-10 08:30");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Later"]);
}

#[tokio::test]
async fn a_flood_in_a_read_only_calendar_does_not_hold_the_time_of_the_last_check() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    // More times than a calendar plans, and more due at 05:01 than one announcement shows.
    for index in 0..17 {
        let crowded = crowded(1).replace("UID:meeting", &format!("UID:spam{index}"));
        setup
            .store_in("shared", true, &format!("spam{index}.ics"), &crowded)
            .await;
    }
    for index in 0..70 {
        let flood = meeting(&alarm("TRIGGER:-PT2H59M"))
            .replace("UID:meeting", &format!("UID:flood{index}"))
            .replace("Planning", "Flood");
        setup
            .store_in("shared", true, &format!("flood{index}.ics"), &flood)
            .await;
    }
    let clock = TestClock::at("2026-03-10 05:00");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    for time in ["05:00", "05:01", "05:02", "06:00", "07:00"] {
        clock.set(&format!("2026-03-10 {time}"));
        scheduler.check().await;
    }
    announced(&mut events);
    let calendar = scheduler.plans.values().next().expect("a plan").calendar.0;
    assert_eq!(
        scheduler.fired.checked_until_in(calendar),
        Some(utc("2026-03-10 07:00"))
    );
    // Synced now: an event of the user's at 10:00, reminded at 06:00 while Hermod ran.
    let synced = meeting(&alarm("TRIGGER:-PT4H"))
        .replace("UID:meeting", "UID:synced")
        .replace("Planning", "Synced")
        .replace("20260310T090000", "20260310T110000")
        .replace("20260310T100000", "20260310T120000");
    setup
        .store_in("personal", false, "synced.ics", &synced)
        .await;
    clock.set("2026-03-10 08:00");
    scheduler.changed();
    scheduler.check().await;
    assert!(!summaries(&announced(&mut events)).contains(&"Synced"));
}

#[tokio::test]
async fn alarms_that_show_nothing_do_not_crowd_out_a_far_one() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    // Many events with Apple's "no alert", and with alarms that show nothing at the time.
    for index in 0..70 {
        let none = meeting(&alarm("TRIGGER;VALUE=DATE-TIME:19760401T005545Z"))
            .replace("ACTION:DISPLAY", "ACTION:NONE")
            .replace("UID:meeting", &format!("UID:none{index}"));
        setup.store(&format!("none{index}.ics"), &none).await;
        let silent = meeting(&alarm("TRIGGER;VALUE=DATE-TIME:20260105T080000Z"))
            .replace("ACTION:DISPLAY", "ACTION:NONE")
            .replace("UID:meeting", &format!("UID:silent{index}"));
        setup.store(&format!("silent{index}.ics"), &silent).await;
    }
    let real = meeting(&alarm("TRIGGER;VALUE=DATE-TIME:20260105T080000Z"));
    setup.store("real.ics", &real).await;
    let clock = TestClock::at("2026-01-05 07:59");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    clock.set("2026-01-05 08:00");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
}

#[tokio::test]
async fn far_alarms_are_looked_for_again_a_while_after_a_change() {
    let setup = Setup::new();
    let clock = TestClock::at("2026-01-05 06:00");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    let far = meeting(&alarm("TRIGGER;VALUE=DATE-TIME:20260105T080000Z"));
    let event = setup.store("meeting.ics", &far).await;
    // Right after the last search, a change waits for the next.
    clock.set("2026-01-05 06:05");
    scheduler.changed();
    scheduler.check().await;
    assert!(!scheduler.far.contains(&event));
    clock.set("2026-01-05 06:15");
    scheduler.check().await;
    assert!(scheduler.far.contains(&event));
}

#[test]
fn of_too_many_alarm_times_the_coming_ones_are_kept_before_those_just_past() {
    // 104 times a minute apart within each hour (00:00 to 00:12, 01:00 to 01:12, ...); at
    // 00:05 the 99 from then on are more than an object plans: those of the last minutes
    // (shown already, if they were to be) give way to the coming ones.
    let dues = dues(&planned(&crowded(1), window("2026-03-10 00:05"), &[]));
    assert_eq!(dues.len(), MAX_PLANNED);
    assert_eq!(dues[0], utc("2026-03-10 00:05"));
}

#[tokio::test]
async fn a_writable_calendar_full_of_reminders_leaves_those_of_another() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    // 70 events of a calendar shared with write access, all reminded at 07:45 for 08:00.
    for index in 0..70 {
        let team = meeting(&alarm("TRIGGER:-PT15M"))
            .replace("UID:meeting", &format!("UID:team{index}"))
            .replace("Planning", "Team");
        setup
            .store_in("team", false, &format!("team{index}.ics"), &team)
            .await;
    }
    // The user's own, also at 07:45, for 08:30: later than all the others.
    let own = meeting(&alarm("TRIGGER:-PT45M"))
        .replace("UID:meeting", "UID:own")
        .replace("Planning", "Own")
        .replace("20260310T090000", "20260310T093000");
    setup.store_in("personal", false, "own.ics", &own).await;
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    let first = announced(&mut events);
    assert_eq!(first.len(), 64);
    assert!(summaries(&first).contains(&"Own"));
}

#[tokio::test]
async fn plans_cut_short_are_kept_for_a_while_in_a_flood() {
    let setup = Setup::new();
    // More times than a calendar plans, coming due every minute from 05:00.
    let mut ids = Vec::new();
    for index in 0..17 {
        let crowded = crowded(1).replace("UID:meeting", &format!("UID:spam{index}"));
        ids.push(setup.store(&format!("spam{index}.ics"), &crowded).await);
    }
    let clock = TestClock::at("2026-03-10 05:00");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    let truncated: Vec<EventId> = ids
        .into_iter()
        .filter(|id| scheduler.plans[id].truncated)
        .collect();
    assert_ne!(truncated, Vec::<EventId>::new());
    // Due again a minute later: the store is read before announcing, the plans stay.
    clock.set("2026-03-10 05:01");
    scheduler.check().await;
    for id in &truncated {
        assert_eq!(scheduler.plans[id].made, utc("2026-03-10 05:00"));
    }
    // Five minutes after they were made they are made anew.
    clock.set("2026-03-10 05:05");
    scheduler.check().await;
    for id in &truncated {
        assert_eq!(scheduler.plans[id].made, utc("2026-03-10 05:05"));
    }
}

#[tokio::test]
async fn a_restart_keeps_the_pace_of_announcements() {
    let mut setup = Setup::new();
    setup
        .store("first.ics", &meeting(&alarm("TRIGGER:-PT15M")))
        .await;
    let second = meeting(&alarm("TRIGGER:-PT14M30S"))
        .replace("UID:meeting", "UID:second")
        .replace("Planning", "Second");
    setup.store("second.ics", &second).await;
    let mut events = setup.engine().subscribe();
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
    drop(scheduler);
    setup.restart();
    let mut events = setup.engine().subscribe();
    clock.now.fetch_add(30, Ordering::SeqCst);
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    assert_eq!(scheduler.check().await, Duration::from_secs(30));
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());
    clock.set("2026-03-10 07:46");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Second"]);
}

#[tokio::test]
async fn a_flood_in_a_writable_calendar_takes_one_turn_and_holds_back_only_itself() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    // 200 events of a calendar shared with write access, all reminded at 07:45.
    let mut flood = EventId(0);
    for index in 0..200 {
        let team = meeting(&alarm("TRIGGER:-PT15M"))
            .replace("UID:meeting", &format!("UID:team{index}"))
            .replace("Planning", "Team");
        flood = setup
            .store_in("team", false, &format!("team{index}.ics"), &team)
            .await;
    }
    let holiday = meeting(&alarm("TRIGGER:-PT15M"))
        .replace("UID:meeting", "UID:holiday")
        .replace("Planning", "Holiday");
    setup
        .store_in("holidays", true, "holiday.ics", &holiday)
        .await;
    let own = meeting(&alarm("TRIGGER:-PT15M"))
        .replace("UID:meeting", "UID:own")
        .replace("Planning", "Own");
    let own = setup.store_in("personal", false, "own.ics", &own).await;
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    let first = summaries(&announced(&mut events))
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(first.len(), 64);
    // One of each calendar first (the writable ones before the read-only one).
    assert_eq!(first[..3], ["Team", "Own", "Holiday"]);
    // The flooded calendar alone stays checked before its alarms left.
    let calendar = |event: EventId| scheduler.plans[&event].calendar.0;
    assert_eq!(
        scheduler.fired.checked_until_in(calendar(flood)),
        Some(utc("2026-03-10 07:45") - 1)
    );
    assert_eq!(
        scheduler.fired.checked_until_in(calendar(own)),
        Some(utc("2026-03-10 07:45"))
    );
}

#[tokio::test]
async fn a_meeting_in_two_calendars_is_shown_once_from_the_users_own() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    let text = meeting(&alarm("TRIGGER:-PT15M"));
    setup.store_in("team", true, "team.ics", &text).await;
    let own = setup.store_in("personal", false, "own.ics", &text).await;
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    let reminders = announced(&mut events);
    assert_eq!(summaries(&reminders), ["Planning"]);
    assert_eq!(reminders[0].event, own.0);
}

#[tokio::test]
async fn events_of_two_feeds_with_one_uid_are_both_shown() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    setup
        .store_in(
            "feed",
            true,
            "first.ics",
            &meeting(&alarm("TRIGGER:-PT15M")),
        )
        .await;
    // Another event that reuses the UID, at 11:00, also reminded at 07:45.
    let other = meeting(&alarm("TRIGGER:-PT2H15M"))
        .replace("Planning", "Other")
        .replace("20260310T090000", "20260310T110000")
        .replace("20260310T100000", "20260310T120000");
    setup
        .store_in("other feed", true, "other.ics", &other)
        .await;
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning", "Other"]);
}

#[test]
fn far_alarms_of_single_events_are_placed_by_their_start() {
    // The meeting is on 10 March, 09:00 in Berlin (read as 09:00 UTC); at 06:00 on 5 January.
    let near = |trigger: &str| far_at(trigger, "ACTION:DISPLAY");
    // 63 days before: 6 January, 09:00, 27 hours off.
    assert_eq!(near("TRIGGER:-P63D"), Some(27 * 3_600));
    // 40 days before is in February: not now.
    assert_eq!(near("TRIGGER:-P40D"), None);
    // Without a DTEND, the end is not read.
    let no_end = meeting(&alarm("TRIGGER;RELATED=END:-P40D")).replace(
        "DTEND;TZID=Europe/Berlin:20260310T100000\r\n",
        "DURATION:PT1H\r\n",
    );
    assert_eq!(
        alarms::far_alarm_nearness(&no_end, window("2026-01-05 06:00")),
        Some(DAY)
    );
    // Two instances of a series without the series: their starts differ.
    let instance = |day: &str| {
        format!(
            "BEGIN:VEVENT\r\nUID:meeting\r\nDTSTAMP:20260101T000000Z\r\n\
             RECURRENCE-ID:202603{day}T080000Z\r\nDTSTART:202603{day}T080000Z\r\n\
             DTEND:202603{day}T090000Z\r\nSUMMARY:Planning\r\n{}END:VEVENT\r\n",
            alarm("TRIGGER:-P40D")
        )
    };
    let overrides = object(&format!("{}{}", instance("10"), instance("17")));
    assert_eq!(
        alarms::far_alarm_nearness(&overrides, window("2026-01-05 06:00")),
        Some(DAY)
    );
    // A series: somewhen.
    let weekly = meeting(&format!("RRULE:FREQ=WEEKLY\r\n{}", alarm("TRIGGER:-P40D")));
    assert_eq!(
        alarms::far_alarm_nearness(&weekly, window("2026-01-05 06:00")),
        Some(DAY)
    );
}

#[tokio::test]
async fn far_alarms_are_planned_until_those_due_soon_are_found() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    // 70 monthly series on the 20th, each reminded 40 days before: on the 11th of a month.
    for index in 0..70 {
        let series = meeting(&format!(
            "RRULE:FREQ=MONTHLY;COUNT=24\r\n{}",
            alarm("TRIGGER:-P40D")
        ))
        .replace("UID:meeting", &format!("UID:series{index}"))
        .replace("20260310T", "20260120T");
        setup.store(&format!("series{index}.ics"), &series).await;
    }
    // Another series, from 15 February, reminded 40 days before: first on 6 January, 08:00
    // UTC. Its text tells no more than the others': it comes after all of them.
    let soon = meeting(&format!(
        "RRULE:FREQ=MONTHLY;COUNT=2\r\n{}",
        alarm("TRIGGER:-P40D")
    ))
    .replace("20260310T", "20260215T");
    setup.store("soon.ics", &soon).await;
    let clock = TestClock::at("2026-01-06 07:59");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    clock.set("2026-01-06 08:00");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
}

#[tokio::test]
async fn an_event_changed_unnoticed_is_read_again_before_it_is_shown() {
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    let event = setup
        .store("meeting.ics", &meeting(&alarm("TRIGGER:-PT15M")))
        .await;
    let clock = TestClock::at("2026-03-10 07:44");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    // Changed by another process: reminded 5 minutes before instead.
    let text = meeting(&alarm("TRIGGER:-PT5M"));
    let window = (utc("2026-01-01 00:00"), utc("2027-01-01 00:00"));
    let read = ical::read(&text, window);
    let changed = NewEvent {
        remote_id: "meeting.ics".to_owned(),
        version: "2".to_owned(),
        ical: text,
        uid: read.uid,
        window,
        occurrences: read.occurrences,
    };
    setup
        .engine()
        .store
        .run(move |store| store.update_event(event, &changed))
        .await
        .expect("updated");
    clock.set("2026-03-10 07:45");
    scheduler.check().await;
    assert_eq!(announced(&mut events), Vec::<EventReminder>::new());
    clock.set("2026-03-10 07:55");
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
}

#[tokio::test]
async fn a_trigger_of_an_absurd_length_is_harmless() {
    let trigger = "TRIGGER:-PT9223372036854775807S";
    assert_eq!(far_at(trigger, "ACTION:DISPLAY"), Some(DAY));
    assert_eq!(
        far_at("TRIGGER:PT9223372036854775807S", "ACTION:DISPLAY"),
        Some(DAY)
    );
    // Nor does it upset the scheduler (and the store's readers) on the way.
    let setup = Setup::new();
    let mut events = setup.engine().subscribe();
    let text = meeting(&format!("{}{}", alarm(trigger), alarm("TRIGGER:-PT15M")));
    setup.store("meeting.ics", &text).await;
    let clock = TestClock::at("2026-03-10 07:45");
    let mut scheduler = setup.engine().reminder_scheduler(clock.clone());
    scheduler.check().await;
    assert_eq!(summaries(&announced(&mut events)), ["Planning"]);
}
