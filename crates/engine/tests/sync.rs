//! The engine against the in-memory fake server, in every change detection mode.

use hermod_engine::fake::{CONDSTORE, FakeConnector, FakeServer, PLAIN, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineEvent, EngineSettings, Error,
    ImapServer, Incoming, MessageId, SyncCounts,
};
use hermod_imap::Uid;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::broadcast;

const ALL_MODES: [&[&str]; 3] = [QRESYNC, CONDSTORE, PLAIN];

fn account_id() -> AccountId {
    AccountId::new("work").expect("valid account id")
}

fn account() -> AccountConfig {
    AccountConfig {
        id: account_id(),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.org".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: "me@example.org".to_owned(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
        smtp: None,
        sender: None,
    }
}

fn mail(subject: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Message-ID: <{subject}@example.org>\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

fn open_engine(server: &FakeServer, data_dir: &Path) -> Engine<FakeConnector> {
    open_engine_with(server, data_dir, EngineSettings::default())
}

fn open_engine_with(
    server: &FakeServer,
    data_dir: &Path,
    settings: EngineSettings,
) -> Engine<FakeConnector> {
    Engine::open(
        data_dir,
        vec![account()],
        FakeConnector(server.clone()),
        settings,
    )
    .expect("open engine")
}

async fn subjects(engine: &Engine<FakeConnector>, mailbox: &str) -> Vec<String> {
    engine
        .messages_named(&account_id(), mailbox, 0, 100)
        .await
        .expect("list messages")
        .into_iter()
        .map(|message| message.subject.unwrap_or_default())
        .collect()
}

/// Syncs and returns the counts reported for INBOX.
async fn sync_inbox(engine: &Engine<FakeConnector>) -> SyncCounts {
    let mut events = engine.subscribe();
    engine.sync(&account_id()).await.expect("sync");
    inbox_counts(&mut events).await
}

async fn inbox_counts(events: &mut broadcast::Receiver<EngineEvent>) -> SyncCounts {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an INBOX sync within 5 s")
            .expect("no missed events");
        if let EngineEvent::MailboxSynced {
            mailbox, counts, ..
        } = event
            && mailbox == "INBOX"
        {
            return counts;
        }
    }
}

async fn search_ids(engine: &Engine<FakeConnector>, query: &str) -> Vec<i64> {
    let found = engine.search(query, 10).await.expect("search");
    found.into_iter().map(|message| message.id).collect()
}

fn delete_all_blobs(data_dir: &Path) {
    std::fs::remove_dir_all(data_dir.join("blobs")).expect("delete blobs");
}

/// Number of blob files below the data directory.
fn blob_files(data_dir: &Path) -> usize {
    let mut pending = vec![data_dir.join("blobs")];
    let mut files = 0;
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).expect("read blob directory") {
            let path = entry.expect("blob entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files += 1;
            }
        }
    }
    files
}

#[tokio::test]
async fn initial_sync_stores_every_mailbox() {
    let server = FakeServer::new(QRESYNC);
    server.deliver("INBOX", &mail("Budget", "the budget for 2027"));
    server.deliver("INBOX", &mail("Lunch", "pizza?"));
    server.add_mailbox("Archive");
    server.deliver("Archive", &mail("Old", "archived"));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, data_dir.path());

    let counts = sync_inbox(&engine).await;

    assert_eq!(counts.new_messages, 2);
    let mailboxes = engine.mailboxes(&account_id()).await.unwrap();
    let listed: Vec<_> = mailboxes
        .iter()
        .map(|mailbox| (mailbox.name.as_str(), mailbox.message_count))
        .collect();
    assert_eq!(listed, [("Archive", 1), ("INBOX", 2)]);
    assert_eq!(subjects(&engine, "INBOX").await, ["Lunch", "Budget"]);
    let found = engine.search("budget", 10).await.unwrap();
    assert_eq!(found.len(), 1);
    let message = engine.message(MessageId(found[0].id)).await.unwrap();
    assert_eq!(message.subject.as_deref(), Some("Budget"));
    assert!(message.body_text.contains("the budget for 2027"));
}

