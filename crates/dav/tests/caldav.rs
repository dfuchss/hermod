//! The CalDAV backend through libdav against the in-process fake server: discovery of event
//! calendars with their colors, sync with and without `sync-collection`, `calendar-multiget`,
//! and changes guarded by `ETag`s.

use hermod_core::calendar::{CalendarBackend, InvitationAnswer, Responded, Scheduling};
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

#[tokio::test]
async fn the_listing_finds_out_whether_the_server_schedules_itself() {
    let server = FakeDavServer::start("ada", "secret").await;
    let mut listing = backend(&server.dav_url());
    assert_eq!(listing.scheduling(), None);
    listing.calendars().await.expect("calendars");
    assert_eq!(listing.scheduling(), Some(Scheduling::default()));
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.starts_with("OPTIONS ")),
        "{:?}",
        server.requests()
    );

    server.set_auto_schedule(true);
    server.set_calendar_addresses(&["Ada@Example.invalid"]);
    listing.calendars().await.expect("calendars");
    assert_eq!(
        listing.scheduling(),
        Some(Scheduling {
            server: true,
            addresses: vec!["ada@example.invalid".to_owned()],
        })
    );

    // A server that does not answer OPTIONS for a moment says nothing about it: the listing
    // goes on, and what was found before is not overwritten.
    server.refuse_options();
    let mut later = backend(&server.dav_url());
    assert_eq!(later.calendars().await.expect("calendars").len(), 1);
    assert_eq!(later.scheduling(), None);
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

/// Answers through the trait, as the engine does: whatever the backend is.
async fn answer<B: CalendarBackend>(
    backend: &mut B,
    answer: &InvitationAnswer<'_>,
) -> Result<Responded, BackendError> {
    backend.respond(answer).await
}

#[tokio::test]
async fn an_answer_puts_the_copy_and_leaves_the_reply_to_be_mailed() {
    let server = FakeDavServer::start("ada", "secret").await;
    let calendar = server.calendar("personal");
    let mut backend = backend(&server.dav_url());
    backend.calendars().await.expect("calendars");
    let copy = event("invited", "Planning");
    let reply = "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nEND:VCALENDAR\r\n";
    let created = answer(
        &mut backend,
        &InvitationAnswer {
            collection: &calendar,
            item: None,
            name: "invited",
            copy: Some(&copy),
            unanswered: None,
            reply,
        },
    )
    .await
    .expect("answered");
    let item = created.item.expect("the copy is kept");
    assert_eq!(created.reply_by_mail.as_deref(), Some(reply));
    assert_eq!(server.data(&item.id).as_deref(), Some(copy.as_str()));

    // An answer based on an outdated copy is refused like any change.
    let stale = ItemVersion {
        id: item.id.clone(),
        version: "\"old\"".to_owned(),
    };
    let refused = answer(
        &mut backend,
        &InvitationAnswer {
            collection: &calendar,
            item: Some(&stale),
            name: "invited",
            copy: Some(&event("invited", "Changed")),
            unanswered: None,
            reply,
        },
    )
    .await;
    assert_eq!(refused, Err(BackendError::Conflict));

    // A declined invitation that is not stored keeps no copy; the reply still goes out.
    let declined = answer(
        &mut backend,
        &InvitationAnswer {
            collection: &calendar,
            item: None,
            name: "other",
            copy: None,
            unanswered: None,
            reply,
        },
    )
    .await
    .expect("declined");
    assert_eq!(declined.item, None);
    assert_eq!(declined.reply_by_mail.as_deref(), Some(reply));
}

#[tokio::test]
async fn a_new_copy_for_the_server_to_answer_from_is_created_unanswered_then_answered() {
    let server = FakeDavServer::start("ada", "secret").await;
    let calendar = server.calendar("personal");
    let mut backend = backend(&server.dav_url());
    backend.calendars().await.expect("calendars");
    let unanswered = event("invited", "Unanswered");
    let copy = event("invited", "Answered");
    let reply = "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nEND:VCALENDAR\r\n";
    let responded = answer(
        &mut backend,
        &InvitationAnswer {
            collection: &calendar,
            item: None,
            name: "invited",
            copy: Some(&copy),
            unanswered: Some(&unanswered),
            reply,
        },
    )
    .await
    .expect("answered");
    let item = responded.item.expect("the copy is kept");
    assert_eq!(server.data(&item.id).as_deref(), Some(copy.as_str()));
    let bodies: Vec<String> = server.puts().into_iter().map(|(_, body)| body).collect();
    assert_eq!(bodies, [unanswered, copy]);
}

#[tokio::test]
async fn a_shared_read_only_calendar_is_reported_and_refuses_changes() {
    let server = FakeDavServer::start("ada", "secret").await;
    let shared = server.add_calendar("shared", "Team (shared)", None, &["VEVENT"]);
    server.set_read_only(&shared, true);
    let mut backend = backend(&server.dav_url());
    let calendars = backend.calendars().await.expect("calendars");
    let read_only: Vec<(&str, bool)> = calendars
        .iter()
        .map(|calendar| (calendar.id.as_str(), calendar.read_only))
        .collect();
    assert_eq!(
        read_only,
        vec![
            (server.calendar("personal").as_str(), false),
            (shared.as_str(), true)
        ]
    );
    let refused = backend
        .create(&shared, "x", &event("x", "Nope"))
        .await
        .expect_err("read-only");
    assert!(matches!(refused, BackendError::Server(_)), "{refused:?}");
}
