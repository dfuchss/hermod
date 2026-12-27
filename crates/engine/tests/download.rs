//! Download options and local storage against the fake server: mail stored by its header only
//! (by the options, by age or size), its body fetched when it is read, bodies filled in once
//! the options allow more, folders left out of the sync, searching on the server, and Free
//! space, which never drops protected mail.

use hermod_engine::fake::{FakeConnector, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, BodyDownload, Config, ConnectionSecurity, DownloadOptions,
    DownloadPolicy, Engine, EngineEvent, EngineSettings, FolderDownload, FreeSpaceRequest,
    ImapServer, Incoming, MailboxId, MessageId, ServerSearchRequest,
};
use hermod_imap::{SpecialUse, Uid};
use hermod_protocol::{SearchRequest, SearchScope};
use tempfile::TempDir;

const DAY: i64 = 86_400;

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

/// A message whose body is `body` followed by `padding` filler bytes.
fn mail(subject: &str, body: &str, padding: usize) -> Vec<u8> {
    format!(
        "From: Ann <ann@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Message-ID: <{subject}@example.org>\r\n\r\n{body}\r\n{}\r\n",
        "x".repeat(padding)
    )
    .into_bytes()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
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

fn policy(
    bodies: BodyDownload,
    max_age_days: Option<u32>,
    max_size_kb: Option<u32>,
) -> DownloadOptions {
    DownloadOptions {
        account: "work".to_owned(),
        policy: DownloadPolicy {
            bodies,
            max_age_days,
            max_size_kb,
        },
        folders: Vec::new(),
    }
}

async fn headers_only(engine: &Engine<FakeConnector>) -> u64 {
    engine.storage().await.expect("storage")[0].headers_only
}

/// The id of the stored INBOX message with `subject`.
async fn id_of(engine: &Engine<FakeConnector>, subject: &str) -> MessageId {
    let listed = engine
        .messages_named(&account_id(), "INBOX", 0, 100)
        .await
        .expect("list");
    let found = listed
        .iter()
        .find(|message| message.subject.as_deref() == Some(subject))
        .expect("listed");
    MessageId(found.id)
}

/// How many stored messages the local search finds for `query`.
async fn found_locally(engine: &Engine<FakeConnector>, query: &str) -> usize {
    let request = SearchRequest {
        query: query.to_owned(),
        scope: SearchScope::Everywhere,
        sort: hermod_protocol::SearchSort::Date,
        after: None,
        limit: 50,
    };
    engine
        .search_page(&request)
        .await
        .expect("search")
        .messages
        .len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headers_only_mail_is_listed_and_its_body_comes_when_it_is_read() {
    let server = FakeServer::new(QRESYNC);
    let uid = server.deliver("INBOX", &mail("figures", "quarterly numbers", 100));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine
        .set_download_options(policy(BodyDownload::Headers, None, None))
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();

    assert_eq!(
        server.raw_fetches(),
        Vec::<Vec<Uid>>::new(),
        "no body fetched"
    );
    assert_eq!(server.header_fetches(), [vec![uid]]);
    assert_eq!(headers_only(&engine).await, 1);
    assert_eq!(found_locally(&engine, "figures").await, 1, "the subject");
    assert_eq!(found_locally(&engine, "quarterly").await, 0, "no body yet");
    let id = id_of(&engine, "figures").await;
    let listed = engine
        .messages_named(&account_id(), "INBOX", 0, 1)
        .await
        .unwrap();
    assert_eq!(
        listed[0].size,
        server.raw("INBOX", uid).unwrap().len() as u64
    );

    let shown = engine.message(id).await.unwrap();
    assert!(
        shown.body_text.contains("quarterly numbers"),
        "{}",
        shown.body_text
    );
    assert_eq!(server.raw_fetches(), [vec![uid]], "fetched on open");
    assert_eq!(headers_only(&engine).await, 0);
    assert_eq!(
        found_locally(&engine, "quarterly").await,
        1,
        "searchable now"
    );
    engine.message(id).await.unwrap();
    assert_eq!(
        server.raw_fetches().len(),
        1,
        "stored: read offline from now on"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_the_reader_shows_the_stand_in_and_tries_again_later() {
    let server = FakeServer::new(QRESYNC);
    server.deliver("INBOX", &mail("later", "the rest", 10));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine
        .set_download_options(policy(BodyDownload::Headers, None, None))
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();
    let id = id_of(&engine, "later").await;

    server.set_offline(true);
    let shown = engine.message(id).await.unwrap();
    assert!(
        shown.body_text.contains("Only the header"),
        "{}",
        shown.body_text
    );
    assert_eq!(shown.subject.as_deref(), Some("later"));
    server.set_offline(false);
    let shown = engine.message(id).await.unwrap();
    assert!(shown.body_text.contains("the rest"), "{}", shown.body_text);
}

/// A server cannot slip another message in under a stored header: a body with another
/// Message-ID is neither stored when read nor filled in by a sync; the reader keeps the
/// stand-in, saving the message fails, and the real body is taken once the server has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_with_another_message_id_is_not_taken() {
    let server = FakeServer::new(QRESYNC);
    let uid = server.deliver("INBOX", &mail("invoice", "pay the usual account", 10));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine
        .set_download_options(policy(BodyDownload::Headers, None, None))
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();
    let id = id_of(&engine, "invoice").await;
    server.replace_raw("INBOX", uid, &mail("swapped", "pay another account", 10));

    let shown = engine.message(id).await.unwrap();
    assert!(
        shown.body_text.contains("Only the header"),
        "{}",
        shown.body_text
    );
    assert!(!shown.body_text.contains("another account"));
    assert_eq!(headers_only(&engine).await, 1);
    let saved = data_dir.path().join("saved.eml");
    let refused = engine.save_message(id, saved.clone()).await;
    assert!(
        matches!(refused, Err(hermod_engine::Error::OtherMessage(other)) if other == id),
        "{refused:?}"
    );
    assert!(!saved.exists());

    engine
        .set_download_options(policy(BodyDownload::Full, None, None))
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(headers_only(&engine).await, 1, "not filled in either");
    assert_eq!(found_locally(&engine, "another").await, 0);

    server.replace_raw("INBOX", uid, &mail("invoice", "pay the usual account", 10));
    let shown = engine.message(id).await.unwrap();
    assert!(
        shown.body_text.contains("usual account"),
        "{}",
        shown.body_text
    );
    assert_eq!(headers_only(&engine).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_young_and_small_mail_comes_whole() {
    let server = FakeServer::new(QRESYNC);
    let old = server.deliver_received("INBOX", &mail("old", "a", 10), Some(now() - 60 * DAY));
    let large = server.deliver("INBOX", &mail("large", "b", 4_000));
    let small = server.deliver("INBOX", &mail("small", "c", 10));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine
        .set_download_options(policy(BodyDownload::Full, Some(30), Some(2)))
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();

    assert_eq!(server.raw_fetches(), [vec![small]]);
    let mut headers = server.header_fetches().concat();
    headers.sort();
    assert_eq!(headers, [old, large]);
    assert_eq!(headers_only(&engine).await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allowing_more_fills_in_the_bodies_newest_first() {
    let server = FakeServer::new(QRESYNC);
    let first = server.deliver("INBOX", &mail("first", "a", 10));
    let second = server.deliver("INBOX", &mail("second", "b", 10));
    let third = server.deliver("INBOX", &mail("third", "c", 10));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine
        .set_download_options(policy(BodyDownload::Headers, None, None))
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(headers_only(&engine).await, 3);

    engine
        .set_download_options(policy(BodyDownload::Full, None, None))
        .await
        .unwrap();
    assert_eq!(
        headers_only(&engine).await,
        3,
        "takes effect with the next sync"
    );
    engine.sync(&account_id()).await.unwrap();
    // One batch (newest first by the store's order; the fake lists a fetch by UID).
    assert_eq!(server.raw_fetches(), [vec![first, second, third]]);
    assert_eq!(headers_only(&engine).await, 0);
    assert_eq!(found_locally(&engine, "c").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_left_out_is_listed_greyed_and_synced_when_opened() {
    let server = FakeServer::new(QRESYNC);
    server.add_mailbox("Archive");
    let archived = server.deliver("Archive", &mail("archived", "old", 10));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    let mut options = DownloadOptions {
        account: "work".to_owned(),
        ..DownloadOptions::default()
    };
    options.folders.push(FolderDownload {
        name: "Archive".to_owned(),
        sync: false,
        policy: None,
    });
    engine.set_download_options(options).await.unwrap();
    engine.sync(&account_id()).await.unwrap();

    let mailboxes = engine.mailboxes(&account_id()).await.unwrap();
    let archive = mailboxes
        .iter()
        .find(|mailbox| mailbox.name == "Archive")
        .unwrap();
    assert!(!archive.synced, "listed, but not synced");
    assert_eq!(archive.message_count, 0);
    assert_eq!(server.raw_fetches(), Vec::<Vec<Uid>>::new());
    assert!(
        mailboxes
            .iter()
            .any(|mailbox| mailbox.name == "INBOX" && mailbox.synced)
    );

    engine.sync_folder(MailboxId(archive.id)).await.unwrap();
    assert_eq!(server.raw_fetches(), [vec![archived]]);
    let listed = engine.messages(MailboxId(archive.id), 0, 10).await.unwrap();
    assert_eq!(listed.len(), 1);

    // Renamed here, it keeps its options under its new name.
    engine
        .rename_mailbox(MailboxId(archive.id), None, "Old")
        .await
        .unwrap();
    let options = engine.download_options(&account_id()).unwrap();
    assert_eq!(options.folders.len(), 1);
    assert_eq!(options.folders[0].name, "Old");
    assert!(!options.syncs("Old"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_finds_what_only_its_body_says() {
    let server = FakeServer::new(QRESYNC);
    server.deliver("INBOX", &mail("report", "the merger is secret", 10));
    server.deliver("INBOX", &mail("lunch", "pizza today", 10));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine
        .set_download_options(policy(BodyDownload::Headers, None, None))
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(found_locally(&engine, "merger").await, 0);

    let request = ServerSearchRequest {
        query: "merger".to_owned(),
        scope: SearchScope::Everywhere,
    };
    let result = engine.search_on_server(&request).await.unwrap();
    assert_eq!(result.failed, Vec::<String>::new());
    let subjects: Vec<_> = result
        .messages
        .iter()
        .map(|hit| hit.subject.clone())
        .collect();
    assert_eq!(subjects, [Some("report".to_owned())]);
    assert_eq!(
        server.searches().len(),
        1,
        "INBOX only: no other folder has mail"
    );

    server.set_offline(true);
    let offline = engine.search_on_server(&request).await.unwrap();
    assert_eq!(offline.messages.len(), 0);
    assert_eq!(offline.failed.len(), 1, "{:?}", offline.failed);
    server.set_offline(false);

    // What is typed goes to every server: a very long query is refused before any is asked.
    let long = ServerSearchRequest {
        query: "m".repeat(1001),
        scope: SearchScope::Everywhere,
    };
    let refused = engine.search_on_server(&long).await;
    assert!(
        matches!(refused, Err(hermod_engine::Error::InvalidSearch(_))),
        "{refused:?}"
    );
    assert_eq!(server.searches().len(), 1, "no server was asked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rules_and_news_work_on_headers_only_mail() {
    let server = FakeServer::new(QRESYNC);
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine
        .set_download_options(policy(BodyDownload::Headers, None, None))
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();
    let mut events = engine.subscribe();
    server.deliver("INBOX", &mail("fresh", "unseen body", 10));
    engine.sync(&account_id()).await.unwrap();

    let mut announced = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::NewMail { messages, .. } = event {
            announced.extend(messages.into_iter().map(|item| item.subject));
        }
    }
    assert_eq!(announced, ["fresh".to_owned()]);
    assert_eq!(
        server.raw_fetches(),
        Vec::<Vec<Uid>>::new(),
        "announced from its header"
    );
}

/// A server with an old large message in INBOX, one in Drafts and one with a queued change.
fn protected_server() -> (FakeServer, Uid) {
    let server = FakeServer::new(QRESYNC);
    server.add_special_mailbox("Drafts", SpecialUse::Drafts);
    let old = Some(now() - 400 * DAY);
    let droppable = server.deliver_received("INBOX", &mail("droppable", "old body", 20_000), old);
    server.deliver_received("INBOX", &mail("queued", "flag change waits", 20_000), old);
    server.deliver_received("Drafts", &mail("draft", "never dropped", 20_000), old);
    server.deliver_received("INBOX", &mail("small", "too small to bother", 10), old);
    (server, droppable)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn free_space_drops_old_bodies_but_never_protected_mail() {
    let (server, droppable) = protected_server();
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();
    server.set_imap_offline(true);
    let queued = id_of(&engine, "queued").await;
    engine.set_flag(queued, "\\Flagged", true).await.unwrap();

    let request = FreeSpaceRequest {
        account: "work".to_owned(),
        older_than_days: Some(365),
        larger_than_kb: None,
    };
    let preview = engine.free_space_preview(&request).await.unwrap();
    assert_eq!(preview.messages, 1, "only the droppable one");
    assert!(preview.bytes > 20_000, "{preview:?}");
    assert_eq!(headers_only(&engine).await, 0, "a preview changes nothing");
    let freed = engine.free_space(&request).await.unwrap();
    assert_eq!(freed.messages, 1);
    assert!(
        freed.bytes > 18_000 && freed.bytes <= preview.bytes,
        "{freed:?}"
    );
    assert_eq!(headers_only(&engine).await, 1);
    assert_eq!(
        found_locally(&engine, "flag").await,
        1,
        "kept bodies stay searchable"
    );

    server.set_imap_offline(false);
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(headers_only(&engine).await, 1, "the sync does not undo it");
    let id = id_of(&engine, "droppable").await;
    let shown = engine.message(id).await.unwrap();
    assert!(shown.body_text.contains("old body"), "{}", shown.body_text);
    assert_eq!(server.raw_fetches().concat().last(), Some(&droppable));
    let none = FreeSpaceRequest {
        older_than_days: None,
        ..request
    };
    assert!(
        engine.free_space_preview(&none).await.is_err(),
        "say what to drop"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn free_space_keeps_pop3_mail() {
    let server = FakeServer::new(QRESYNC);
    let data_dir = TempDir::new().unwrap();
    let mut pop = account();
    pop.id = AccountId::new("home").unwrap();
    pop.incoming = Incoming::Pop3(hermod_engine::PopServer {
        host: "pop.example.org".to_owned(),
        port: 995,
        security: ConnectionSecurity::Tls,
        username: "me".to_owned(),
        leave_on_server: true,
        delete_after_days: None,
        delete_when_deleted_locally: false,
    });
    let engine = Engine::open(
        data_dir.path(),
        vec![pop],
        FakeConnector(server),
        EngineSettings::default(),
    )
    .unwrap();
    let request = FreeSpaceRequest {
        account: "home".to_owned(),
        older_than_days: Some(1),
        larger_than_kb: None,
    };
    assert!(engine.free_space_preview(&request).await.is_err());
    assert!(engine.free_space(&request).await.is_err());
    assert!(engine.storage().await.unwrap()[0].local);
    assert!(
        engine
            .download_options(&AccountId::new("home").unwrap())
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_export_leaves_headers_only_mail_out_and_names_it() {
    let server = FakeServer::new(QRESYNC);
    server.deliver("INBOX", &mail("kept", "the whole message", 100));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();
    engine
        .set_download_options(policy(BodyDownload::Headers, None, None))
        .await
        .unwrap();
    server.deliver("INBOX", &mail("header", "never fetched", 100));
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(headers_only(&engine).await, 1);
    let fetches = server.raw_fetches().len();

    let inbox = engine.mailbox_named(&account_id(), "INBOX").await.unwrap();
    let path = data_dir.path().join("inbox.mbox");
    let control = hermod_engine::TransferControl::new(|_| {});
    let report = engine
        .export_mailbox(inbox, path.clone(), control)
        .await
        .unwrap();
    assert_eq!((report.messages, report.skipped), (1, 1));
    assert_eq!(report.skipped_subjects, ["header"]);
    assert_eq!(server.raw_fetches().len(), fetches, "no body fetched");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("Subject: kept"), "{text}");
    assert!(!text.contains("Subject: header"), "{text}");
    assert_eq!(headers_only(&engine).await, 1);
}

#[tokio::test]
async fn the_options_survive_a_restart_and_the_next_save() {
    let server = FakeServer::new(QRESYNC);
    let data_dir = tempfile::tempdir().expect("data dir");
    let config_dir = tempfile::tempdir().expect("config dir");
    let config_file = config_dir.path().join("accounts.toml");
    let chosen = policy(BodyDownload::Headers, None, None);
    let all_unread = hermod_protocol::SmartInbox {
        all_unread: true,
        ..Default::default()
    };
    Config {
        accounts: vec![account()],
        smart_inbox: all_unread.clone(),
        downloads: vec![chosen.clone()],
        ..Config::default()
    }
    .save(&config_file)
    .expect("write accounts file");
    // As the app starts: it reads the file itself and hands the engine what it read.
    let start = || {
        Engine::from_config(
            data_dir.path(),
            Config::load(&config_file).expect("read accounts file"),
            config_file.clone(),
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("open engine")
    };

    let engine = start();
    assert_eq!(
        engine.download_options(&account_id()).expect("options"),
        chosen
    );
    // Another setting saves the whole file: the options stay in it.
    let general = engine.general_settings().await.expect("general settings");
    engine
        .set_general_settings(general)
        .await
        .expect("save settings");
    drop(engine);
    let engine = start();
    assert_eq!(
        engine.download_options(&account_id()).expect("options"),
        chosen
    );
    assert_eq!(engine.smart_inbox(), all_unread);
}