#[tokio::test]
async fn incremental_sync_downloads_only_new_mail() {
    for capabilities in ALL_MODES {
        let server = FakeServer::new(capabilities);
        server.deliver("INBOX", &mail("First", "one"));
        let data_dir = TempDir::new().unwrap();
        let engine = open_engine(&server, data_dir.path());
        sync_inbox(&engine).await;

        server.deliver("INBOX", &mail("Second", "two"));
        let counts = sync_inbox(&engine).await;

        assert_eq!(counts.new_messages, 1, "{capabilities:?}");
        assert_eq!(server.downloaded_messages(), 2, "{capabilities:?}");
        assert_eq!(subjects(&engine, "INBOX").await, ["Second", "First"]);
    }
}

#[tokio::test]
async fn flag_changes_reach_the_store() {
    for capabilities in ALL_MODES {
        let server = FakeServer::new(capabilities);
        let uid = server.deliver("INBOX", &mail("Read me", "text"));
        let data_dir = TempDir::new().unwrap();
        let engine = open_engine(&server, data_dir.path());
        sync_inbox(&engine).await;

        server.set_flags("INBOX", uid, &["\\Seen", "$Important"]);
        let counts = sync_inbox(&engine).await;

        assert_eq!(counts.flag_changes, 1, "{capabilities:?}");
        assert_eq!(counts.new_messages, 0, "{capabilities:?}");
        let messages = engine
            .messages_named(&account_id(), "INBOX", 0, 10)
            .await
            .unwrap();
        assert_eq!(
            messages[0].flags,
            ["$Important", "\\Seen"],
            "{capabilities:?}"
        );
    }
}

#[tokio::test]
async fn expunged_mail_leaves_the_index() {
    for capabilities in ALL_MODES {
        let server = FakeServer::new(capabilities);
        server.deliver("INBOX", &mail("Keep", "stays"));
        let gone = server.deliver("INBOX", &mail("Gone", "vanishes"));
        let data_dir = TempDir::new().unwrap();
        let engine = open_engine(&server, data_dir.path());
        sync_inbox(&engine).await;

        server.expunge("INBOX", gone);
        let counts = sync_inbox(&engine).await;

        assert_eq!(counts.removed, 1, "{capabilities:?}");
        assert_eq!(
            subjects(&engine, "INBOX").await,
            ["Keep"],
            "{capabilities:?}"
        );
        assert_eq!(search_ids(&engine, "vanishes").await, Vec::<i64>::new());
    }
}

#[tokio::test]
async fn mailbox_deleted_on_the_server_leaves_the_store() {
    let server = FakeServer::new(QRESYNC);
    server.deliver("INBOX", &mail("Keep", "stays"));
    server.add_mailbox("Old");
    server.deliver("Old", &mail("Orphan", "unique orphan text"));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, data_dir.path());
    sync_inbox(&engine).await;
    assert_eq!(subjects(&engine, "Old").await, ["Orphan"]);

    server.delete_mailbox("Old");
    sync_inbox(&engine).await;

    let names: Vec<String> = engine
        .mailboxes(&account_id())
        .await
        .unwrap()
        .into_iter()
        .map(|mailbox| mailbox.name)
        .collect();
    assert_eq!(names, ["INBOX"]);
    assert_eq!(search_ids(&engine, "orphan").await, Vec::<i64>::new());
    assert_eq!(subjects(&engine, "INBOX").await, ["Keep"]);
    assert_eq!(
        blob_files(data_dir.path()),
        1,
        "the orphan's blob is collected"
    );
}

#[tokio::test]
async fn uidvalidity_change_resets_and_downloads_again() {
    let server = FakeServer::new(QRESYNC);
    server.deliver("INBOX", &mail("Alpha", "a"));
    server.deliver("INBOX", &mail("Beta", "b"));
    server.expunge("INBOX", Uid(1));
    server.deliver("INBOX", &mail("Gamma", "c"));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, data_dir.path());
    sync_inbox(&engine).await;

    server.renumber("INBOX", 7);
    let counts = sync_inbox(&engine).await;

    assert!(counts.reset);
    assert_eq!(counts.new_messages, 2);
    assert_eq!(subjects(&engine, "INBOX").await, ["Gamma", "Beta"]);
    assert_eq!(search_ids(&engine, "beta").await.len(), 1);
    // The next sync resumes from the new UIDVALIDITY.
    assert_eq!(sync_inbox(&engine).await, SyncCounts::default());
}

