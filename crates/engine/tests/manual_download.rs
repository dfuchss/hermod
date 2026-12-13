//! IMAP mail too large to download by itself, against the fake server: stored by its header
//! only, never downloaded on its own (not by opening it, not by the fill-in), and downloaded
//! by hand piece by piece, with progress, cancel, and the check that it is the stored message.

use hermod_engine::fake::{FakeConnector, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, DownloadLimits, Engine, EngineSettings, Error,
    ImapServer, Incoming, MessageId, TransferControl,
};
use hermod_protocol::TransferProgress;
use std::sync::{Arc, Mutex};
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

/// A mail with a body of about `bytes` bytes.
fn mail(subject: &str, bytes: usize) -> Vec<u8> {
    let mut raw = format!(
        "From: Alice <alice@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Message-ID: <{subject}@example.org>\r\n\r\nall about {subject}\r\n"
    )
    .into_bytes();
    raw.extend("0123456789abcdef\r\n".repeat(bytes / 18).bytes());
    raw
}

/// The engine downloads mail of up to 100 kB by itself.
fn open_engine(server: &FakeServer, data_dir: &TempDir) -> Engine<FakeConnector> {
    let settings = EngineSettings {
        download_limits: DownloadLimits {
            imap: 100_000,
            ..DownloadLimits::default()
        },
        ..EngineSettings::default()
    };
    Engine::open(
        data_dir.path(),
        vec![account()],
        FakeConnector(server.clone()),
        settings,
    )
    .expect("open engine")
}

async fn id_of(engine: &Engine<FakeConnector>, subject: &str) -> MessageId {
    let found = engine
        .messages_named(&account_id(), "INBOX", 0, 100)
        .await
        .expect("list")
        .into_iter()
        .find(|message| message.subject.as_deref() == Some(subject))
        .unwrap_or_else(|| panic!("{subject} listed"));
    MessageId(found.id)
}

fn recorded() -> (TransferControl, Arc<Mutex<Vec<TransferProgress>>>) {
    let progress = Arc::new(Mutex::new(Vec::new()));
    let control = TransferControl::new({
        let progress = Arc::clone(&progress);
        move |step| progress.lock().expect("progress").push(step)
    });
    (control, progress)
}

fn downloads_left(data_dir: &TempDir) -> usize {
    std::fs::read_dir(data_dir.path().join("blobs").join("downloads")).map_or(0, Iterator::count)
}

/// Too large, a message is stored by its header and offered for download; opening it and
/// later syncs (with the fill-in of missing bodies) never download it. Downloaded by hand it
/// comes in pieces of at most 1 MiB and is then stored whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_too_large_message_is_downloaded_only_by_hand_and_in_pieces() {
    let server = FakeServer::new(QRESYNC);
    let raw = mail("huge", 2_500_000);
    let huge = server.deliver("INBOX", &raw);
    server.deliver("INBOX", &mail("small", 10));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();
    let id = id_of(&engine, "huge").await;
    let shown = engine.message(id).await.unwrap();
    assert_eq!(shown.download_size, Some(raw.len() as u64));
    assert_eq!(shown.body_text, "");
    engine.sync(&account_id()).await.unwrap();
    assert!(
        server
            .raw_fetches()
            .iter()
            .all(|uids| !uids.contains(&huge)),
        "never downloaded by itself"
    );
    assert_eq!(server.partial_fetches().len(), 0);

    let (control, progress) = recorded();
    engine.download_message(id, control).await.unwrap();
    let pieces = server.partial_fetches();
    assert_eq!(pieces.len(), 3, "{pieces:?}");
    assert!(
        pieces
            .iter()
            .all(|(uid, _, bytes)| *uid == huge && *bytes <= 1024 * 1024)
    );
    let progress = progress.lock().unwrap().clone();
    assert_eq!(progress.len(), 3);
    assert_eq!(progress[2].done, raw.len() as u64);

    let shown = engine.message(id).await.unwrap();
    assert_eq!(shown.download_size, None);
    assert!(shown.body_text.starts_with("all about huge"));
    let saved = data_dir.path().join("huge.eml");
    engine.save_message(id, saved.clone()).await.unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), raw);
    assert_eq!(engine.search("about huge", 10).await.unwrap().len(), 1);
    assert_eq!(downloads_left(&data_dir), 0);

    // Whole now: no more downloads, not even by hand.
    engine.sync(&account_id()).await.unwrap();
    engine
        .download_message(id, TransferControl::new(|_| {}))
        .await
        .unwrap();
    assert_eq!(server.partial_fetches().len(), 3);
}

