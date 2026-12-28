//! A long sync stays out of the user's way: it downloads in byte-bounded batches, newest
//! first, and commands (such as replaying a flag change) run between two batches.

use hermod_engine::fake::{FakeConnector, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, ImapServer, Incoming,
    MessageId,
};
use hermod_imap::Uid;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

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

fn open_engine(server: &FakeServer, data_dir: &TempDir) -> Engine<FakeConnector> {
    Engine::open(
        data_dir.path(),
        vec![account()],
        FakeConnector(server.clone()),
        EngineSettings::default(),
    )
    .expect("open engine")
}

async fn inbox_ids(engine: &Engine<FakeConnector>) -> Vec<MessageId> {
    engine
        .messages_named(&account_id(), "INBOX", 0, 10_000)
        .await
        .expect("list")
        .into_iter()
        .map(|message| MessageId(message.id))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flag_change_reaches_the_server_during_a_long_initial_sync() {
    let server = FakeServer::new(QRESYNC);
    let first = server.deliver("INBOX", &mail("first", "known before"));
    let data_dir = TempDir::new().unwrap();
    let engine = Arc::new(open_engine(&server, &data_dir));
    engine.sync(&account_id()).await.unwrap();
    let known = inbox_ids(&engine).await[0];

    // Thousands of messages arrive at a slow server: ten batches of 200, 300 ms each.
    server.add_mailbox("Archive");
    for index in 0..2000 {
        server.deliver("Archive", &mail(&format!("old-{index}"), "archived"));
    }
    server.set_fetch_delay(Duration::from_millis(300));
    let syncing = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move { engine.sync(&account_id()).await }
    });
    let started = Instant::now();
    // The first sync fetched one batch; wait for the first of the new ones.
    while server.raw_fetches().len() < 2 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the sync started"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    engine.set_flag(known, "\\Flagged", true).await.unwrap();
    let flagged = Instant::now();
    while !server
        .flags("INBOX", first)
        .unwrap_or_default()
        .contains(&"\\Flagged".to_owned())
    {
        // Generous: the change waits for the running batch, which takes seconds on a hard disk.
        // That it did not wait for the whole sync is checked below.
        assert!(
            flagged.elapsed() < Duration::from_secs(20),
            "the change waited for the sync"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!syncing.is_finished(), "the sync is still running");
    assert!(
        server.raw_fetches().len() < 1 + 10,
        "{}",
        server.raw_fetches().len()
    );

    syncing.await.unwrap().unwrap();
    let archived = engine
        .messages_named(&account_id(), "Archive", 0, 5000)
        .await
        .unwrap();
    assert_eq!(archived.len(), 2000);
    assert_eq!(server.raw_fetches().len(), 1 + 10);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_mail_comes_newest_first_in_batches_of_bounded_size() {
    let server = FakeServer::new(QRESYNC);
    // Five messages of 3 MiB: two fit into one batch of 8 MiB.
    let body = "x".repeat(3 * 1024 * 1024);
    let uids: Vec<Uid> = (1..=5)
        .map(|index| server.deliver("INBOX", &mail(&format!("large-{index}"), &body)))
        .collect();
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();

    let expected: Vec<Vec<Uid>> = vec![
        vec![uids[4], uids[3]],
        vec![uids[2], uids[1]],
        vec![uids[0]],
    ];
    let fetched: Vec<Vec<Uid>> = server
        .raw_fetches()
        .into_iter()
        .map(|mut batch| {
            batch.sort_unstable_by(|left, right| right.cmp(left));
            batch
        })
        .collect();
    assert_eq!(fetched, expected);
    assert_eq!(inbox_ids(&engine).await.len(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_understating_sizes_cannot_make_a_batch_hold_more_than_its_bytes() {
    let server = FakeServer::new(QRESYNC);
    // Five messages of 3 MiB the server says are 1 byte each: planned as one batch, but a
    // fetch keeps at most 8 MiB (two of them) and the rest are fetched again one by one.
    server.set_reported_size(Some(1));
    let body = "x".repeat(3 * 1024 * 1024);
    for index in 1..=5 {
        server.deliver("INBOX", &mail(&format!("large-{index}"), &body));
    }
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();

    let kept: Vec<usize> = server.raw_fetches().iter().map(Vec::len).collect();
    assert_eq!(kept, [2, 1, 1, 1], "{kept:?}");
    assert_eq!(inbox_ids(&engine).await.len(), 5);
}

/// A message too large to download does not hold up the mailbox: the others are downloaded,
/// it is stored by its header, the reader offers to download it instead of a body, and later
/// syncs do not try again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_too_large_to_download_is_kept_by_its_header() {
    let server = FakeServer::new(QRESYNC);
    let small = server.deliver("INBOX", &mail("small", "hi"));
    let huge = server.deliver("INBOX", &mail("huge", "never fetched"));
    server.set_reported_size_of(huge, 150_000_000);
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();

    assert_eq!(server.raw_fetches(), [vec![small]]);
    assert_eq!(server.header_fetches(), [vec![huge]]);
    let listed = engine
        .messages_named(&account_id(), "INBOX", 0, 10)
        .await
        .expect("list");
    assert_eq!(listed.len(), 2);
    let stand_in = listed
        .iter()
        .find(|message| message.subject.as_deref() == Some("huge"))
        .expect("the large message is listed");
    let shown = engine.message(MessageId(stand_in.id)).await.expect("read");
    assert_eq!(shown.download_size, Some(150_000_000));
    assert_eq!(shown.body_text, "");
    assert_eq!(
        server.raw_fetches(),
        [vec![small]],
        "not downloaded on open"
    );

    let later = server.deliver("INBOX", &mail("later", "hi"));
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(server.raw_fetches(), [vec![small], vec![later]]);
    assert_eq!(server.header_fetches().len(), 1, "not tried again");
    assert_eq!(inbox_ids(&engine).await.len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbox_is_synced_before_the_other_mailboxes() {
    let server = FakeServer::new(QRESYNC);
    server.add_mailbox("Archive");
    server.deliver("Archive", &mail("archived", "old"));
    server.deliver("INBOX", &mail("new", "fresh"));
    server.deliver("INBOX", &mail("newer", "fresher"));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();
    // "Archive" is listed before "INBOX", yet INBOX (two messages) comes first.
    let sizes: Vec<usize> = server.raw_fetches().iter().map(Vec::len).collect();
    assert_eq!(sizes, [2, 1]);
}