#[tokio::test]
async fn missing_blob_is_fetched_again() {
    let server = FakeServer::new(CONDSTORE);
    server.deliver("INBOX", &mail("Fragile", "blob content"));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, data_dir.path());
    sync_inbox(&engine).await;
    let id = MessageId(search_ids(&engine, "fragile").await[0]);
    delete_all_blobs(data_dir.path());

    let message = engine.message(id).await.unwrap();

    assert!(message.body_text.contains("blob content"));
    assert_eq!(server.downloaded_messages(), 2);
    engine.message(id).await.unwrap();
    assert_eq!(server.downloaded_messages(), 2, "restored blob is reused");
}

/// An INBOX of 201 messages whose first sync broke off after the newest 200.
async fn broken_first_sync(data_dir: &Path) -> (FakeServer, Engine<FakeConnector>) {
    let server = FakeServer::new(CONDSTORE);
    for number in 1..=201 {
        server.deliver("INBOX", &mail(&format!("m{number}"), "text"));
    }
    server.break_after_downloads(200);
    let engine = open_engine(&server, data_dir);
    assert!(engine.sync(&account_id()).await.is_err());
    assert_eq!(subjects(&engine, "INBOX").await[0], "m201");
    (server, engine)
}

/// The UIDVALIDITY is known from the start of a mailbox's first sync, so a message it stored
/// can be fetched again before the sync is done.
#[tokio::test]
async fn missing_blob_is_fetched_again_before_the_first_sync_is_done() {
    let data_dir = TempDir::new().unwrap();
    let (_server, engine) = broken_first_sync(data_dir.path()).await;
    let id = MessageId(search_ids(&engine, "m201").await[0]);
    delete_all_blobs(data_dir.path());

    let message = engine.message(id).await.unwrap();

    assert!(message.body_text.contains("text"));
}

/// Renumbered after its first sync broke off: what that sync stored is downloaded anew, as
/// its UIDs name other messages now.
#[tokio::test]
async fn a_mailbox_renumbered_during_its_first_sync_starts_over() {
    let data_dir = TempDir::new().unwrap();
    let (server, engine) = broken_first_sync(data_dir.path()).await;
    for uid in 1..=199 {
        server.expunge("INBOX", Uid(uid));
    }
    server.renumber("INBOX", 7);

    let counts = sync_inbox(&engine).await;

    assert!(counts.reset);
    assert_eq!(subjects(&engine, "INBOX").await, ["m201", "m200"]);
}

/// A damaged copy is replaced only by the same message: one the server put under its UID in
/// the meantime (another Message-ID) is not taken.
#[tokio::test]
async fn missing_blob_is_not_replaced_by_another_message() {
    let server = FakeServer::new(CONDSTORE);
    let uid = server.deliver("INBOX", &mail("Fragile", "blob content"));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, data_dir.path());
    sync_inbox(&engine).await;
    let id = MessageId(search_ids(&engine, "fragile").await[0]);
    server.replace_raw("INBOX", uid, &mail("Impostor", "other content"));
    delete_all_blobs(data_dir.path());

    let result = engine.message(id).await;

    assert!(
        matches!(result, Err(Error::OtherMessage(other)) if other == id),
        "{result:?}"
    );
    assert_eq!(subjects(&engine, "INBOX").await, ["Fragile"]);
}

#[tokio::test]
async fn missing_blob_of_expunged_mail_removes_it() {
    let server = FakeServer::new(QRESYNC);
    let uid = server.deliver("INBOX", &mail("Doomed", "soon gone"));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, data_dir.path());
    sync_inbox(&engine).await;
    let id = MessageId(search_ids(&engine, "doomed").await[0]);
    server.expunge("INBOX", uid);
    delete_all_blobs(data_dir.path());

    let result = engine.message(id).await;

    assert!(matches!(result, Err(Error::MessageGone(gone)) if gone == id));
    assert_eq!(subjects(&engine, "INBOX").await, Vec::<String>::new());
}

