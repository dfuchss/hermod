//! The calendars of DAV accounts against the in-process fake DAV server through the real CalDAV
//! backend: discovery (colors, task lists left out), recurrences with overrides and exceptions
//! across daylight saving time, deletions, an invalidated sync token, a server without
//! `sync-collection`, unreadable objects, and changes guarded by the version.

use chrono::{Datelike, NaiveDate};
use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountId, AgendaItem, AgendaQuery, BackendError, CalendarId, DavAccountConfig, Engine,
    EngineEvent, EngineSettings, Error, EventStatus, ItemCounts, PasswordSource,
};
use std::sync::Arc;
use tempfile::TempDir;

fn cloud() -> AccountId {
    AccountId::new("cloud").expect("account id")
}

struct Password;

impl PasswordSource for Password {
    fn password(&self, _account: &AccountId) -> Result<String, Error> {
        Ok("secret".to_owned())
    }

    fn rejected(&self, _account: &AccountId, _password: &str) {}
}

/// Next year: inside the expansion window (a year back, two ahead) whenever the test runs.
fn year() -> i32 {
    chrono::Utc::now().year() + 1
}

/// UTC seconds of `month`/`day` of next year at `hour`:`minute`.
fn utc(month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    NaiveDate::from_ymd_opt(year(), month, day)
        .and_then(|date| date.and_hms_opt(hour, minute, 0))
        .expect("test date")
        .and_utc()
        .timestamp()
}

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

/// A single event at `month`/`day` of next year, 10:00 to 11:00 UTC.
fn single(uid: &str, summary: &str, month: u32, day: u32) -> String {
    let year = year();
    object(&format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART:{year}{month:02}{day:02}T100000Z\r\nDTEND:{year}{month:02}{day:02}T110000Z\r\n\
         SUMMARY:{summary}\r\nEND:VEVENT\r\n"
    ))
}

/// Weekly on 10 March of next year at 09:00 Berlin, six times; the second instance moved to
/// 14:00 by an override with a higher SEQUENCE, the third one excluded.
fn series() -> String {
    let year = year();
    object(&format!(
        "BEGIN:VEVENT\r\nUID:series\r\nSEQUENCE:1\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART;TZID=Europe/Berlin:{year}0310T090000\r\n\
         DTEND;TZID=Europe/Berlin:{year}0310T100000\r\n\
         RRULE:FREQ=WEEKLY;COUNT=6\r\nEXDATE;TZID=Europe/Berlin:{year}0324T090000\r\n\
         SUMMARY:Planning\r\nEND:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:series\r\nSEQUENCE:2\r\nDTSTAMP:20260101T000000Z\r\n\
         RECURRENCE-ID;TZID=Europe/Berlin:{year}0317T090000\r\n\
         DTSTART;TZID=Europe/Berlin:{year}0317T140000\r\n\
         DTEND;TZID=Europe/Berlin:{year}0317T150000\r\n\
         SUMMARY:Planning (afternoon)\r\nSTATUS:TENTATIVE\r\nEND:VEVENT\r\n"
    ))
}

