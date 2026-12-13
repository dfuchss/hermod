//! `EngineEvent::NewMail`: which synced or polled mail is announced for a notification.

use hermod_engine::fake::{FakeConnector, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineEvent, EngineSettings, ImapServer,
    Incoming, PopServer,
};
use hermod_protocol::NewMailItem;
use tempfile::TempDir;
use tokio::sync::broadcast;

fn account_id() -> AccountId {
    AccountId::new("work").expect("valid account id")
}

fn account(incoming: Incoming) -> AccountConfig {
    AccountConfig {
        id: account_id(),
        incoming,
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
        smtp: None,
        sender: None,
    }
}

fn imap() -> Incoming {
    Incoming::Imap(ImapServer {
        host: "imap.example.org".to_owned(),
        port: 993,
        security: ConnectionSecurity::Tls,
        username: "me@example.org".to_owned(),
    })
}

fn pop3() -> Incoming {
    Incoming::Pop3(PopServer {
        host: "pop.example.org".to_owned(),
        port: 995,
        security: ConnectionSecurity::Tls,
        username: "me".to_owned(),
        leave_on_server: true,
        delete_after_days: None,
        delete_when_deleted_locally: false,
    })
}

fn mail(subject: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Message-ID: <{subject}@example.org>\r\n\r\nSecret body of {subject}\r\n"
    )
    .into_bytes()
}

struct Setup {
    _directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
    events: broadcast::Receiver<EngineEvent>,
}

impl Setup {
    fn new(incoming: Incoming) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(QRESYNC);
        let engine = Engine::open(
            directory.path(),
            vec![account(incoming)],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("open engine");
        let events = engine.subscribe();
        Self {
            _directory: directory,
            server,
            engine,
            events,
        }
    }

    /// Syncs and returns what the sync announced as new, per mailbox.
    async fn sync(&mut self) -> Vec<(String, Vec<NewMailItem>)> {
        self.engine.sync(&account_id()).await.expect("sync");
        let mut news = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if let EngineEvent::NewMail {
                mailbox, messages, ..
            } = event
            {
                news.push((mailbox, messages));
            }
        }
        news
    }
}

#[tokio::test]
async fn the_first_sync_of_an_account_announces_nothing_and_later_mail_does() {
    let mut setup = Setup::new(imap());
    setup.server.deliver("INBOX", &mail("old"));
    assert_eq!(setup.sync().await.len(), 0);

    setup.server.deliver("INBOX", &mail("fresh"));
    let news = setup.sync().await;
    assert_eq!(news.len(), 1);
    let (mailbox, messages) = &news[0];
    assert_eq!(mailbox, "INBOX");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].from, "Alice <alice@example.org>");
    assert_eq!(messages[0].subject, "fresh");
    let json = serde_json::to_string(&news).unwrap();
    assert!(!json.contains("Secret body"), "{json}");
    assert!(setup.sync().await.is_empty(), "announced once");
}

#[tokio::test]
async fn read_mail_and_other_mailboxes_are_not_announced() {
    let mut setup = Setup::new(imap());
    setup.server.add_mailbox("Sent");
    assert_eq!(setup.sync().await.len(), 0);

    let uid = setup.server.deliver("INBOX", &mail("read already"));
    setup.server.set_flags("INBOX", uid, &["\\Seen"]);
    setup.server.deliver("Sent", &mail("my own"));
    setup.server.deliver("INBOX", &mail("unread"));
    let news = setup.sync().await;
    let subjects: Vec<_> = news
        .iter()
        .flat_map(|(_, messages)| messages.iter().map(|item| item.subject.as_str()))
        .collect();
    assert_eq!(subjects, ["unread"]);
}

#[tokio::test]
async fn pop3_polls_announce_like_imap_syncs() {
    let mut setup = Setup::new(pop3());
    let pop = setup.server.pop();
    pop.deliver(&mail("waiting"));
    assert!(setup.sync().await.is_empty(), "the first poll is no news");

    pop.deliver(&mail("arrived"));
    let news = setup.sync().await;
    assert_eq!(news.len(), 1);
    assert_eq!(news[0].0, "INBOX");
    assert_eq!(news[0].1[0].subject, "arrived");
}

#[tokio::test]
async fn old_mail_moved_into_the_inbox_is_no_news() {
    let mut setup = Setup::new(imap());
    setup.server.add_mailbox("Archive");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs();
    let week_ago = i64::try_from(now).expect("seconds fit") - 7 * 24 * 60 * 60;
    let old = setup
        .server
        .deliver_received("Archive", &mail("last week"), Some(week_ago));
    assert_eq!(setup.sync().await.len(), 0);

    // Another client moves it back into the INBOX; the server keeps its INTERNALDATE.
    setup.server.move_message("Archive", old, "INBOX");
    setup.server.deliver("INBOX", &mail("fresh"));
    let news = setup.sync().await;
    let subjects: Vec<_> = news
        .iter()
        .flat_map(|(_, messages)| messages.iter().map(|item| item.subject.as_str()))
        .collect();
    assert_eq!(subjects, ["fresh"]);
}
