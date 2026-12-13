//! New mail stored by a sync or poll that broke off (a dropped connection, a crash): the next
//! one still sorts it with the rules and announces it, each exactly once, and old mail (a
//! first sync, a renumbered INBOX, mail read elsewhere) is never news.

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer, Stall};
use hermod_engine::{
    AccountConfig, AccountId, Config, ConnectionSecurity, Engine, EngineEvent, EngineSettings,
    ImapServer, Incoming, MailRule, MailboxId, MessageId, PopServer, RuleAction, RuleCondition,
    TextCondition, TextTest,
};
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::broadcast;

fn account_id() -> AccountId {
    AccountId::new("work").expect("valid account id")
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

const LIST: &str = "Rust users <rust@lists.example.org>";
const ALICE: &str = "Alice <alice@example.org>";

fn mail(from: &str, subject: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Message-ID: <{}@example.org>\r\n\r\nabout {subject}\r\n",
        subject.replace(' ', ".")
    )
    .into_bytes()
}

/// Mailing list mail moves to `lists`, receipts are marked read.
fn rules(lists: MailboxId) -> Vec<MailRule> {
    let contains = |value: &str| TextCondition {
        test: TextTest::Contains,
        value: value.to_owned(),
    };
    let rule = |name: &str, condition, action| MailRule {
        name: name.to_owned(),
        enabled: true,
        accounts: Some(vec!["work".to_owned()]),
        conditions: vec![condition],
        actions: vec![action],
        ..MailRule::default()
    };
    vec![
        rule(
            "Lists",
            RuleCondition::From(contains("lists.example.org")),
            RuleAction::Move { folder: lists.0 },
        ),
        rule(
            "Receipts",
            RuleCondition::Subject(contains("receipt")),
            RuleAction::MarkRead,
        ),
    ]
}

/// An engine on the accounts file in `directory` (the rules are kept there).
fn open(directory: &Path, server: &FakeServer) -> Engine<FakeConnector> {
    Engine::from_config_file(
        &directory.join("data"),
        &directory.join("accounts.toml"),
        FakeConnector(server.clone()),
        EngineSettings::default(),
    )
    .expect("open engine")
}

struct Setup {
    directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
    events: broadcast::Receiver<EngineEvent>,
}

impl Setup {
    /// An account on a server with a Lists folder, without rules and not synced yet.
    fn new(incoming: Incoming) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_mailbox("Lists");
        let account = AccountConfig {
            id: account_id(),
            incoming,
            openpgp: hermod_engine::OpenPgpSettings::default(),
            smime: hermod_engine::SmimeSettings::default(),
            authentication: hermod_engine::AuthenticationSettings::default(),
            invitation_calendar: None,
            smtp: None,
            sender: None,
        };
        let config = Config {
            accounts: vec![account],
            ..Config::default()
        };
        config
            .save(&directory.path().join("accounts.toml"))
            .expect("save config");
        let engine = open(directory.path(), &server);
        let events = engine.subscribe();
        Self {
            directory,
            server,
            engine,
            events,
        }
    }

    /// Synced once, with the [`rules`] on its Lists folder (made here for POP3).
    async fn with_rules(incoming: Incoming) -> Self {
        let pop = matches!(incoming, Incoming::Pop3(_));
        let mut setup = Self::new(incoming);
        assert!(setup.sync().await.is_empty(), "the first sync");
        let lists = if pop {
            setup
                .engine
                .create_mailbox(&account_id(), None, "Lists")
                .await
                .expect("create Lists")
        } else {
            setup.folder("Lists").await
        };
        setup
            .engine
            .set_mail_rules(rules(lists))
            .await
            .expect("save rules");
        setup
    }

    async fn folder(&self, name: &str) -> MailboxId {
        self.engine
            .mailbox_named(&account_id(), name)
            .await
            .expect("mailbox")
    }

    /// Syncs; returns the subjects announced, sorted.
    async fn sync(&mut self) -> Vec<String> {
        self.engine.sync(&account_id()).await.expect("sync");
        self.announced()
    }

    /// A sync that breaks off: it announces nothing.
    async fn broken_sync(&mut self) {
        assert!(
            self.engine.sync(&account_id()).await.is_err(),
            "the sync broke off"
        );
        let announced = self.announced();
        assert!(announced.is_empty(), "announced {announced:?}");
    }

    fn announced(&mut self) -> Vec<String> {
        let mut news = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            match event {
                EngineEvent::NewMail { messages, .. } => {
                    news.extend(messages.into_iter().map(|item| item.subject));
                }
                EngineEvent::RulesFailed { error, .. } => panic!("rules failed: {error}"),
                _ => {}
            }
        }
        news.sort();
        news
    }

    /// The subjects listed in the folder, sorted, with whether each is read.
    async fn listed(&self, name: &str) -> Vec<(String, bool)> {
        listed(&self.engine, name).await
    }
}