#[tokio::test]
async fn restart_reads_offline_and_downloads_nothing_again() {
    let server = FakeServer::new(QRESYNC);
    server.deliver("INBOX", &mail("Persistent", "still here"));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, data_dir.path());
    sync_inbox(&engine).await;
    engine.shutdown().await;
    drop(engine);

    let reopened = open_engine(&server, data_dir.path());
    assert_eq!(subjects(&reopened, "INBOX").await, ["Persistent"]);
    let id = MessageId(search_ids(&reopened, "persistent").await[0]);
    assert!(
        reopened
            .message(id)
            .await
            .unwrap()
            .body_text
            .contains("still here")
    );

    assert_eq!(sync_inbox(&reopened).await, SyncCounts::default());
    assert_eq!(server.downloaded_messages(), 1);
}

#[tokio::test]
async fn watching_syncs_inbox_when_idle_reports_new_mail() {
    let server = FakeServer::new(QRESYNC);
    let data_dir = TempDir::new().unwrap();
    let settings = EngineSettings {
        poll_interval: Duration::from_hours(1),
        idle_timeout: Duration::from_secs(1),
        reconnect_delay: Duration::from_millis(10),
        ..EngineSettings::default()
    };
    let engine = open_engine_with(&server, data_dir.path(), settings);
    let mut events = engine.subscribe();

    engine.watch(&account_id()).await.unwrap();
    assert_eq!(inbox_counts(&mut events).await, SyncCounts::default());
    server.deliver("INBOX", &mail("Pushed", "via IDLE"));

    assert_eq!(inbox_counts(&mut events).await.new_messages, 1);
    assert_eq!(subjects(&engine, "INBOX").await, ["Pushed"]);
    engine.shutdown().await;
}

#[tokio::test]
async fn unknown_account_is_an_error() {
    let server = FakeServer::new(PLAIN);
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, data_dir.path());
    let other = AccountId::new("other").unwrap();
    assert!(matches!(
        engine.sync(&other).await,
        Err(Error::UnknownAccount(id)) if id == "other"
    ));
}

#[tokio::test]
async fn account_added_while_running_syncs() {
    let server = FakeServer::new(PLAIN);
    server.deliver("INBOX", &mail("hello", "first"));
    let data_dir = TempDir::new().unwrap();
    let engine = Engine::open(
        data_dir.path(),
        Vec::new(),
        FakeConnector(server.clone()),
        EngineSettings::default(),
    )
    .unwrap();
    assert_eq!(engine.accounts(), []);

    engine.add_account(account()).await.unwrap();
    assert_eq!(engine.accounts().len(), 1);
    assert!(matches!(
        engine.add_account(account()).await,
        Err(Error::DuplicateAccount(id)) if id == "work"
    ));
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["hello"]);
    engine.shutdown().await;
}

#[tokio::test]
async fn qresync_and_condstore_sync_without_listing_every_message() {
    for (capabilities, listings_after_expunge) in [(QRESYNC, 1), (CONDSTORE, 2)] {
        let server = FakeServer::new(capabilities);
        let first = server.deliver("INBOX", &mail("First", "one"));
        let data_dir = TempDir::new().unwrap();
        let engine = open_engine(&server, data_dir.path());
        sync_inbox(&engine).await;
        assert_eq!(server.full_flag_listings(), 1, "initial sync lists all");

        server.deliver("INBOX", &mail("Second", "two"));
        server.set_flags("INBOX", first, &["\\Seen"]);
        sync_inbox(&engine).await;
        sync_inbox(&engine).await;
        assert_eq!(server.full_flag_listings(), 1, "{capabilities:?}");

        // CONDSTORE cannot see expunges incrementally; the count mismatch forces a listing.
        server.expunge("INBOX", first);
        assert_eq!(sync_inbox(&engine).await.removed, 1);
        assert_eq!(
            server.full_flag_listings(),
            listings_after_expunge,
            "{capabilities:?}"
        );
    }
}
