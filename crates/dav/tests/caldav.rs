//! The CalDAV backend through libdav against the in-process fake server: discovery of event
//! calendars with their colors, sync with and without `sync-collection`, `calendar-multiget`,
//! and changes guarded by `ETag`s.

use hermod_core::calendar::CalendarBackend;
use hermod_core::collections::{BackendError, Changes, CollectionBackend, ItemVersion};
use hermod_dav::fake::FakeDavServer;
use hermod_dav::{CalDavBackend, Credentials, Transport};

fn backend(url: &str) -> CalDavBackend {
    let credentials = Credentials {
        username: "ada".to_owned(),
        password: "secret".to_owned(),
    };
    CalDavBackend::new(url, &credentials, Transport::PlainLoopback).expect("backend")
}

fn event(uid: &str, summary: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
         DTSTAMP:20261201T090000Z\r\nDTSTART:20261210T090000Z\r\nDTEND:20261210T100000Z\r\n\
         SUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[tokio::test]
async fn discovery_from_the_server_root_finds_the_calendars_with_their_colors() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.add_calendar("tasks", "Tasks", None, &["VTODO"]);
    server.add_calendar("old", "Old & Plain", None, &[]);
    let mut backend = backend(&server.url());
    let calendars = backend.calendars().await.expect("calendars");
    let listed: Vec<(Option<&str>, Option<&str>, bool)> = calendars
        .iter()
        .map(|calendar| {
            (
                calendar.display_name.as_deref(),
                calendar.color.as_deref(),
                calendar.has_events,
            )
        })
        .collect();
    assert_eq!(
        listed,
        vec![
            (Some("Old & Plain"), None, true),
            (Some("Personal"), Some("#0082C9FF"), true),
            (Some("Tasks"), None, false),
        ]
    );
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request == "GET /.well-known/caldav"),
        "{:?}",
        server.requests()
    );
}

#[tokio::test]
async fn the_calendar_home_works_as_the_url_too() {
    let server = FakeDavServer::start("ada", "secret").await;
    let calendars = backend(&server.calendar_home_url())
        .calendars()
        .await
        .expect("calendars");
    assert_eq!(calendars.len(), 1);
    assert_eq!(calendars[0].id, server.calendar("personal"));
}

#[tokio::test]
async fn events_sync_through_sync_collection_and_calendar_multiget() {
    let server = FakeDavServer::start("ada", "secret").await;
    let calendar = server.calendar("personal");
    let standup = server.put(&calendar, "standup.ics", &event("standup", "Standup"));
    let mut backend = backend(&server.dav_url());
    backend.calendars().await.expect("calendars");

    let first = backend.changes(&calendar, None).await.expect("first sync");
    let Changes::Complete(all) = &first.changes else {
        panic!("a first sync lists everything: {first:?}");
    };
    assert_eq!(all.len(), 1);
    let token = first.token.expect("token");

    server.remove(&standup);
    let review = server.put(&calendar, "review.ics", &event("review", "Review"));
    let next = backend
        .changes(&calendar, Some(&token))
        .await
        .expect("delta");
    let Changes::Delta { changed, deleted } = &next.changes else {
        panic!("a delta: {next:?}");
    };
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].id, review);
    assert_eq!(deleted, &vec![standup]);

    let fetched = backend
        .fetch(&calendar, std::slice::from_ref(&review))
        .await
        .expect("fetch");
    assert_eq!(fetched.len(), 1);
    assert!(
        fetched[0].data.contains("SUMMARY:Review\r\n"),
        "{fetched:?}"
    );
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.ends_with("calendar-multiget"))
    );

    server.set_sync_collection(false);
    let mut plain = backend_without_sync(&server).await;
    let listing = plain.changes(&calendar, None).await.expect("listing");
    assert_eq!(listing.token, None);
    assert!(matches!(listing.changes, Changes::Complete(items) if items.len() == 1));
}

async fn backend_without_sync(server: &FakeDavServer) -> CalDavBackend {
    let mut backend = backend(&server.dav_url());
    backend.calendars().await.expect("calendars");
    backend
}

#[tokio::test]
async fn event_changes_are_guarded_by_the_etag() {
    let server = FakeDavServer::start("ada", "secret").await;
    let calendar = server.calendar("personal");
    let mut backend = backend(&server.dav_url());
    backend.calendars().await.expect("calendars");
    let created = backend
        .create(
            &calendar,
            "abc@example.invalid",
            &event("abc@example.invalid", "Mine"),
        )
        .await
        .expect("create");
    assert!(
        created.id.ends_with("/abc-example.invalid.ics"),
        "{}",
        created.id
    );
    let stale = ItemVersion {
        id: created.id.clone(),
        version: created.version.clone(),
    };
    server.put(
        &calendar,
        "abc-example.invalid.ics",
        &event("abc@example.invalid", "Theirs"),
    );
    assert_eq!(
        backend
            .update(
                &calendar,
                &stale,
                &event("abc@example.invalid", "Mine again")
            )
            .await,
        Err(BackendError::Conflict)
    );
    assert!(server.data(&created.id).expect("kept").contains("Theirs"));
}