async fn listed(engine: &Engine<FakeConnector>, name: &str) -> Vec<(String, bool)> {
    let mut listed: Vec<_> = engine
        .messages_named(&account_id(), name, 0, 100)
        .await
        .expect("list")
        .into_iter()
        .map(|message| {
            let seen = message.flags.iter().any(|flag| flag == "\\Seen");
            (message.subject.clone().unwrap_or_default(), seen)
        })
        .collect();
    listed.sort();
    listed
}

fn subjects(listed: &[(String, bool)]) -> Vec<&str> {
    listed.iter().map(|(subject, _)| subject.as_str()).collect()
}

#[tokio::test]
async fn mail_of_a_sync_that_broke_off_is_sorted_and_announced_once() {
    let mut setup = Setup::with_rules(imap()).await;
    for (from, subject) in [
        (ALICE, "read elsewhere"),
        (LIST, "digest"),
        (ALICE, "your receipt"),
        (ALICE, "one"),
        (ALICE, "two"),
        (ALICE, "three"),
    ] {
        setup.server.deliver("INBOX", &mail(from, subject));
    }
    // The first three are stored, then the connection drops.
    setup.server.break_after_downloads(3);
    setup.broken_sync().await;
    assert_eq!(
        subjects(&setup.listed("INBOX").await),
        ["digest", "read elsewhere", "your receipt"]
    );
    let read = setup.server.uids("INBOX")[0];
    setup.server.set_flags("INBOX", read, &["\\Seen"]);

    // The next sync downloads the rest and handles all of it: once, rules first.
    assert_eq!(setup.sync().await, ["one", "three", "two"]);
    assert_eq!(subjects(&setup.listed("Lists").await), ["digest"]);
    assert!(
        setup
            .listed("INBOX")
            .await
            .contains(&("your receipt".to_owned(), true))
    );
    assert!(setup.sync().await.is_empty(), "announced once");
    let lists = setup.server.uids("Lists");
    assert_eq!(lists.len(), 1, "moved once");
    setup.server.deliver("INBOX", &mail(ALICE, "later"));
    assert_eq!(setup.sync().await, ["later"]);
}

/// A process that dies while a download of `server` hangs after `stored` messages.
fn crash_while_syncing(directory: &Path, server: &FakeServer, stored: usize) {
    server.stall_after_downloads(stored);
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let engine = Arc::new(open(directory, server));
        let syncing = Arc::clone(&engine);
        tokio::spawn(async move { syncing.sync(&account_id()).await });
        server.wait_until_stalled().await;
    });
    drop(runtime);
}

