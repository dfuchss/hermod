//! Calendar editing (V1-b) through the engine against a real Nextcloud and Radicale: own events
//! created, edited and deleted; a weekly rule; one occurrence moved or deleted ("This event")
//! and the whole series changed ("All events"), where moving the series start moves its
//! overrides and EXDATEs along; time zones, floating times and all-day events. Each test
//! checks what the server stores and that a fresh engine reads the same back.
//!
//! `scripts/integration.sh calendar_edit` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
use hermod_engine::{
    AgendaItem, AgendaQuery, CalendarId, DavAccountConfig, Engine, EngineSettings, EventDraft,
    EventId, Frequency, OccurrenceRef, Repeat, RepeatEnd,
};
use hermod_testkit::accounts::{Passwords, account_id};
use hermod_testkit::dav::{self, DavServer, USER};
use tempfile::TempDir;

/// Next year: inside the expansion window whenever the test runs.
fn year() -> i16 {
    jiff::tz::TimeZone::UTC
        .to_datetime(jiff::Timestamp::now())
        .year()
        + 1
}

/// UTC seconds of `month`/`day` of next year at `hour`:`minute` UTC.
fn utc(month: i8, day: i8, hour: i8, minute: i8) -> i64 {
    let time = jiff::civil::date(year(), month, day).at(hour, minute, 0, 0);
    jiff::tz::TimeZone::UTC
        .to_timestamp(time)
        .expect("test date")
        .as_second()
}

/// All of next year (UTC and wall clock alike).
fn next_year() -> AgendaQuery {
    let (start, end) = (utc(1, 1, 0, 0), utc(12, 31, 23, 59));
    AgendaQuery {
        start,
        end,
        local_start: start,
        local_end: end,
    }
}

/// The path of a remote id (a URL or a path).
fn path_of(id: &str) -> String {
    match id.strip_prefix("http://") {
        Some(rest) => rest
            .find('/')
            .map_or_else(|| "/".to_owned(), |slash| rest[slash..].to_owned()),
        None => id.to_owned(),
    }
}

/// Every one of `expected` is in `text`.
fn assert_has(text: &str, expected: &[&str]) {
    let missing: Vec<&&str> = expected
        .iter()
        .filter(|item| !text.contains(**item))
        .collect();
    assert!(missing.is_empty(), "{missing:?} missing:\n{text}");
}

/// An engine with a DAV account (calendars only) on the server, on a temporary directory.
struct Setup<'a> {
    server: &'a DavServer,
    _data: TempDir,
    engine: Engine<FakeConnector>,
}

