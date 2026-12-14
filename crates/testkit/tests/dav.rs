//! CardDAV (and CalDAV discovery) against a real Nextcloud and Radicale: discovery from the
//! server root, initial and incremental sync, deletions, changes guarded by the version
//! (a stale one conflicts), a wrong password, and the engine's contacts sync. Other clients'
//! changes are made with `curl` in the container.
//!
//! CalDAV: discovery, and PUT scenarios: an event with a time zone created, changed and deleted
//! guarded by the version (a stale one conflicts), and an invitation answered through
//! `CalendarBackend::respond` (the copy with an override for one occurrence, the REPLY left to
//! be mailed).
//!
//! `scripts/integration.sh dav` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_core::calendar::{CalendarBackend, InvitationAnswer};
use hermod_core::collections::{
    BackendError, ChangeSet, Changes, CollectionBackend, ItemVersion, RemoteItem,
};
use hermod_core::contacts::ContactsBackend;
use hermod_dav::{CalDavBackend, CardDavBackend, Credentials, Transport};
use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
use hermod_engine::{DavAccountConfig, Engine, EngineSettings};
use hermod_testkit::accounts::{Passwords, account_id};
use hermod_testkit::dav::{self, DavServer, USER};
use tempfile::TempDir;

fn vcard(uid: &str, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//hermod-testkit//EN\r\nUID:{uid}\r\nFN:{name}\r\n\
         N:{name};;;;\r\nEMAIL:{email}\r\nEND:VCARD\r\n"
    )
}

fn credentials(password: &str) -> Credentials {
    Credentials {
        username: USER.to_owned(),
        password: password.to_owned(),
    }
}

fn backend(server: &DavServer) -> CardDavBackend {
    CardDavBackend::new(
        &server.url(),
        &credentials(&server.password),
        Transport::PlainLoopback,
    )
    .expect("backend")
}

/// The id of the default address book, found through discovery from the server root.
async fn default_book(server: &DavServer, backend: &mut CardDavBackend) -> String {
    let books = backend.address_books().await.expect("address books");
    books
        .iter()
        .map(|book| book.id.clone())
        .find(|id| id.ends_with(&server.address_book_path()))
        .unwrap_or_else(|| panic!("{} in {books:?}", server.address_book_path()))
}

/// The ids (ending in `<name>.vcf`) of the items `changes` lists, by name.
fn names(items: &[ItemVersion]) -> Vec<String> {
    let mut names: Vec<String> = items.iter().map(|item| name_of(&item.id)).collect();
    names.sort();
    names
}

fn name_of(id: &str) -> String {
    id.rsplit('/')
        .next()
        .and_then(|file| file.strip_suffix(".vcf"))
        .unwrap_or(id)
        .to_owned()
}

/// Every item the book has now (a first sync without a token).
fn complete(change_set: &ChangeSet) -> Vec<ItemVersion> {
    match &change_set.changes {
        Changes::Complete(items) => items.clone(),
        Changes::Delta { changed, deleted } => {
            assert_eq!(
                deleted,
                &Vec::<String>::new(),
                "a first sync deletes nothing"
            );
            changed.clone()
        }
    }
}

/// Lists the book from scratch: the items whose name starts with `prefix`, and the token.
async fn first_sync(
    backend: &mut CardDavBackend,
    book: &str,
    prefix: &str,
) -> (Vec<ItemVersion>, String) {
    let first = backend.changes(book, None).await.expect("first sync");
    let listed = complete(&first)
        .into_iter()
        .filter(|item| name_of(&item.id).starts_with(prefix))
        .collect();
    let token = first
        .token
        .expect("Nextcloud and Radicale have sync tokens");
    (listed, token)
}

/// The vCards of `items`; every one of them must come.
async fn fetch_all(backend: &mut CardDavBackend, book: &str, items: &[ItemVersion]) -> Vec<String> {
    let ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
    let fetched = backend.fetch(book, &ids).await.expect("fetch");
    assert_eq!(fetched.len(), items.len());
    fetched.into_iter().map(|item| item.data).collect()
}