#[test]
fn mail_stored_before_a_crash_is_sorted_and_announced_after_the_restart() {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let setup = runtime.block_on(Setup::with_rules(imap()));
    let Setup {
        directory,
        server,
        engine,
        ..
    } = setup;
    runtime.block_on(engine.shutdown());
    drop(engine);
    drop(runtime);
    for (from, subject) in [(LIST, "digest"), (ALICE, "one"), (ALICE, "two")] {
        server.deliver("INBOX", &mail(from, subject));
    }
    crash_while_syncing(directory.path(), &server, 2);

    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            let engine = open(directory.path(), &server);
            let mut events = engine.subscribe();
            assert_eq!(
                subjects(&listed(&engine, "INBOX").await),
                ["digest", "one"],
                "stored before the crash"
            );
            engine.sync(&account_id()).await.expect("sync");
            engine.sync(&account_id()).await.expect("sync");
            let mut news = Vec::new();
            while let Ok(event) = events.try_recv() {
                if let EngineEvent::NewMail { messages, .. } = event {
                    news.extend(messages.into_iter().map(|item| item.subject));
                }
            }
            news.sort();
            assert_eq!(news, ["one", "two"], "each once");
            assert_eq!(subjects(&listed(&engine, "Lists").await), ["digest"]);
            engine.shutdown().await;
        });
    assert_eq!(server.uids("Lists").len(), 1, "moved once");
}

#[tokio::test]
async fn a_first_sync_that_broke_off_announces_nothing() {
    let mut setup = Setup::new(imap());
    for subject in ["old one", "old two", "old three"] {
        setup.server.deliver("INBOX", &mail(ALICE, subject));
    }
    setup.server.break_after_downloads(1);
    setup.broken_sync().await;
    assert!(setup.sync().await.is_empty(), "the rest of the first sync");
    assert_eq!(setup.listed("INBOX").await.len(), 3);
    setup.server.deliver("INBOX", &mail(ALICE, "new"));
    assert_eq!(setup.sync().await, ["new"]);
}

#[tokio::test]
async fn a_renumbered_inbox_announces_nothing_even_after_a_break() {
    let mut setup = Setup::new(imap());
    for subject in ["old one", "old two", "old three"] {
        setup.server.deliver("INBOX", &mail(ALICE, subject));
    }
    assert!(setup.sync().await.is_empty(), "the first sync");
    setup.server.renumber("INBOX", 2);
    setup.server.break_after_downloads(2);
    setup.broken_sync().await;
    assert!(setup.sync().await.is_empty(), "downloaded anew: no news");
    assert_eq!(setup.listed("INBOX").await.len(), 3);
    setup.server.deliver("INBOX", &mail(ALICE, "new"));
    assert_eq!(setup.sync().await, ["new"]);
    assert!(setup.sync().await.is_empty(), "announced once");
}

#[tokio::test]
async fn mail_of_a_poll_that_broke_off_is_sorted_and_announced_once() {
    let mut setup = Setup::with_rules(pop3()).await;
    let pop = setup.server.pop();
    for (from, subject) in [
        (LIST, "digest"),
        (ALICE, "your receipt"),
        (ALICE, "one"),
        (ALICE, "two"),
    ] {
        pop.deliver(&mail(from, subject));
    }
    // "digest" and "your receipt" are stored, then the connection drops.
    pop.break_at_retr(3);
    setup.broken_sync().await;
    assert_eq!(setup.listed("INBOX").await.len(), 2);

    assert_eq!(setup.sync().await, ["one", "two"]);
    assert_eq!(subjects(&setup.listed("Lists").await), ["digest"]);
    assert_eq!(
        setup.listed("INBOX").await,
        [
            ("one".to_owned(), false),
            ("two".to_owned(), false),
            ("your receipt".to_owned(), true),
        ]
    );
    assert!(setup.sync().await.is_empty(), "announced once");
    pop.deliver(&mail(ALICE, "later"));
    assert_eq!(setup.sync().await, ["later"]);
}

