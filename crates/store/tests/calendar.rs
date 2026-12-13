//! Calendars, events and occurrences in the store: opaque remote ids and versions, changes in
//! one transaction, cascades, colors checked, and the agenda over UTC and floating
//! occurrences.

use hermod_core::AccountId;
use hermod_core::calendar::CalendarId;
use hermod_store::{AgendaRange, EventChanges, NewEvent, Occurrence, Store};
use tempfile::TempDir;

fn account() -> AccountId {
    AccountId::new("cloud").expect("account id")
}

fn open_with_calendar() -> (TempDir, Store, CalendarId) {
    let directory = TempDir::new().expect("temp dir");
    let store = Store::open(directory.path()).expect("open store");
    store.upsert_account(&account()).expect("account");
    let calendar = store
        .upsert_calendar(
            &account(),
            "/dav/calendars/ada/personal/",
            Some("Personal"),
            Some("#0082c9"),
        )
        .expect("calendar");
    (directory, store, calendar)
}

fn occurrence(start: i64, end: i64, floating: bool, summary: &str) -> Occurrence {
    Occurrence {
        start,
        end,
        floating,
        all_day: false,
        summary: Some(summary.to_owned()),
        location: None,
        status: None,
    }
}

fn event(remote_id: &str, uid: &str, occurrences: Vec<Occurrence>) -> NewEvent {
    NewEvent {
        remote_id: remote_id.to_owned(),
        version: "\"1\"".to_owned(),
        ical: format!("BEGIN:VCALENDAR\r\nUID:{uid}\r\nEND:VCALENDAR\r\n"),
        uid: Some(uid.to_owned()),
        window: (0, 1_000_000),
        occurrences,
    }
}

fn store_events(store: &mut Store, calendar: CalendarId, events: Vec<NewEvent>) {
    store
        .apply_event_changes(
            calendar,
            &EventChanges {
                upserts: events,
                removals: Vec::new(),
            },
        )
        .expect("store events");
}

fn summaries(store: &Store, range: AgendaRange) -> Vec<String> {
    store
        .agenda(range, 100)
        .expect("agenda")
        .into_iter()
        .filter_map(|entry| entry.occurrence.summary)
        .collect()
}

#[test]
fn the_agenda_lists_utc_occurrences_by_instant_and_floating_ones_by_wall_clock() {
    let (_directory, mut store, calendar) = open_with_calendar();
    store_events(
        &mut store,
        calendar,
        vec![
            event("/a.ics", "a", vec![occurrence(1_000, 2_000, false, "utc")]),
            // Wall clock 10:00 (36 000), which is 08:00 UTC (28 800) in a zone two hours ahead.
            event(
                "/b.ics",
                "b",
                vec![occurrence(36_000, 39_600, true, "floating")],
            ),
            event(
                "/c.ics",
                "c",
                vec![occurrence(90_000, 91_000, false, "later")],
            ),
        ],
    );
    // A day in a zone two hours ahead of UTC: local 0..86 400 is UTC -7 200..79 200.
    let day = AgendaRange {
        utc: (-7_200, 79_200),
        local: (0, 86_400),
    };
    assert_eq!(summaries(&store, day), vec!["utc", "floating"]);
    let entry = &store.agenda(day, 1).expect("agenda")[0];
    assert_eq!(entry.color.as_deref(), Some("#0082c9"));
    assert_eq!(entry.calendar_name.as_deref(), Some("Personal"));
    assert_eq!(entry.account, account());

    // An occurrence that ends when the range starts is not in it.
    let after = AgendaRange {
        utc: (2_000, 50_000),
        local: (39_600, 90_000),
    };
    assert_eq!(summaries(&store, after), Vec::<String>::new());
}

#[test]
fn changed_events_replace_their_occurrences_and_removed_ones_take_them_along() {
    let (_directory, mut store, calendar) = open_with_calendar();
    store_events(
        &mut store,
        calendar,
        vec![event(
            "/a.ics",
            "a",
            vec![
                occurrence(100, 200, false, "first"),
                occurrence(300, 400, false, "second"),
            ],
        )],
    );
    let all = AgendaRange {
        utc: (0, 1_000),
        local: (0, 1_000),
    };
    assert_eq!(summaries(&store, all), vec!["first", "second"]);
    store_events(
        &mut store,
        calendar,
        vec![event(
            "/a.ics",
            "a",
            vec![occurrence(500, 600, false, "moved")],
        )],
    );
    assert_eq!(summaries(&store, all), vec!["moved"]);
    assert_eq!(store.event_versions(calendar).expect("versions").len(), 1);
    let ids: Vec<_> = store
        .events_by_uid("a")
        .expect("by uid")
        .into_iter()
        .map(|stored| stored.remote_id)
        .collect();
    assert_eq!(ids, vec!["/a.ics"]);

    store
        .apply_event_changes(
            calendar,
            &EventChanges {
                upserts: Vec::new(),
                removals: vec!["/a.ics".to_owned()],
            },
        )
        .expect("remove");
    assert_eq!(summaries(&store, all), Vec::<String>::new());
    assert_eq!(store.events_by_uid("a").expect("by uid"), Vec::new());
}