struct Setup {
    _directory: TempDir,
    dav: FakeDavServer,
    calendar: String,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new() -> Self {
        let directory = TempDir::new().expect("temp dir");
        let dav = FakeDavServer::start("ada", "secret").await;
        let calendar = dav.calendar("personal");
        let mail = FakeServer::new(QRESYNC);
        mail.set_dav_passwords(Arc::new(Password));
        let account = DavAccountConfig {
            id: cloud(),
            url: dav.url(),
            username: "ada".to_owned(),
            contacts: false,
            calendars: true,
            insecure_plain_loopback: false,
        };
        let engine = Engine::open(
            directory.path(),
            Vec::new(),
            FakeConnector(mail),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_dav_accounts(vec![account])
        .expect("DAV accounts");
        Self {
            _directory: directory,
            dav,
            calendar,
            engine,
        }
    }

    fn put(&self, name: &str, data: &str) -> String {
        self.dav.put(&self.calendar, name, data)
    }

    /// Syncs and returns the counts of the default calendar.
    async fn sync(&self) -> ItemCounts {
        let mut events = self.engine.subscribe();
        self.engine.sync_dav(&cloud()).await.expect("sync");
        let mut counts = None;
        while let Ok(event) = events.try_recv() {
            if let EngineEvent::CalendarSynced {
                calendar,
                counts: synced,
                ..
            } = event
                && calendar == "Personal"
            {
                counts = Some(synced);
            }
        }
        counts.expect("the calendar was synced")
    }

    /// The agenda of March and April next year (UTC; floating times as if in UTC).
    async fn spring(&self) -> Vec<AgendaItem> {
        let (start, end) = (utc(3, 1, 0, 0), utc(5, 1, 0, 0));
        self.engine
            .agenda(AgendaQuery {
                start,
                end,
                local_start: start,
                local_end: end,
            })
            .await
            .expect("agenda")
    }

    async fn summaries(&self) -> Vec<String> {
        self.spring()
            .await
            .into_iter()
            .filter_map(|item| item.summary)
            .collect()
    }

    async fn personal(&self) -> CalendarId {
        let calendars = self.engine.calendars().await.expect("calendars");
        let personal = calendars
            .iter()
            .find(|calendar| calendar.name == "Personal")
            .expect("personal calendar");
        CalendarId(personal.id)
    }
}

fn counts(changed: u32, removed: u32, skipped: u32, reset: bool) -> ItemCounts {
    ItemCounts {
        changed,
        removed,
        skipped,
        reset,
    }
}

#[tokio::test]
async fn the_first_sync_stores_calendars_with_events_and_expands_their_recurrences() {
    let setup = Setup::new().await;
    setup.put("series.ics", &series());
    setup.put("dentist.ics", &single("dentist", "Dentist", 4, 20));
    setup
        .dav
        .add_calendar("tasks", "Tasks", Some("#FF0000"), &["VTODO"]);
    setup
        .dav
        .add_calendar("work", "Work", Some("url(x)"), &["VEVENT", "VTODO"]);
    assert_eq!(setup.sync().await, counts(2, 0, 0, false));

    let calendars = setup.engine.calendars().await.expect("calendars");
    let seen: Vec<(&str, Option<&str>, u64)> = calendars
        .iter()
        .map(|calendar| {
            (
                calendar.name.as_str(),
                calendar.color.as_deref(),
                calendar.event_count,
            )
        })
        .collect();
    // The task list is left out; a color that is no color is dropped.
    assert_eq!(
        seen,
        vec![("Personal", Some("#0082c9"), 2), ("Work", None, 0)]
    );
    let accounts = setup.engine.dav_accounts().await.expect("accounts");
    assert_eq!(accounts[0].calendars.len(), 2);

    let agenda = setup.spring().await;
    let seen: Vec<(i64, &str, EventStatus)> = agenda
        .iter()
        .map(|item| {
            (
                item.start,
                item.summary.as_deref().unwrap_or_default(),
                item.status,
            )
        })
        .collect();
    // 09:00 Berlin is 08:00 UTC before the last Sunday of March, 07:00 UTC after it; 24 March
    // is excluded; 17 March is moved to 14:00 (13:00 UTC).
    assert_eq!(
        seen,
        vec![
            (utc(3, 10, 8, 0), "Planning", EventStatus::Confirmed),
            (
                utc(3, 17, 13, 0),
                "Planning (afternoon)",
                EventStatus::Tentative
            ),
            (utc(3, 31, 7, 0), "Planning", EventStatus::Confirmed),
            (utc(4, 7, 7, 0), "Planning", EventStatus::Confirmed),
            (utc(4, 14, 7, 0), "Planning", EventStatus::Confirmed),
            (utc(4, 20, 10, 0), "Dentist", EventStatus::Confirmed),
        ]
    );
    assert_eq!(agenda[0].end - agenda[0].start, 3_600);
    assert_eq!(agenda[0].color.as_deref(), Some("#0082c9"));
    assert_eq!(agenda[0].calendar_name, "Personal");
}

#[tokio::test]
async fn changes_and_deletions_on_the_server_reach_the_agenda() {
    let setup = Setup::new().await;
    let dentist = setup.put("dentist.ics", &single("dentist", "Dentist", 4, 20));
    setup.put("gym.ics", &single("gym", "Gym", 4, 21));
    setup.sync().await;
    assert_eq!(setup.summaries().await, vec!["Dentist", "Gym"]);

    setup.dav.remove(&dentist);
    setup.put("gym.ics", &single("gym", "Gym (moved)", 4, 22));
    assert_eq!(setup.sync().await, counts(1, 1, 0, false));
    assert_eq!(setup.summaries().await, vec!["Gym (moved)"]);
    assert_eq!(setup.sync().await, counts(0, 0, 0, false));
}

#[tokio::test]
async fn an_invalid_token_or_a_server_without_sync_collection_still_syncs_everything() {
    let setup = Setup::new().await;
    setup.put("dentist.ics", &single("dentist", "Dentist", 4, 20));
    setup.sync().await;

    setup.dav.invalidate_sync_tokens();
    let gym = setup.put("gym.ics", &single("gym", "Gym", 4, 21));
    assert_eq!(setup.sync().await, counts(1, 0, 0, true));

    setup.dav.set_sync_collection(false);
    setup.dav.remove(&gym);
    setup.put("run.ics", &single("run", "Run", 4, 23));
    // The stored token is refused once; the ETags are compared from then on.
    assert_eq!(setup.sync().await, counts(1, 1, 0, true));
    setup.put("run.ics", &single("run", "Run (longer)", 4, 23));
    assert_eq!(setup.sync().await, counts(1, 0, 0, false));
    assert_eq!(setup.summaries().await, vec!["Dentist", "Run (longer)"]);
}

#[tokio::test]
async fn unreadable_objects_are_kept_but_not_shown_and_a_gone_calendar_goes() {
    let setup = Setup::new().await;
    setup.put("broken.ics", "this is no calendar");
    setup.put("dentist.ics", &single("dentist", "Dentist", 4, 20));
    assert_eq!(setup.sync().await, counts(2, 0, 1, false));
    assert_eq!(setup.summaries().await, vec!["Dentist"]);
    // Kept: not fetched again.
    assert_eq!(setup.sync().await, counts(0, 0, 0, false));

    setup.dav.remove_collection(&setup.calendar);
    setup.engine.sync_dav(&cloud()).await.expect("sync");
    assert_eq!(
        setup.engine.calendars().await.expect("calendars"),
        Vec::new()
    );
    assert_eq!(setup.summaries().await, Vec::<String>::new());
}

#[tokio::test]
async fn events_are_saved_and_deleted_only_while_the_server_has_the_stored_version() {
    let setup = Setup::new().await;
    let href = setup.put("dentist.ics", &single("dentist", "Dentist", 4, 20));
    setup.sync().await;
    let calendar = setup.personal().await;
    let event = setup.spring().await[0].event;
    let event = hermod_engine::EventId(event);

    let saved = setup
        .engine
        .save_event(
            calendar,
            Some(event),
            single("dentist", "Dentist (new time)", 4, 24),
        )
        .await
        .expect("save");
    assert_eq!(saved, event);
    assert!(
        setup
            .dav
            .data(&href)
            .is_some_and(|data| data.contains("Dentist (new time)"))
    );
    assert_eq!(setup.summaries().await, vec!["Dentist (new time)"]);

    // Another client changes it: the stored version is outdated.
    setup.put("dentist.ics", &single("dentist", "Dentist (theirs)", 4, 25));
    let conflict = setup
        .engine
        .save_event(calendar, Some(event), single("dentist", "Mine", 4, 26))
        .await;
    assert!(
        matches!(conflict, Err(Error::Backend(BackendError::Conflict))),
        "{conflict:?}"
    );
    assert!(matches!(
        setup.engine.delete_event(event).await,
        Err(Error::Backend(BackendError::Conflict))
    ));

    setup.sync().await;
    let event = hermod_engine::EventId(setup.spring().await[0].event);
    setup.engine.delete_event(event).await.expect("delete");
    assert_eq!(setup.dav.data(&href), None);
    assert_eq!(setup.summaries().await, Vec::<String>::new());

    let created = setup
        .engine
        .save_event(calendar, None, single("new", "New", 4, 27))
        .await
        .expect("create");
    let stored = setup.engine.event(created).await.expect("stored");
    assert!(setup.dav.data(&stored.remote_id).is_some());
    assert_eq!(stored.uid.as_deref(), Some("new"));
}

/// The engine on `directory` with the DAV account's switches as given.
fn open_with(
    directory: &std::path::Path,
    dav: &FakeDavServer,
    contacts: bool,
    calendars: bool,
) -> Engine<FakeConnector> {
    let mail = FakeServer::new(QRESYNC);
    mail.set_dav_passwords(Arc::new(Password));
    Engine::open(
        directory,
        Vec::new(),
        FakeConnector(mail),
        EngineSettings::default(),
    )
    .expect("open engine")
    .with_dav_accounts(vec![DavAccountConfig {
        id: cloud(),
        url: dav.url(),
        username: "ada".to_owned(),
        contacts,
        calendars,
        insecure_plain_loopback: false,
    }])
    .expect("DAV accounts")
}

#[tokio::test]
async fn switching_calendars_or_contacts_off_removes_what_they_stored() {
    let directory = TempDir::new().expect("temp dir");
    let dav = FakeDavServer::start("ada", "secret").await;
    dav.put(
        &dav.calendar("personal"),
        "dentist.ics",
        &single("dentist", "Dentist", 4, 20),
    );
    dav.put(
        "/remote.php/dav/addressbooks/users/ada/contacts/",
        "ann.vcf",
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ann\r\nFN:Ann Arbor\r\n\
         EMAIL:ann@example.invalid\r\nEND:VCARD\r\n",
    );
    let suggested = async |engine: &Engine<FakeConnector>| {
        engine
            .search_contacts("arb", 20)
            .await
            .expect("search")
            .len()
    };
    let (start, end) = (utc(3, 1, 0, 0), utc(5, 1, 0, 0));
    let query = AgendaQuery {
        start,
        end,
        local_start: start,
        local_end: end,
    };

    let engine = open_with(directory.path(), &dav, true, true);
    engine.sync_dav(&cloud()).await.expect("sync");
    assert_eq!(engine.agenda(query).await.expect("agenda").len(), 1);
    assert_eq!(suggested(&engine).await, 1);
    engine.shutdown().await;
    drop(engine);

    let engine = open_with(directory.path(), &dav, true, false);
    assert_eq!(engine.agenda(query).await.expect("agenda"), Vec::new());
    assert_eq!(engine.calendars().await.expect("calendars"), Vec::new());
    assert_eq!(suggested(&engine).await, 1, "the contacts stay");
    engine.shutdown().await;
    drop(engine);

    let engine = open_with(directory.path(), &dav, false, false);
    assert_eq!(suggested(&engine).await, 0);
    let accounts = engine.dav_accounts().await.expect("accounts");
    assert!(accounts[0].address_books.is_empty() && accounts[0].calendars.is_empty());
    engine.shutdown().await;
}