#[test]
fn mail_polled_before_a_crash_is_sorted_and_announced_after_the_restart() {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let Setup {
        directory,
        server,
        engine,
        ..
    } = runtime.block_on(Setup::with_rules(pop3()));
    runtime.block_on(engine.shutdown());
    drop(engine);
    drop(runtime);
    let pop = server.pop();
    for (from, subject) in [(LIST, "digest"), (ALICE, "one"), (ALICE, "two")] {
        pop.deliver(&mail(from, subject));
    }
    // Everything is stored, but the poll never ends.
    pop.stall_at(Stall::Quit);
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            let engine = Arc::new(open(directory.path(), &server));
            let polling = Arc::clone(&engine);
            tokio::spawn(async move { polling.sync(&account_id()).await });
            pop.wait_until_stalled().await;
        });

    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            let engine = open(directory.path(), &server);
            let mut events = engine.subscribe();
            engine.sync(&account_id()).await.expect("poll");
            engine.sync(&account_id()).await.expect("poll");
            let mut news = Vec::new();
            while let Ok(event) = events.try_recv() {
                if let EngineEvent::NewMail { messages, .. } = event {
                    news.extend(messages.into_iter().map(|item| item.subject));
                }
            }
            news.sort();
            assert_eq!(news, ["one", "two"], "each once");
            assert_eq!(subjects(&listed(&engine, "Lists").await), ["digest"]);
            engine.shutdown().await;
        });
}

#[tokio::test]
async fn a_first_poll_that_broke_off_announces_nothing() {
    let mut setup = Setup::new(pop3());
    let pop = setup.server.pop();
    for subject in ["old one", "old two", "old three"] {
        pop.deliver(&mail(ALICE, subject));
    }
    pop.break_at_retr(2);
    setup.broken_sync().await;
    assert!(setup.sync().await.is_empty(), "the rest of the first poll");
    assert_eq!(setup.listed("INBOX").await.len(), 3);
    pop.deliver(&mail(ALICE, "new"));
    assert_eq!(setup.sync().await, ["new"]);
}

#[tokio::test]
async fn mail_a_poll_deletes_on_the_server_is_still_sorted_and_announced() {
    let mut incoming = pop3();
    if let Incoming::Pop3(server) = &mut incoming {
        server.leave_on_server = false;
    }
    let mut setup = Setup::with_rules(incoming).await;
    let pop = setup.server.pop();
    pop.deliver(&mail(LIST, "digest"));
    pop.deliver(&mail(ALICE, "one"));
    assert_eq!(setup.sync().await, ["one"]);
    assert_eq!(subjects(&setup.listed("Lists").await), ["digest"]);
    assert!(setup.sync().await.is_empty(), "announced once");
}

#[tokio::test]
async fn old_mail_hermod_moves_into_the_inbox_is_neither_sorted_nor_announced() {
    let mut setup = Setup::with_rules(imap()).await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs();
    let week_ago = i64::try_from(now).expect("seconds fit") - 7 * 24 * 60 * 60;
    setup
        .server
        .deliver_received("Lists", &mail(ALICE, "old receipt"), Some(week_ago));
    assert!(setup.sync().await.is_empty(), "not in the INBOX");
    let old = setup
        .engine
        .messages_named(&account_id(), "Lists", 0, 100)
        .await
        .expect("list")
        .into_iter()
        .find(|message| message.subject.as_deref() == Some("old receipt"))
        .map(|message| MessageId(message.id))
        .expect("stored");
    let inbox = setup.folder("INBOX").await;
    setup.engine.move_message(old, inbox).await.expect("move");

    // The server tells the new UID (UIDPLUS): the row moves into the INBOX above the UIDNEXT
    // the last sync recorded, but it arrived long ago.
    assert!(setup.sync().await.is_empty(), "the sync that moves it");
    assert!(setup.sync().await.is_empty(), "the sync after the move");
    assert_eq!(setup.server.uids("INBOX").len(), 1, "moved on the server");
    assert_eq!(
        setup.listed("INBOX").await,
        [("old receipt".to_owned(), false)],
        "the rules did not mark it read"
    );
}