/// Cancelled, failed or gone from the server: the header-only row stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_download_by_hand_leaves_the_message_as_it_was() {
    let server = FakeServer::new(QRESYNC);
    let huge = server.deliver("INBOX", &mail("huge", 2_500_000));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();
    let id = id_of(&engine, "huge").await;

    // Cancelled once the first piece is in.
    let itself = Arc::new(std::sync::OnceLock::<TransferControl>::new());
    let control = TransferControl::new({
        let itself = Arc::clone(&itself);
        move |_| itself.get().into_iter().for_each(TransferControl::cancel)
    });
    itself.set(control.clone()).unwrap();
    let result = engine.download_message(id, control).await;
    assert!(
        matches!(result, Err(Error::DownloadCancelled)),
        "{result:?}"
    );
    assert_eq!(server.partial_fetches().len(), 1, "stopped after a piece");

    server.ignore_partial_ranges();
    let result = engine
        .download_message(id, TransferControl::new(|_| {}))
        .await;
    assert!(matches!(result, Err(Error::NoPartialFetch)), "{result:?}");

    server.expunge("INBOX", huge);
    let result = engine
        .download_message(id, TransferControl::new(|_| {}))
        .await;
    assert!(matches!(result, Err(Error::GoneFromServer)), "{result:?}");

    let shown = engine.message(id).await.unwrap();
    assert!(shown.download_size.is_some());
    assert_eq!(downloads_left(&data_dir), 0);
}

/// The download must carry the stored Message-ID: another message under the UID (a server
/// that broke its numbering) is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_by_hand_takes_only_the_stored_message() {
    let server = FakeServer::new(QRESYNC);
    let huge = server.deliver("INBOX", &mail("huge", 200_000));
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();
    let id = id_of(&engine, "huge").await;
    server.replace_raw("INBOX", huge, &mail("other", 200_000));
    let result = engine
        .download_message(id, TransferControl::new(|_| {}))
        .await;
    assert!(matches!(result, Err(Error::OtherMessage(_))), "{result:?}");
    assert!(engine.message(id).await.unwrap().download_size.is_some());
}

/// `RFC822.SIZE` may be an estimate: a download near it is taken, one grossly off it (far
/// more, stopped at once, or far less) is discarded and the message stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_by_hand_far_off_its_size_is_discarded() {
    let server = FakeServer::new(QRESYNC);
    let raw = mail("huge", 2_500_000);
    let huge = server.deliver("INBOX", &raw);
    let data_dir = TempDir::new().unwrap();
    let engine = open_engine(&server, &data_dir);
    engine.sync(&account_id()).await.unwrap();
    let id = id_of(&engine, "huge").await;
    let length = u32::try_from(raw.len()).unwrap();

    server.set_reported_size_of(huge, 500_000);
    let before = server.partial_fetches().len();
    let result = engine
        .download_message(id, TransferControl::new(|_| {}))
        .await;
    assert!(
        matches!(
            result,
            Err(Error::WrongSize {
                announced: 500_000,
                ..
            })
        ),
        "{result:?}"
    );
    assert_eq!(
        server.partial_fetches().len() - before,
        2,
        "stopped at once"
    );

    server.set_reported_size_of(huge, 2 * length + 2 * 1024 * 1024);
    let result = engine
        .download_message(id, TransferControl::new(|_| {}))
        .await;
    assert!(
        matches!(result, Err(Error::WrongSize { received, .. }) if received == u64::from(length)),
        "{result:?}"
    );
    assert!(engine.message(id).await.unwrap().download_size.is_some());
    assert_eq!(downloads_left(&data_dir), 0);

    // An estimate (other line endings) is near enough.
    server.set_reported_size_of(huge, length - 50_000);
    engine
        .download_message(id, TransferControl::new(|_| {}))
        .await
        .unwrap();
    assert_eq!(engine.message(id).await.unwrap().download_size, None);
}

/// While a message is being downloaded by hand, a second download of it is refused; once the
/// first is done, it is whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_is_downloaded_by_hand_once_at_a_time() {
    let server = FakeServer::new(QRESYNC);
    let raw = mail("huge", 2_500_000);
    server.deliver("INBOX", &raw);
    let data_dir = TempDir::new().unwrap();
    let engine = Arc::new(open_engine(&server, &data_dir));
    engine.sync(&account_id()).await.unwrap();
    let id = id_of(&engine, "huge").await;
    server.set_fetch_delay(std::time::Duration::from_millis(300));

    let first = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move {
            engine
                .download_message(id, TransferControl::new(|_| {}))
                .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let second = engine
        .download_message(id, TransferControl::new(|_| {}))
        .await;
    assert!(
        matches!(second, Err(Error::AlreadyDownloading)),
        "{second:?}"
    );
    first.await.unwrap().unwrap();
    assert_eq!(engine.message(id).await.unwrap().download_size, None);
    assert_eq!(server.partial_fetches().len(), 3);
}