async fn syncs_initially_and_incrementally(server: &DavServer, prefix: &str) {
    let [ann, bob, cid] = ["ann", "bob", "cid"].map(|name| format!("{prefix}-{name}"));
    server
        .put_contact(&ann, &vcard(&ann, "Ann Arbor", "ann@example.org"))
        .await;
    server
        .put_contact(&bob, &vcard(&bob, "Bob Builder", "bob@example.org"))
        .await;
    let mut backend = backend(server);
    let book = default_book(server, &mut backend).await;

    let (listed, token) = first_sync(&mut backend, &book, prefix).await;
    assert_eq!(names(&listed), [ann.clone(), bob.clone()]);
    let contents = fetch_all(&mut backend, &book, &listed).await;
    assert!(
        contents.iter().any(|data| data.contains("Ann Arbor")),
        "{contents:?}"
    );

    server
        .put_contact(&ann, &vcard(&ann, "Ann Arbor", "ann@new.example.org"))
        .await;
    server.delete_contact(&bob).await;
    server
        .put_contact(&cid, &vcard(&cid, "Cid", "cid@example.org"))
        .await;
    let second = backend
        .changes(&book, Some(&token))
        .await
        .expect("second sync");
    assert_ne!(second.token.as_deref(), Some(token.as_str()));
    let Changes::Delta { changed, deleted } = second.changes else {
        panic!("a delta since the token: {second:?}");
    };
    assert_eq!(names(&changed), [ann, cid]);
    let deleted: Vec<String> = deleted.iter().map(|id| name_of(id)).collect();
    assert_eq!(deleted, [bob]);
}

fn version_of(item: &RemoteItem) -> ItemVersion {
    ItemVersion {
        id: item.id.clone(),
        version: item.version.clone(),
    }
}

/// Hermod's own changes: creating an existing item, and changing or deleting at a version
/// it has replaced itself, conflict.
async fn guards_own_changes_by_the_version(server: &DavServer, prefix: &str) {
    let mut backend = backend(server);
    let book = default_book(server, &mut backend).await;
    let uid = format!("{prefix}-dee");
    let card = |name: &str| vcard(&uid, name, "dee@example.org");
    let created = backend
        .create(&book, &uid, &card("Dee"))
        .await
        .expect("create");
    assert!(name_of(&created.id).contains(&uid), "{created:?}");
    assert_eq!(
        backend.create(&book, &uid, &card("Dee")).await,
        Err(BackendError::Conflict)
    );
    let stale = version_of(&created);
    let updated = backend
        .update(&book, &stale, &card("Dee Two"))
        .await
        .expect("update at the current version");
    assert_ne!(updated.version, created.version);

    assert_eq!(
        backend.update(&book, &stale, &card("Dee Three")).await,
        Err(BackendError::Conflict)
    );
    assert_eq!(
        backend.delete(&book, &stale).await,
        Err(BackendError::Conflict)
    );
    backend
        .delete(&book, &version_of(&updated))
        .await
        .expect("delete");
    assert_eq!(
        backend
            .fetch(&book, std::slice::from_ref(&created.id))
            .await,
        Ok(Vec::new())
    );
}

/// Another client changes an item: Hermod's version is stale and its change conflicts
/// until it fetched the item again.
async fn guards_against_changes_elsewhere(server: &DavServer, prefix: &str) {
    let mut backend = backend(server);
    let book = default_book(server, &mut backend).await;
    let uid = format!("{prefix}-eli");
    let card = |name: &str| vcard(&uid, name, "eli@example.org");
    let created = backend
        .create(&book, &uid, &card("Eli"))
        .await
        .expect("create");
    server
        .put_contact(&name_of(&created.id), &card("Eli Elsewhere"))
        .await;

    assert_eq!(
        backend
            .update(&book, &version_of(&created), &card("Eli Here"))
            .await,
        Err(BackendError::Conflict)
    );
    assert_eq!(
        backend.delete(&book, &version_of(&created)).await,
        Err(BackendError::Conflict)
    );
    let fetched = backend
        .fetch(&book, std::slice::from_ref(&created.id))
        .await
        .expect("fetch");
    assert!(fetched[0].data.contains("Eli Elsewhere"), "{fetched:?}");
    backend
        .delete(&book, &version_of(&fetched[0]))
        .await
        .expect("delete");
}

async fn guards_changes_by_the_version(server: &DavServer, prefix: &str) {
    guards_own_changes_by_the_version(server, prefix).await;
    guards_against_changes_elsewhere(server, prefix).await;
}

async fn refuses_a_wrong_password(server: &DavServer) {
    let mut backend = CardDavBackend::new(
        &server.url(),
        &credentials("not-the-password"),
        Transport::PlainLoopback,
    )
    .expect("backend");
    assert_eq!(
        backend.address_books().await,
        Err(BackendError::Unauthorized)
    );
}

async fn discovers_the_calendars(server: &DavServer) {
    let mut backend = calendar_backend(server);
    let calendars = backend.calendars().await.expect("calendars");
    assert!(
        calendars
            .iter()
            .any(|calendar| calendar.id.ends_with(&server.calendar_path())),
        "{} in {calendars:?}",
        server.calendar_path()
    );
}