impl<'a> Setup<'a> {
    async fn new(server: &'a DavServer) -> Self {
        let data = TempDir::new().expect("temp dir");
        let mail = FakeServer::new(PLAIN);
        mail.set_dav_passwords(Passwords::new(&server.password));
        let account = DavAccountConfig {
            id: account_id(),
            url: server.url(),
            username: USER.to_owned(),
            contacts: false,
            calendars: true,
            insecure_plain_loopback: false,
            invitations_by: hermod_engine::InvitationsBy::default(),
            collections: hermod_engine::DavCollections::default(),
        };
        let engine = Engine::open(
            data.path(),
            Vec::new(),
            FakeConnector(mail),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_dav_accounts(vec![account])
        .expect("DAV account");
        let setup = Self {
            server,
            _data: data,
            engine,
        };
        setup.sync().await;
        setup
    }

    async fn sync(&self) {
        self.engine.sync_dav(&account_id()).await.expect("sync");
    }

    async fn replay(&self) {
        self.engine.replay_dav(&account_id()).await.expect("replay");
    }

    /// The writable calendar named `Personal` (the default one).
    async fn calendar(&self) -> CalendarId {
        let calendars = self.engine.calendars().await.expect("calendars");
        let found = calendars
            .iter()
            .find(|calendar| calendar.name == "Personal" && !calendar.read_only);
        CalendarId(
            found
                .unwrap_or_else(|| panic!("Personal in {calendars:?}"))
                .id,
        )
    }

    /// Creates the event and replays it; returns it and what the server stores.
    async fn create(&self, draft: &EventDraft) -> (EventId, String) {
        let event = self.engine.create_event(draft).await.expect("create");
        self.replay().await;
        (event, self.stored(event).await)
    }

    /// The server's copy of the event.
    async fn stored(&self, event: EventId) -> String {
        let stored = self.engine.event(event).await.expect("stored");
        self.server.get(&path_of(&stored.remote_id)).await
    }

    async fn path(&self, event: EventId) -> String {
        path_of(&self.engine.event(event).await.expect("stored").remote_id)
    }

    /// The occurrences of `event` next year, by start.
    async fn occurrences(&self, event: EventId) -> Vec<AgendaItem> {
        let mut items = self.engine.agenda(next_year()).await.expect("agenda");
        items.retain(|item| item.event == event.0);
        items
    }

    /// The occurrences next year of events called `summary`.
    async fn occurrences_named(&self, summary: &str) -> Vec<AgendaItem> {
        let mut items = self.engine.agenda(next_year()).await.expect("agenda");
        items.retain(|item| item.summary.as_deref() == Some(summary));
        items
    }

    async fn update(&self, event: EventId, occurrence: Option<OccurrenceRef>, draft: &EventDraft) {
        self.engine
            .update_event(event, occurrence, draft)
            .await
            .expect("update");
        self.replay().await;
    }

    async fn draft(&self, event: EventId, occurrence: Option<OccurrenceRef>) -> EventDraft {
        let details = self.engine.event_details(event, occurrence).await;
        details.expect("details").draft
    }

    async fn shutdown(self) {
        self.engine.shutdown().await;
    }
}

fn occurrence(item: &AgendaItem) -> OccurrenceRef {
    OccurrenceRef {
        start: item.start,
        floating: item.floating,
    }
}

fn draft(calendar: CalendarId, summary: &str, start: &str, end: &str) -> EventDraft {
    EventDraft {
        calendar: calendar.0,
        summary: summary.to_owned(),
        location: String::new(),
        description: String::new(),
        all_day: false,
        start: start.to_owned(),
        end: end.to_owned(),
        time_zone: Some("Europe/Berlin".to_owned()),
        repeat: None,
        custom_repeat: false,
        reminder_minutes: Some(10),
        attendees: Vec::new(),
    }
}

/// A fresh engine reads the event the server stores at `path` with the same fields.
async fn reads_the_same(server: &DavServer, summary: &str, expected: &EventDraft) {
    let fresh = Setup::new(server).await;
    let (start, end) = (utc(1, 1, 0, 0), utc(12, 31, 23, 59));
    let query = AgendaQuery {
        start,
        end,
        local_start: start,
        local_end: end,
    };
    let items = fresh.engine.agenda(query).await.expect("agenda");
    let item = items
        .iter()
        .find(|item| item.summary.as_deref() == Some(summary));
    let event = EventId(
        item.unwrap_or_else(|| panic!("{summary} in {items:?}"))
            .event,
    );
    assert_eq!(&fresh.draft(event, None).await, expected);
    fresh.shutdown().await;
}

/// An event with a zone and a reminder: stored with TZID and VTIMEZONE; an edit bumps
/// SEQUENCE; a deletion removes it.
async fn creates_edits_and_deletes(server: &DavServer) {
    let setup = Setup::new(server).await;
    let year = year();
    let mut fields = draft(
        setup.calendar().await,
        "Rowing",
        &format!("{year}-04-06T18:00"),
        &format!("{year}-04-06T19:30"),
    );
    let (event, text) = setup.create(&fields).await;
    let start = format!("DTSTART;TZID=Europe/Berlin:{year}0406T180000");
    let begin = ["BEGIN:VTIMEZONE", "TZID:Europe/Berlin", "TRIGGER:-PT10M"];
    assert_has(&text, &[&start, begin[0], begin[1], begin[2], "SEQUENCE:0"]);
    // 18:00 in Berlin summer time is 16:00 UTC.
    assert_eq!(setup.occurrences(event).await[0].start, utc(4, 6, 16, 0));

    "Rowing (indoor)".clone_into(&mut fields.summary);
    "Gym".clone_into(&mut fields.location);
    setup.update(event, None, &fields).await;
    assert_has(
        &setup.stored(event).await,
        &["SEQUENCE:1", "LOCATION:Gym", "SUMMARY:Rowing (indoor)"],
    );
    reads_the_same(server, "Rowing (indoor)", &fields).await;

    let path = setup.path(event).await;
    setup.engine.delete_event(event).await.expect("delete");
    setup.replay().await;
    assert!(!server.exists(&path).await, "{path} is still there");
    setup.shutdown().await;
}

/// Weekly from 10 March, 09:00 Berlin, six times (across the change to summer time).
fn weekly(calendar: CalendarId) -> EventDraft {
    let year = year();
    EventDraft {
        repeat: Some(Repeat {
            frequency: Frequency::Weekly,
            interval: 1,
            weekdays: Vec::new(),
            end: RepeatEnd::Count(6),
        }),
        ..draft(
            calendar,
            "Planning",
            &format!("{year}-03-10T09:00"),
            &format!("{year}-03-10T10:00"),
        )
    }
}

/// The weekly rule is stored and expanded in local time across the change to summer time.
async fn creates_a_series(setup: &Setup<'_>) -> EventId {
    let (event, text) = setup.create(&weekly(setup.calendar().await)).await;
    let year = year();
    let start = format!("DTSTART;TZID=Europe/Berlin:{year}0310T090000");
    assert_has(&text, &[&start, "RRULE:FREQ=WEEKLY;COUNT=6"]);
    let starts: Vec<i64> = setup
        .occurrences(event)
        .await
        .iter()
        .map(|item| item.start)
        .collect();
    // 10 and 17 and 24 March in winter time (08:00 UTC), then summer time (07:00 UTC).
    let expected = [
        utc(3, 10, 8, 0),
        utc(3, 17, 8, 0),
        utc(3, 24, 8, 0),
        utc(3, 31, 7, 0),
        utc(4, 7, 7, 0),
        utc(4, 14, 7, 0),
    ];
    assert_eq!(starts, expected);
    event
}

/// "This event": the second occurrence moves to 11:00 (an override), the third is deleted
/// (an EXDATE).
async fn changes_single_occurrences(setup: &Setup<'_>, event: EventId) {
    let items = setup.occurrences(event).await;
    let (second, third) = (occurrence(&items[1]), occurrence(&items[2]));
    let year = year();
    let moved = EventDraft {
        summary: "Planning (moved)".to_owned(),
        start: format!("{year}-03-17T11:00"),
        end: format!("{year}-03-17T12:00"),
        ..setup.draft(event, Some(second)).await
    };
    setup.update(event, Some(second), &moved).await;
    setup
        .engine
        .delete_event_occurrence(event, third)
        .await
        .expect("delete one");
    setup.replay().await;
    let text = setup.stored(event).await;
    let recurrence = format!("RECURRENCE-ID;TZID=Europe/Berlin:{year}0317T090000");
    let override_start = format!("DTSTART;TZID=Europe/Berlin:{year}0317T110000");
    let exdate = format!("EXDATE;TZID=Europe/Berlin:{year}0324T090000");
    assert_has(&text, &[&recurrence, &override_start, &exdate]);
    assert_eq!(setup.occurrences(event).await.len(), 5);
}

/// "All events": renamed and moved to 10:00; the override and the EXDATE move along (the
/// override keeps the time the user gave it), SEQUENCE goes up.
async fn changes_the_whole_series(setup: &Setup<'_>, event: EventId) {
    let year = year();
    let series = EventDraft {
        summary: "Weekly planning".to_owned(),
        start: format!("{year}-03-10T10:00"),
        end: format!("{year}-03-10T11:00"),
        ..setup.draft(event, None).await
    };
    setup.update(event, None, &series).await;
    let text = setup.stored(event).await;
    let expected = [
        format!("DTSTART;TZID=Europe/Berlin:{year}0310T100000"),
        format!("RECURRENCE-ID;TZID=Europe/Berlin:{year}0317T100000"),
        format!("DTSTART;TZID=Europe/Berlin:{year}0317T110000"),
        format!("EXDATE;TZID=Europe/Berlin:{year}0324T100000"),
        "SUMMARY:Planning (moved)".to_owned(),
    ];
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
    assert_has(&text, &expected);
    assert!(!text.contains("0324T090000"), "{text}");
    let items = setup.occurrences(event).await;
    let starts: Vec<i64> = items.iter().map(|item| item.start).collect();
    // The override at 11:00 Berlin (10:00 UTC); the rest at 10:00 Berlin.
    let expected = [
        utc(3, 10, 9, 0),
        utc(3, 17, 10, 0),
        utc(3, 31, 8, 0),
        utc(4, 7, 8, 0),
        utc(4, 14, 8, 0),
    ];
    assert_eq!(starts, expected);
    reads_the_same(setup.server, "Weekly planning", &series).await;
}

async fn edits_a_series(server: &DavServer) {
    let setup = Setup::new(server).await;
    let event = creates_a_series(&setup).await;
    changes_single_occurrences(&setup, event).await;
    changes_the_whole_series(&setup, event).await;
    setup.shutdown().await;
}

/// All day across the change to summer time: DATE values with an exclusive end, four whole
/// days in the agenda.
async fn stores_all_day_events(setup: &Setup<'_>) {
    let year = year();
    let holiday = EventDraft {
        all_day: true,
        time_zone: None,
        reminder_minutes: None,
        ..draft(
            setup.calendar().await,
            "Easter trip",
            &format!("{year}-03-26"),
            &format!("{year}-03-29"),
        )
    };
    let (event, text) = setup.create(&holiday).await;
    let start = format!("DTSTART;VALUE=DATE:{year}0326");
    let end = format!("DTEND;VALUE=DATE:{year}0330");
    assert_has(&text, &[&start, &end]);
    let item = &setup.occurrences(event).await[0];
    assert!(item.all_day && item.floating, "{item:?}");
    assert_eq!(item.end - item.start, 4 * 86_400);
    reads_the_same(setup.server, "Easter trip", &holiday).await;
}

/// Another zone (New York) and a floating time.
async fn stores_zones_and_floating_times(setup: &Setup<'_>) {
    let year = year();
    let calendar = setup.calendar().await;
    let new_york = EventDraft {
        time_zone: Some("America/New_York".to_owned()),
        ..draft(
            calendar,
            "Call with New York",
            &format!("{year}-07-01T09:30"),
            &format!("{year}-07-01T10:00"),
        )
    };
    let (event, text) = setup.create(&new_york).await;
    let start = format!("DTSTART;TZID=America/New_York:{year}0701T093000");
    assert_has(&text, &[&start, "TZID:America/New_York"]);
    // 09:30 EDT is 13:30 UTC.
    assert_eq!(setup.occurrences(event).await[0].start, utc(7, 1, 13, 30));
    reads_the_same(setup.server, "Call with New York", &new_york).await;

    let floating = EventDraft {
        time_zone: None,
        ..draft(
            calendar,
            "Wherever I am",
            &format!("{year}-07-02T08:00"),
            &format!("{year}-07-02T09:00"),
        )
    };
    let (event, text) = setup.create(&floating).await;
    assert_has(&text, &[&format!("DTSTART:{year}0702T080000\r\n")]);
    let item = &setup.occurrences(event).await[0];
    assert!(item.floating && item.start == utc(7, 2, 8, 0), "{item:?}");
    reads_the_same(setup.server, "Wherever I am", &floating).await;
}

/// An all-day weekly series until a day: UNTIL and EXDATE as DATE values, and moving the
/// series one day later moves the EXDATE along.
async fn edits_an_all_day_series(setup: &Setup<'_>) {
    let year = year();
    let series = EventDraft {
        all_day: true,
        time_zone: None,
        reminder_minutes: None,
        repeat: Some(Repeat {
            frequency: Frequency::Weekly,
            interval: 1,
            weekdays: Vec::new(),
            end: RepeatEnd::Until(format!("{year}-06-22")),
        }),
        ..draft(
            setup.calendar().await,
            "Garden day",
            &format!("{year}-06-01"),
            &format!("{year}-06-01"),
        )
    };
    let (event, text) = setup.create(&series).await;
    let until = format!("RRULE:FREQ=WEEKLY;UNTIL={year}0622");
    assert_has(&text, &[&format!("DTSTART;VALUE=DATE:{year}0601"), &until]);
    let items = setup.occurrences(event).await;
    assert_eq!(items.len(), 4, "{items:?}");
    let second = occurrence(&items[1]);
    setup
        .engine
        .delete_event_occurrence(event, second)
        .await
        .expect("delete one");
    setup.replay().await;
    let exdate = format!("EXDATE;VALUE=DATE:{year}0608");
    assert_has(&setup.stored(event).await, &[&exdate]);

    let moved = EventDraft {
        start: format!("{year}-06-02"),
        end: format!("{year}-06-02"),
        ..setup.draft(event, None).await
    };
    setup.update(event, None, &moved).await;
    let text = setup.stored(event).await;
    let expected = [
        format!("DTSTART;VALUE=DATE:{year}0602"),
        format!("EXDATE;VALUE=DATE:{year}0609"),
    ];
    assert_has(&text, &[&expected[0], &expected[1]]);
    assert_eq!(setup.occurrences(event).await.len(), 2);
    // The series moves along to the Tuesday of the new start.
    reads_the_same(setup.server, "Garden day", &a_day_later(&moved)).await;
}

/// `draft` with its weekly weekdays one day later.
fn a_day_later(draft: &EventDraft) -> EventDraft {
    let mut later = draft.clone();
    if let Some(repeat) = &mut later.repeat {
        for day in &mut repeat.weekdays {
            *day = (*day + 1) % 7;
        }
    }
    later
}

/// A floating daily series with one occurrence changed, then put into a zone for all events:
/// the override's RECURRENCE-ID follows the new DTSTART form.
async fn puts_a_floating_series_into_a_zone(setup: &Setup<'_>) {
    let year = year();
    let series = EventDraft {
        time_zone: None,
        repeat: Some(Repeat {
            frequency: Frequency::Daily,
            interval: 1,
            weekdays: Vec::new(),
            end: RepeatEnd::Count(3),
        }),
        ..draft(
            setup.calendar().await,
            "Stretching",
            &format!("{year}-08-03T07:00"),
            &format!("{year}-08-03T07:30"),
        )
    };
    let (event, _) = setup.create(&series).await;
    let items = setup.occurrences(event).await;
    let second = occurrence(&items[1]);
    let changed = EventDraft {
        location: "Park".to_owned(),
        ..setup.draft(event, Some(second)).await
    };
    setup.update(event, Some(second), &changed).await;
    assert_has(
        &setup.stored(event).await,
        &[&format!("RECURRENCE-ID:{year}0804T070000\r\n")],
    );
    let zoned = EventDraft {
        time_zone: Some("Europe/Berlin".to_owned()),
        ..setup.draft(event, None).await
    };
    setup.update(event, None, &zoned).await;
    let text = setup.stored(event).await;
    let expected = [
        format!("DTSTART;TZID=Europe/Berlin:{year}0803T070000"),
        format!("RECURRENCE-ID;TZID=Europe/Berlin:{year}0804T070000"),
        "LOCATION:Park".to_owned(),
    ];
    assert_has(&text, &[&expected[0], &expected[1], &expected[2]]);
    let starts: Vec<i64> = setup
        .occurrences(event)
        .await
        .iter()
        .map(|item| item.start)
        .collect();
    assert_eq!(starts, [utc(8, 3, 5, 0), utc(8, 4, 5, 0), utc(8, 5, 5, 0)]);
    reads_the_same(setup.server, "Stretching", &zoned).await;
}

async fn edits_more_series(server: &DavServer) {
    let setup = Setup::new(server).await;
    edits_an_all_day_series(&setup).await;
    puts_a_floating_series_into_a_zone(&setup).await;
    setup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_all_day_and_floating_series_are_edited() {
    edits_more_series(&*dav::nextcloud().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_all_day_and_floating_series_are_edited() {
    edits_more_series(&*dav::radicale().await).await;
}

async fn stores_times(server: &DavServer) {
    let setup = Setup::new(server).await;
    stores_all_day_events(&setup).await;
    stores_zones_and_floating_times(&setup).await;
    setup.shutdown().await;
}

/// Bea's event on 10 March of next year.
fn shared_event() -> String {
    let year = year();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//hermod-testkit//EN\r\nBEGIN:VEVENT\r\n\
         UID:shared-event\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:{year}0310T100000Z\r\n\
         DTEND:{year}0310T110000Z\r\nSUMMARY:Bea's event\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

const SHARED_CARD: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:shared-bea\r\nFN:Bea\r\n\
    EMAIL:bea@example.org\r\nEND:VCARD\r\n";

/// A calendar another user shares read-only: shown as such, its events locked; editing or
/// deleting them is refused and nothing is queued.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_calendars_shared_read_only_refuse_changes() {
    let server = dav::nextcloud().await;
    server.share_read_only(SHARED_CARD, &shared_event()).await;
    let setup = Setup::new(&server).await;
    let calendars = setup.engine.calendars().await.expect("calendars");
    let shared = calendars.iter().find(|calendar| calendar.read_only);
    let shared = shared.unwrap_or_else(|| panic!("a read-only calendar in {calendars:?}"));
    assert_eq!(shared.event_count, 1, "{shared:?}");
    let event = EventId(setup.occurrences_named("Bea's event").await[0].event);
    let details = setup
        .engine
        .event_details(event, None)
        .await
        .expect("details");
    assert!(details.locked.is_some_and(|why| why.contains("read-only")));
    let mut fields = details.draft;
    "Mine".clone_into(&mut fields.summary);
    assert!(
        setup
            .engine
            .update_event(event, None, &fields)
            .await
            .is_err()
    );
    assert!(setup.engine.delete_event(event).await.is_err());
    assert_eq!(
        setup.engine.pending_dav_changes().await.expect("pending"),
        []
    );
    setup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_events_are_created_edited_and_deleted() {
    creates_edits_and_deletes(&*dav::nextcloud().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_events_are_created_edited_and_deleted() {
    creates_edits_and_deletes(&*dav::radicale().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_series_are_edited_one_occurrence_or_all() {
    edits_a_series(&*dav::nextcloud().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_series_are_edited_one_occurrence_or_all() {
    edits_a_series(&*dav::radicale().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_stores_zones_floating_times_and_all_day_events() {
    stores_times(&*dav::nextcloud().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_stores_zones_floating_times_and_all_day_events() {
    stores_times(&*dav::radicale().await).await;
}
