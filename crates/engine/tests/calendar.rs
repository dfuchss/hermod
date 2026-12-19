//! The calendars of DAV accounts against the in-process fake DAV server through the real CalDAV
//! backend: discovery (colors, task lists left out), recurrences with overrides and exceptions
//! across daylight saving time, deletions, an invalidated sync token, a server without
//! `sync-collection`, unreadable objects, changes queued and guarded by the version, and the
//! event editor (zones, all-day events across daylight saving time, SEQUENCE, one occurrence
//! or the whole series).

use chrono::{Datelike, NaiveDate};
use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountId, AgendaItem, AgendaQuery, CalendarId, ConflictChoice, DavAccountConfig, DavItemKind,
    DavProblem, Engine, EngineEvent, EngineSettings, Error, EventDraft, EventId, EventStatus,
    InvitationResponse, ItemCounts, OccurrenceRef, PasswordSource,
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
        Self::with_login("ada").await
    }

    /// The DAV account (and no mail account) logs in as `login`.
    async fn with_login(login: &str) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let dav = FakeDavServer::start(login, "secret").await;
        let calendar = dav.calendar("personal");
        let mail = FakeServer::new(QRESYNC);
        mail.set_dav_passwords(Arc::new(Password));
        let account = DavAccountConfig {
            id: cloud(),
            url: dav.url(),
            username: login.to_owned(),
            contacts: false,
            calendars: true,
            insecure_plain_loopback: false,
            invitations_by: hermod_engine::InvitationsBy::default(),
            collections: hermod_engine::DavCollections::default(),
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

    async fn replay(&self) {
        self.engine.replay_dav(&cloud()).await.expect("replay");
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

/// An event at `month`/`day` of next year organized by `organizer`, with Bob invited.
fn organized(uid: &str, summary: &str, day: u32, organizer: &str) -> String {
    let year = year();
    object(&format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART:{year}04{day:02}T100000Z\r\nDTEND:{year}04{day:02}T110000Z\r\n\
         SUMMARY:{summary}\r\nORGANIZER;CN=Me:mailto:{organizer}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:bob@example.invalid\r\nEND:VEVENT\r\n"
    ))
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
async fn events_are_queued_and_a_conflict_waits_for_the_users_choice() {
    let setup = Setup::new().await;
    let href = setup.put("dentist.ics", &single("dentist", "Dentist", 4, 20));
    setup.sync().await;
    let calendar = setup.personal().await;
    let event = EventId(setup.spring().await[0].event);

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
    // In the agenda at once, on the server after the replay.
    assert_eq!(setup.summaries().await, vec!["Dentist (new time)"]);
    setup.replay().await;
    assert!(
        setup
            .dav
            .data(&href)
            .is_some_and(|data| data.contains("Dentist (new time)"))
    );

    // Another client changes it: the change waits for the user.
    setup.put("dentist.ics", &single("dentist", "Dentist (theirs)", 4, 25));
    setup
        .engine
        .save_event(calendar, Some(event), single("dentist", "Mine", 4, 26))
        .await
        .expect("saved here");
    setup.replay().await;
    let conflicts = setup.engine.dav_conflicts().await.expect("conflicts");
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(conflicts[0].problem, DavProblem::ChangedThere);
    assert_eq!(conflicts[0].kind, DavItemKind::Event);
    assert!(
        setup
            .dav
            .data(&href)
            .is_some_and(|data| data.contains("Dentist (theirs)"))
    );
    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::TakeTheirs)
        .await
        .expect("take theirs");
    assert_eq!(setup.summaries().await, vec!["Dentist (theirs)"]);
    assert_eq!(
        setup.engine.dav_conflicts().await.expect("conflicts"),
        Vec::new()
    );
}

#[tokio::test]
async fn a_deleted_event_leaves_the_server_and_a_created_one_arrives() {
    let setup = Setup::new().await;
    let href = setup.put("dentist.ics", &single("dentist", "Dentist", 4, 20));
    setup.sync().await;
    let calendar = setup.personal().await;
    let event = EventId(setup.spring().await[0].event);

    setup.engine.delete_event(event).await.expect("delete");
    assert_eq!(setup.summaries().await, Vec::<String>::new());
    setup.replay().await;
    assert_eq!(setup.dav.data(&href), None);

    let created = setup
        .engine
        .save_event(calendar, None, single("new", "New", 4, 27))
        .await
        .expect("create");
    setup.replay().await;
    let stored = setup.engine.event(created).await.expect("stored");
    assert!(setup.dav.data(&stored.remote_id).is_some());
    assert_eq!(stored.uid.as_deref(), Some("new"));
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

#[tokio::test]
async fn the_editor_creates_and_changes_events_with_a_zone_and_a_higher_sequence() {
    let setup = Setup::new().await;
    setup.sync().await;
    let calendar = setup.personal().await;
    let year = year();
    let mut fields = draft(
        calendar,
        "Rowing",
        &format!("{year}-04-06T18:00"),
        &format!("{year}-04-06T19:30"),
    );
    let event = setup.engine.create_event(&fields).await.expect("create");
    setup.replay().await;
    let stored = setup.engine.event(event).await.expect("stored");
    let text = setup.dav.data(&stored.remote_id).expect("on the server");
    for expected in [
        format!("DTSTART;TZID=Europe/Berlin:{year}0406T180000"),
        "BEGIN:VTIMEZONE".to_owned(),
        "TRIGGER:-PT10M".to_owned(),
        "SEQUENCE:0".to_owned(),
    ] {
        assert!(text.contains(&expected), "{expected} missing:\n{text}");
    }
    // 18:00 in Berlin summer time is 16:00 UTC.
    assert_eq!(setup.spring().await[0].start, utc(4, 6, 16, 0));

    let details = setup
        .engine
        .event_details(event, None)
        .await
        .expect("details");
    assert_eq!(details.draft, fields);
    assert_eq!(details.locked, None);
    fields.summary = "Rowing (indoor)".to_owned();
    fields.location = "Gym".to_owned();
    setup
        .engine
        .update_event(event, None, &fields)
        .await
        .expect("update");
    setup.replay().await;
    let text = setup.dav.data(&stored.remote_id).expect("on the server");
    assert!(
        text.contains("SEQUENCE:1") && text.contains("LOCATION:Gym"),
        "{text}"
    );
    assert_eq!(setup.summaries().await, vec!["Rowing (indoor)"]);
}

#[tokio::test]
async fn one_occurrence_or_the_whole_series_is_changed_or_deleted() {
    let setup = Setup::new().await;
    let href = setup.put("series.ics", &series());
    setup.sync().await;
    let event = EventId(setup.spring().await[0].event);
    // 31 March, 09:00 in Berlin summer time.
    let fourth = OccurrenceRef {
        start: utc(3, 31, 7, 0),
        floating: false,
    };
    let details = setup
        .engine
        .event_details(event, Some(fourth))
        .await
        .expect("details");
    assert!(details.recurring && !details.changed_occurrence);
    let year = year();
    assert_eq!(details.draft.start, format!("{year}-03-31T09:00"));
    let moved = EventDraft {
        summary: "Planning (moved)".to_owned(),
        start: format!("{year}-03-31T11:00"),
        end: format!("{year}-03-31T12:00"),
        ..details.draft
    };
    setup
        .engine
        .update_event(event, Some(fourth), &moved)
        .await
        .expect("one occurrence");
    setup.replay().await;
    let text = setup.dav.data(&href).expect("on the server");
    assert!(
        text.contains(&format!(
            "RECURRENCE-ID;TZID=Europe/Berlin:{year}0331T090000"
        )),
        "{text}"
    );
    let starts: Vec<i64> = setup.spring().await.iter().map(|item| item.start).collect();
    assert!(starts.contains(&utc(3, 31, 9, 0)) && !starts.contains(&utc(3, 31, 7, 0)));
}

#[tokio::test]
async fn the_whole_series_is_renamed_but_for_its_overrides() {
    let setup = Setup::new().await;
    let href = setup.put("series.ics", &series());
    setup.sync().await;
    let event = EventId(setup.spring().await[0].event);
    let fourth = OccurrenceRef {
        start: utc(3, 31, 7, 0),
        floating: false,
    };
    let details = setup
        .engine
        .event_details(event, Some(fourth))
        .await
        .expect("details");
    let moved = EventDraft {
        summary: "Planning (moved)".to_owned(),
        ..details.draft
    };
    setup
        .engine
        .update_event(event, Some(fourth), &moved)
        .await
        .expect("one occurrence");
    setup.replay().await;

    // The whole series: a new title everywhere but the overrides, SEQUENCE one higher.
    let series_fields = setup
        .engine
        .event_details(event, None)
        .await
        .expect("series")
        .draft;
    let renamed = EventDraft {
        summary: "Weekly planning".to_owned(),
        ..series_fields
    };
    setup
        .engine
        .update_event(event, None, &renamed)
        .await
        .expect("series");
    setup.replay().await;
    let text = setup.dav.data(&href).expect("on the server");
    assert!(text.contains("SEQUENCE:2"), "{text}");
    let summaries = setup.summaries().await;
    assert_eq!(
        summaries
            .iter()
            .filter(|summary| *summary == "Weekly planning")
            .count(),
        3
    );
}

#[tokio::test]
async fn deleting_a_changed_occurrence_adds_an_exdate_and_drops_its_override() {
    let setup = Setup::new().await;
    let href = setup.put("series.ics", &series());
    setup.sync().await;
    let event = EventId(setup.spring().await[0].event);
    let year = year();
    // The override moved 17 March from 09:00 to 14:00 Berlin (13:00 UTC).
    let moved = OccurrenceRef {
        start: utc(3, 17, 13, 0),
        floating: false,
    };
    setup
        .engine
        .delete_event_occurrence(event, moved)
        .await
        .expect("delete one");
    setup.replay().await;
    let text = setup.dav.data(&href).expect("on the server");
    assert!(
        text.contains(&format!("EXDATE;TZID=Europe/Berlin:{year}0317T090000")),
        "{text}"
    );
    assert!(!text.contains("RECURRENCE-ID"), "{text}");
    assert_eq!(setup.spring().await.len(), 4);
}

#[tokio::test]
async fn an_all_day_event_across_the_change_to_summer_time_keeps_whole_days() {
    let setup = Setup::new().await;
    setup.sync().await;
    let calendar = setup.personal().await;
    let year = year();
    let holiday = EventDraft {
        all_day: true,
        time_zone: None,
        reminder_minutes: None,
        ..draft(
            calendar,
            "Easter trip",
            &format!("{year}-03-26"),
            &format!("{year}-03-29"),
        )
    };
    let event = setup.engine.create_event(&holiday).await.expect("create");
    setup.replay().await;
    let stored = setup.engine.event(event).await.expect("stored");
    let text = setup.dav.data(&stored.remote_id).expect("on the server");
    assert!(
        text.contains(&format!("DTSTART;VALUE=DATE:{year}0326")),
        "{text}"
    );
    assert!(
        text.contains(&format!("DTEND;VALUE=DATE:{year}0330")),
        "{text}"
    );
    let item = &setup.spring().await[0];
    assert!(item.all_day && item.floating);
    assert_eq!(item.end - item.start, 4 * 86_400);
    let details = setup
        .engine
        .event_details(event, None)
        .await
        .expect("details");
    assert_eq!(details.draft, holiday);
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
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: hermod_engine::DavCollections::default(),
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

/// A calendar account only (a gateway login that is no address of the user's): the events the
/// user organizes at the calendar address the server lists, or at the login, are theirs to
/// change; a group calendar's stay invitations.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn with_only_a_calendar_account_my_own_events_are_mine_to_change() {
    let setup = Setup::with_login("ys0704@kit.example").await;
    setup.dav.set_auto_schedule(true);
    setup
        .dav
        .set_calendar_addresses(&["dominik.fuchss@kit.example"]);
    for (uid, summary, hour, organizer) in [
        ("mine", "Mine", 20, "Dominik.Fuchss@kit.example"),
        ("login", "Login", 21, "ys0704@kit.example"),
        ("group", "Group", 22, "group-calendar@kit.example"),
    ] {
        setup.put(
            &format!("{uid}.ics"),
            &organized(uid, summary, hour, organizer),
        );
    }
    setup.sync().await;
    let items = setup.spring().await;
    let id = |summary: &str| {
        EventId(
            items
                .iter()
                .find(|item| item.summary.as_deref() == Some(summary))
                .unwrap_or_else(|| panic!("{summary} in the agenda"))
                .event,
        )
    };
    let details = async |summary: &str| {
        let event = id(summary);
        setup
            .engine
            .event_details(event, None)
            .await
            .expect("details")
    };
    let (mine, login, group) = (
        details("Mine").await,
        details("Login").await,
        details("Group").await,
    );
    assert_eq!(mine.locked, None);
    assert!(mine.my_participation.is_none());
    assert_eq!(login.locked, None);
    assert_eq!(
        group.locked.as_deref(),
        Some("You were invited to this event; only its organizer can change it.")
    );

    // The server schedules for the calendar address, so no mail account is needed.
    let mut fields = mine.draft;
    fields.summary = "Mine (later)".to_owned();
    setup
        .engine
        .update_event(id("Mine"), None, &fields)
        .await
        .expect("update");

    // Not for the login: Hermod would have to mail Bob, and no mail account can.
    let mut fields = login.draft;
    fields.summary = "Login (later)".to_owned();
    let refused = setup.engine.update_event(id("Login"), None, &fields).await;
    assert!(matches!(refused, Err(Error::Invitation(_))), "{refused:?}");
    let refused = setup
        .engine
        .update_event(id("Group"), None, &group.draft)
        .await;
    assert!(matches!(refused, Err(Error::DavChange(_))), "{refused:?}");
    setup.replay().await;
    let summaries = setup.summaries().await;
    assert!(
        summaries.contains(&"Mine (later)".to_owned()),
        "{summaries:?}"
    );
    assert!(summaries.contains(&"Login".to_owned()), "{summaries:?}");
}

/// Olga's invitation to a calendar address of mine, with no mail account: the server that
/// schedules sends my answer, so none is needed.
#[tokio::test]
async fn with_only_a_calendar_account_the_server_sends_my_answer() {
    let setup = Setup::new().await;
    setup.dav.set_auto_schedule(true);
    setup.dav.set_calendar_addresses(&["ada@example.invalid"]);
    let year = year();
    setup.put(
        "olga.ics",
        &object(&format!(
            "BEGIN:VEVENT\r\nUID:olga\r\nDTSTAMP:20260101T000000Z\r\n\
             DTSTART:{year}0420T100000Z\r\nDTEND:{year}0420T110000Z\r\n\
             SUMMARY:Review\r\nORGANIZER:mailto:olga@example.invalid\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ada@example.invalid\r\n\
             END:VEVENT\r\n"
        )),
    );
    setup.sync().await;
    let event = EventId(setup.spring().await[0].event);
    setup
        .engine
        .respond_to_event(event, None, InvitationResponse::Accept)
        .await
        .expect("accept");
    let stored = setup.engine.event(event).await.expect("stored");
    let copy = setup.dav.data(&stored.remote_id).expect("on the server");
    assert!(copy.contains("PARTSTAT=ACCEPTED"), "{copy}");
    assert!(
        !copy.contains("SCHEDULE-AGENT"),
        "the server replies: {copy}"
    );
}