#[test]
fn a_calendar_gone_on_the_server_goes_with_its_events() {
    let (_directory, mut store, calendar) = open_with_calendar();
    store_events(
        &mut store,
        calendar,
        vec![event("/a.ics", "a", vec![occurrence(1, 2, false, "x")])],
    );
    store
        .set_calendar_sync_token(calendar, Some("token-1"))
        .expect("token");
    let listed = store.calendars(&account()).expect("calendars");
    assert_eq!(listed[0].event_count, 1);
    assert_eq!(listed[0].sync_token.as_deref(), Some("token-1"));
    assert_eq!(
        store
            .remove_calendars_except(&account(), &[])
            .expect("remove"),
        1
    );
    assert_eq!(store.events_by_uid("a").expect("by uid"), Vec::new());
    assert!(store.calendar(calendar).is_err());
}

#[test]
fn only_plain_rgb_colors_are_stored() {
    let (_directory, store, _calendar) = open_with_calendar();
    for hostile in ["red;background:url(x)", "#0082C9", "#12345", "#1234567"] {
        assert!(
            store
                .upsert_calendar(&account(), "/dav/other/", None, Some(hostile))
                .is_err(),
            "{hostile}"
        );
    }
    assert!(
        store
            .upsert_calendar(&account(), "/dav/other/", None, None)
            .is_ok()
    );
}

#[test]
fn events_expanded_for_an_old_window_are_found_and_expanded_anew() {
    let (_directory, mut store, calendar) = open_with_calendar();
    store_events(
        &mut store,
        calendar,
        vec![event("/a.ics", "a", vec![occurrence(10, 20, false, "old")])],
    );
    let stale = store.events_expanded_before(2_000_000).expect("stale");
    assert_eq!(stale.len(), 1);
    assert_eq!(store.events_expanded_before(500).expect("none"), Vec::new());
    store
        .replace_occurrences(
            stale[0].0,
            (1_000_000, 3_000_000),
            &[occurrence(1_500_000, 1_500_100, false, "new")],
        )
        .expect("replace");
    assert_eq!(
        store.events_expanded_before(2_000_000).expect("fresh"),
        Vec::new()
    );
    let window = AgendaRange {
        utc: (0, 3_000_000),
        local: (0, 3_000_000),
    };
    assert_eq!(summaries(&store, window), vec!["new"]);
}

#[test]
fn events_with_alarms_near_a_range_are_found_by_their_occurrences() {
    let (_directory, mut store, calendar) = open_with_calendar();
    let with_alarm = |remote_id: &str, uid: &str, occurrences| NewEvent {
        ical: format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nBEGIN:VALARM\r\n\
             ACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ),
        ..event(remote_id, uid, occurrences)
    };
    store_events(
        &mut store,
        calendar,
        vec![
            with_alarm(
                "soon.ics",
                "soon",
                vec![occurrence(1_000, 2_000, false, "Soon")],
            ),
            with_alarm(
                "late.ics",
                "late",
                vec![occurrence(9_000, 9_500, false, "Late")],
            ),
            // Wall-clock 1 500, in range by the local bounds only.
            with_alarm(
                "float.ics",
                "float",
                vec![occurrence(1_500, 1_600, true, "Float")],
            ),
            event(
                "plain.ics",
                "plain",
                vec![occurrence(1_000, 2_000, false, "Plain")],
            ),
        ],
    );
    let found = store
        .events_with_alarms(AgendaRange {
            utc: (500, 3_000),
            local: (1_400, 3_900),
        })
        .expect("events with alarms");
    let uids: Vec<_> = found
        .iter()
        .filter_map(|event| event.uid.as_deref())
        .collect();
    assert_eq!(uids, ["soon", "float"]);
    let none = store
        .events_with_alarms(AgendaRange {
            utc: (2_001, 3_000),
            local: (1_601, 3_000),
        })
        .expect("events with alarms");
    assert_eq!(none, Vec::<hermod_store::StoredEvent>::new());
}