fn calendar_backend(server: &DavServer) -> CalDavBackend {
    CalDavBackend::new(
        &server.url(),
        &credentials(&server.password),
        Transport::PlainLoopback,
    )
    .expect("backend")
}

/// The id of the default calendar, found through discovery from the server root.
async fn default_calendar(server: &DavServer, backend: &mut CalDavBackend) -> String {
    let calendars = backend.calendars().await.expect("calendars");
    calendars
        .iter()
        .map(|calendar| calendar.id.clone())
        .find(|id| id.ends_with(&server.calendar_path()))
        .unwrap_or_else(|| panic!("{} in {calendars:?}", server.calendar_path()))
}

const BERLIN: &str = "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n\
    BEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nTZNAME:CEST\r\n\
    DTSTART:19700329T020000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\n\
    BEGIN:STANDARD\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nTZNAME:CET\r\n\
    DTSTART:19701025T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\n\
    END:VTIMEZONE\r\n";

/// A weekly event in Berlin time from 10 March 2027 with `extra` properties.
fn event(uid: &str, summary: &str, sequence: u32, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//hermod-testkit//EN\r\n{BERLIN}\
         BEGIN:VEVENT\r\nUID:{uid}\r\nSEQUENCE:{sequence}\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART;TZID=Europe/Berlin:20270310T090000\r\n\
         DTEND;TZID=Europe/Berlin:20270310T100000\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\n\
         SUMMARY:{summary}\r\n{extra}END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// Hermod's event edits: created, changed at the current version (a higher SEQUENCE, an
/// EXDATE), refused at a stale one, deleted.
async fn puts_events(server: &DavServer, prefix: &str) {
    let mut backend = calendar_backend(server);
    let calendar = default_calendar(server, &mut backend).await;
    let uid = format!("{prefix}-rowing");
    let created = backend
        .create(&calendar, &uid, &event(&uid, "Rowing", 0, ""))
        .await
        .expect("create");
    let changed = event(
        &uid,
        "Rowing (indoor)",
        1,
        "EXDATE;TZID=Europe/Berlin:20270317T090000\r\n",
    );
    let updated = backend
        .update(&calendar, &version_of(&created), &changed)
        .await
        .expect("update at the current version");
    assert_eq!(
        backend
            .update(
                &calendar,
                &version_of(&created),
                &event(&uid, "Stale", 1, "")
            )
            .await,
        Err(BackendError::Conflict)
    );
    let fetched = backend
        .fetch(&calendar, std::slice::from_ref(&updated.id))
        .await
        .expect("fetch");
    let text = &fetched[0].data;
    for kept in [
        "Rowing (indoor)",
        "SEQUENCE:1",
        "EXDATE",
        "TZID=Europe/Berlin",
    ] {
        assert!(text.contains(kept), "{kept} missing: {text}");
    }
    backend
        .delete(&calendar, &version_of(&fetched[0]))
        .await
        .expect("delete");
}

/// An invitation answered for one occurrence through the trait: the copy with the override
/// is PUT at the stored version, the REPLY comes back to be mailed.
async fn answers_one_occurrence<B: CalendarBackend>(backend: &mut B, calendar: &str, prefix: &str) {
    let uid = format!("{prefix}-planning");
    let people = "ORGANIZER:mailto:olga@example.org\r\n\
        ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:testuser@example.org\r\n";
    let stored = backend
        .create(calendar, &uid, &event(&uid, "Planning", 1, people))
        .await
        .expect("the invitation in the calendar");
    let occurrence = "RECURRENCE-ID;TZID=Europe/Berlin:20270317T090000\r\n\
        DTSTART;TZID=Europe/Berlin:20270317T090000\r\nDTEND;TZID=Europe/Berlin:20270317T100000\r\n";
    let copy = event(&uid, "Planning", 1, people).replace(
        "END:VEVENT\r\nEND:VCALENDAR",
        &format!(
            "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nSEQUENCE:1\r\nDTSTAMP:20260101T000000Z\r\n\
             {occurrence}SUMMARY:Planning\r\nORGANIZER:mailto:olga@example.org\r\n\
             ATTENDEE;PARTSTAT=DECLINED:mailto:testuser@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR"
        ),
    );
    let reply = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nEND:VCALENDAR\r\n";
    let item = version_of(&stored);
    let responded = backend
        .respond(&InvitationAnswer {
            collection: calendar,
            item: Some(&item),
            name: &uid,
            copy: Some(&copy),
            unanswered: None,
            reply,
        })
        .await
        .expect("respond");
    assert_eq!(responded.reply_by_mail.as_deref(), Some(reply));
    let kept = responded.item.expect("the copy is kept");
    let fetched = backend
        .fetch(calendar, std::slice::from_ref(&kept.id))
        .await
        .expect("fetch");
    assert!(
        fetched[0].data.contains("RECURRENCE-ID"),
        "{}",
        fetched[0].data
    );
    assert!(
        fetched[0].data.contains("PARTSTAT=DECLINED"),
        "{}",
        fetched[0].data
    );
    backend
        .delete(calendar, &version_of(&fetched[0]))
        .await
        .expect("delete");
}

async fn edits_events(server: &DavServer, prefix: &str) {
    puts_events(server, prefix).await;
    let mut backend = calendar_backend(server);
    let calendar = default_calendar(server, &mut backend).await;
    answers_one_occurrence(&mut backend, &calendar, prefix).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_events_are_put_guarded_by_the_version_and_answered() {
    edits_events(&*dav::nextcloud().await, "events").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_events_are_put_guarded_by_the_version_and_answered() {
    edits_events(&*dav::radicale().await, "events").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_syncs_contacts_initially_and_incrementally() {
    syncs_initially_and_incrementally(&*dav::nextcloud().await, "sync").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_guards_changes_by_the_version() {
    guards_changes_by_the_version(&*dav::nextcloud().await, "guard").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_refuses_a_wrong_password() {
    refuses_a_wrong_password(&*dav::nextcloud().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_calendars_are_discovered() {
    discovers_the_calendars(&*dav::nextcloud().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_syncs_contacts_initially_and_incrementally() {
    syncs_initially_and_incrementally(&*dav::radicale().await, "sync").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_guards_changes_by_the_version() {
    guards_changes_by_the_version(&*dav::radicale().await, "guard").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_refuses_a_wrong_password() {
    refuses_a_wrong_password(&*dav::radicale().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_calendars_are_discovered() {
    discovers_the_calendars(&*dav::radicale().await).await;
}

/// An engine with a DAV account on `server` (the DAV part is real; the mail side is the fake
/// connector, which allows plain HTTP to this machine).
fn contacts_engine(server: &DavServer, data: &TempDir) -> Engine<FakeConnector> {
    let mail = FakeServer::new(PLAIN);
    mail.set_dav_passwords(Passwords::new(&server.password));
    let account = DavAccountConfig {
        id: account_id(),
        url: server.url(),
        username: USER.to_owned(),
        contacts: true,
        calendars: false,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: hermod_engine::DavCollections::default(),
    };
    Engine::open(
        data.path(),
        Vec::new(),
        FakeConnector(mail),
        EngineSettings::default(),
    )
    .expect("open engine")
    .with_dav_accounts(vec![account])
    .expect("DAV account")
}

/// The addresses the engine suggests for `query`, sorted.
async fn suggested(engine: &Engine<FakeConnector>, query: &str) -> Vec<String> {
    let mut emails: Vec<String> = engine
        .search_contacts(query, 20)
        .await
        .expect("search contacts")
        .into_iter()
        .map(|found| found.email)
        .collect();
    emails.sort();
    emails
}

/// The engine syncs the contacts (changes and deletions on the server arrive) and suggests
/// their addresses as recipients.
async fn syncs_contacts_and_suggests_them(server: &DavServer) {
    server
        .put_contact(
            "engine-eve",
            &vcard("engine-eve", "Eve Engine", "eve@example.org"),
        )
        .await;
    let data = TempDir::new().expect("temp dir");
    let engine = contacts_engine(server, &data);
    engine.sync_dav(&account_id()).await.expect("sync");
    assert_eq!(suggested(&engine, "Eve Eng").await, ["eve@example.org"]);

    server
        .put_contact(
            "engine-eve",
            &vcard("engine-eve", "Eve Engine", "eve@new.example.org"),
        )
        .await;
    server
        .put_contact(
            "engine-fay",
            &vcard("engine-fay", "Fay Engine", "fay@example.org"),
        )
        .await;
    engine.sync_dav(&account_id()).await.expect("sync");
    assert_eq!(
        suggested(&engine, "Engine").await,
        ["eve@new.example.org", "fay@example.org"]
    );

    server.delete_contact("engine-fay").await;
    engine.sync_dav(&account_id()).await.expect("sync");
    assert_eq!(suggested(&engine, "Engine").await, ["eve@new.example.org"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn the_engine_syncs_nextcloud_contacts_and_suggests_them() {
    syncs_contacts_and_suggests_them(&*dav::nextcloud().await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn the_engine_syncs_radicale_contacts_and_suggests_them() {
    syncs_contacts_and_suggests_them(&*dav::radicale().await).await;
}
