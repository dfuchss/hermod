//! Mail rules against the fake servers: saved in the accounts file, run on demand through the
//! op queue (one undoable action), run on new mail before it is announced, turned off when
//! their folder goes, and never run twice on a message.

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, ActionId, Config, ConnectionSecurity, Engine, EngineEvent,
    EngineSettings, Error, HeaderCondition, ImapServer, Incoming, MailRule, MailboxId, MessageId,
    PopServer, RuleAction, RuleCondition, RuleMatch, TextCondition, TextTest,
};
use hermod_imap::SpecialUse;
use std::path::PathBuf;
use std::time::Duration;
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

fn mail(from: &str, subject: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         List-Id: <{from}>\r\nMessage-ID: <{}@example.org>\r\n\r\nabout {subject}\r\n",
        subject.replace(' ', ".")
    )
    .into_bytes()
}

const LIST: &str = "Rust users <rust@lists.example.org>";
const ALICE: &str = "Alice <alice@example.org>";

fn text(test: TextTest, value: &str) -> TextCondition {
    TextCondition {
        test,
        value: value.to_owned(),
    }
}

fn subject(value: &str) -> RuleCondition {
    RuleCondition::Subject(text(TextTest::Contains, value))
}

fn from(value: &str) -> RuleCondition {
    RuleCondition::From(text(TextTest::Contains, value))
}

fn rule(name: &str, conditions: Vec<RuleCondition>, actions: Vec<RuleAction>) -> MailRule {
    MailRule {
        name: name.to_owned(),
        enabled: true,
        accounts: Some(vec!["work".to_owned()]),
        conditions,
        actions,
        ..MailRule::default()
    }
}

struct Setup {
    directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
    events: broadcast::Receiver<EngineEvent>,
}

impl Setup {
    /// An engine kept in step with an accounts file, synced once, on a server with Lists,
    /// Archive, Trash and Junk and the INBOX mail `waiting`.
    async fn new(incoming: Incoming, undo: Duration, waiting: &[(&str, &str)]) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_mailbox("Lists");
        server.add_mailbox("Archive");
        server.add_special_mailbox("Trash", SpecialUse::Trash);
        server.add_special_mailbox("Junk", SpecialUse::Junk);
        for (sender, title) in waiting {
            server.deliver("INBOX", &mail(sender, title));
        }
        let config = Config {
            accounts: vec![account(incoming)],
            ..Config::default()
        };
        let config_file = directory.path().join("accounts.toml");
        config.save(&config_file).expect("save config");
        let settings = EngineSettings {
            undo_window: undo,
            ..EngineSettings::default()
        };
        let engine = Engine::from_config_file(
            &directory.path().join("data"),
            &config_file,
            FakeConnector(server.clone()),
            settings,
        )
        .expect("open engine");
        let events = engine.subscribe();
        engine.sync(&account_id()).await.expect("first sync");
        Self {
            directory,
            server,
            engine,
            events,
        }
    }

    fn config_file(&self) -> PathBuf {
        self.directory.path().join("accounts.toml")
    }

    async fn folder(&self, name: &str) -> MailboxId {
        self.engine
            .mailbox_named(&account_id(), name)
            .await
            .expect("mailbox")
    }

    /// The subjects listed in the folder, sorted, with whether each is read and flagged.
    async fn listed(&self, name: &str) -> Vec<(String, bool, bool)> {
        let mut listed: Vec<_> = self
            .engine
            .messages_named(&account_id(), name, 0, 100)
            .await
            .expect("list")
            .into_iter()
            .map(|message| {
                let has = |flag: &str| message.flags.iter().any(|known| known == flag);
                (
                    message.subject.clone().unwrap_or_default(),
                    has("\\Seen"),
                    has("\\Flagged"),
                )
            })
            .collect();
        listed.sort();
        listed
    }

    async fn subjects(&self, name: &str) -> Vec<String> {
        self.listed(name)
            .await
            .into_iter()
            .map(|(subject, _, _)| subject)
            .collect()
    }

    async fn message(&self, folder: &str, title: &str) -> MessageId {
        self.engine
            .messages_named(&account_id(), folder, 0, 100)
            .await
            .expect("list")
            .into_iter()
            .find(|message| message.subject.as_deref() == Some(title))
            .map(|message| MessageId(message.id))
            .expect("message listed")
    }

    /// Syncs; returns the subjects announced and the rules reported turned off.
    async fn sync(&mut self) -> (Vec<String>, Vec<String>) {
        self.engine.sync(&account_id()).await.expect("sync");
        let (mut news, mut disabled) = (Vec::new(), Vec::new());
        while let Ok(event) = self.events.try_recv() {
            match event {
                EngineEvent::NewMail { messages, .. } => {
                    news.extend(messages.into_iter().map(|item| item.subject));
                }
                EngineEvent::RuleDisabled { rule, .. } => disabled.push(rule),
                EngineEvent::RulesFailed { error, .. } => panic!("rules failed: {error}"),
                _ => {}
            }
        }
        news.sort();
        (news, disabled)
    }

    /// The subjects the server has in `mailbox`.
    fn on_server(&self, mailbox: &str) -> Vec<String> {
        let mut subjects: Vec<String> = self
            .server
            .uids(mailbox)
            .into_iter()
            .filter_map(|uid| self.server.raw(mailbox, uid))
            .map(|raw| {
                let raw = String::from_utf8(raw).expect("ascii mail");
                raw.lines()
                    .find_map(|line| line.strip_prefix("Subject: "))
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        subjects.sort();
        subjects
    }

    fn server_flags(&self, mailbox: &str, title: &str) -> Vec<String> {
        self.server
            .uids(mailbox)
            .into_iter()
            .find(|uid| {
                self.server
                    .raw(mailbox, *uid)
                    .is_some_and(|raw| String::from_utf8_lossy(&raw).contains(title))
            })
            .and_then(|uid| self.server.flags(mailbox, uid))
            .unwrap_or_default()
    }
}

#[tokio::test]
async fn rules_are_saved_in_order_in_the_accounts_file() {
    let setup = Setup::new(imap(), Duration::ZERO, &[]).await;
    let lists = setup.folder("Lists").await;
    let header = RuleCondition::Header(HeaderCondition {
        name: "List-Id".to_owned(),
        test: TextTest::Wildcard,
        value: "*@lists.example.org*".to_owned(),
    });
    let saved = setup
        .engine
        .set_mail_rules(vec![
            rule(
                "Lists",
                vec![header],
                vec![RuleAction::Move { folder: lists.0 }],
            ),
            MailRule {
                mode: RuleMatch::Any,
                stop: true,
                accounts: None,
                ..rule(
                    "Big mail",
                    vec![RuleCondition::LargerThan { kilobytes: 500 }],
                    vec![RuleAction::Flag],
                )
            },
        ])
        .await
        .expect("save rules");
    assert!(saved.iter().all(|rule| !rule.id.is_empty()));
    assert_ne!(saved[0].id, saved[1].id);
    let text = std::fs::read_to_string(setup.config_file()).unwrap();
    assert!(text.contains("[[rule]]"), "{text}");
    assert!(text.find("Lists").unwrap() < text.find("Big mail").unwrap());
    assert_eq!(Config::load(&setup.config_file()).unwrap().rules, saved);
    assert_eq!(setup.engine.mail_rules().await.unwrap(), saved);
    assert_eq!(setup.engine.config().rules, saved);
}

#[tokio::test]
async fn rules_that_cannot_work_are_refused() {
    let setup = Setup::new(imap(), Duration::ZERO, &[]).await;
    let lists = setup.folder("Lists").await;
    let refused = |rule: MailRule| async {
        match setup.engine.set_mail_rules(vec![rule]).await {
            Err(Error::InvalidSettings(reason)) => reason,
            other => panic!("not refused: {other:?}"),
        }
    };
    let moving = rule(
        "Move",
        vec![from("x")],
        vec![RuleAction::Move { folder: lists.0 }],
    );
    let everywhere = refused(MailRule {
        accounts: None,
        ..moving.clone()
    })
    .await;
    assert!(everywhere.contains("folder's account"), "{everywhere}");
    let unknown = refused(MailRule {
        accounts: Some(vec!["nobody".to_owned()]),
        ..moving.clone()
    })
    .await;
    assert!(unknown.contains("nobody"), "{unknown}");
    assert!(
        refused(MailRule {
            name: "  ".to_owned(),
            ..moving.clone()
        })
        .await
        .contains("name")
    );
    assert!(
        refused(MailRule {
            conditions: Vec::new(),
            ..moving.clone()
        })
        .await
        .contains("conditions")
    );
    assert!(
        refused(rule("Empty", vec![from(" ")], vec![RuleAction::Flag]))
            .await
            .contains("text")
    );
    let gone = refused(rule(
        "Gone",
        vec![from("x")],
        vec![RuleAction::Move { folder: 9999 }],
    ))
    .await;
    assert!(gone.contains("no longer exists"), "{gone}");
    assert_eq!(setup.engine.mail_rules().await.unwrap(), []);
}

#[tokio::test]
async fn running_rules_on_a_folder_is_one_action_that_can_be_undone() {
    let setup = Setup::new(
        imap(),
        Duration::from_hours(1),
        &[(LIST, "weekly digest"), (ALICE, "hello")],
    )
    .await;
    let (inbox, lists) = (setup.folder("INBOX").await, setup.folder("Lists").await);
    setup
        .engine
        .set_mail_rules(vec![rule(
            "Lists",
            vec![from("@lists.example.org")],
            vec![RuleAction::Move { folder: lists.0 }],
        )])
        .await
        .unwrap();
    let run = setup.engine.run_rules(inbox).await.unwrap();
    assert_eq!((run.checked, run.matched), (2, 1));
    assert!(run.undoable);
    // Shown where the rule put it at once; held for the undo window.
    assert_eq!(setup.subjects("Lists").await, ["weekly digest"]);
    assert_eq!(setup.subjects("INBOX").await, ["hello"]);
    assert_eq!(
        setup
            .engine
            .pending_operations(&account_id())
            .await
            .unwrap(),
        1
    );

    setup
        .engine
        .undo(ActionId(run.action.unwrap()))
        .await
        .unwrap();
    assert_eq!(setup.subjects("INBOX").await, ["hello", "weekly digest"]);
    assert_eq!(
        setup
            .engine
            .pending_operations(&account_id())
            .await
            .unwrap(),
        0
    );
    // Undone, the rule may run on the message again.
    let again = setup.engine.run_rules(inbox).await.unwrap();
    assert_eq!(again.matched, 1);
    assert_eq!(setup.subjects("Lists").await, ["weekly digest"]);
}

#[tokio::test]
async fn every_action_reaches_the_server_through_the_queue() {
    let mut setup = Setup::new(
        imap(),
        Duration::ZERO,
        &[
            (ALICE, "report"),
            (ALICE, "old newsletter"),
            (ALICE, "cheap pills"),
        ],
    )
    .await;
    let (inbox, archive) = (setup.folder("INBOX").await, setup.folder("Archive").await);
    setup
        .engine
        .set_mail_rules(vec![
            rule(
                "Reports",
                vec![subject("report")],
                vec![
                    RuleAction::Copy { folder: archive.0 },
                    RuleAction::MarkRead,
                    RuleAction::Flag,
                ],
            ),
            rule("Old", vec![subject("newsletter")], vec![RuleAction::Delete]),
            rule("Spam", vec![subject("pills")], vec![RuleAction::Junk]),
        ])
        .await
        .unwrap();
    let run = setup.engine.run_rules(inbox).await.unwrap();
    assert_eq!(run.matched, 3);
    assert!(!run.undoable, "flag changes are not held");
    assert_eq!(
        setup.listed("INBOX").await,
        [("report".to_owned(), true, true)]
    );
    assert_eq!(setup.subjects("Trash").await, ["old newsletter"]);
    assert_eq!(setup.subjects("Junk").await, ["cheap pills"]);

    setup.sync().await;
    assert_eq!(setup.on_server("INBOX"), ["report"]);
    let flags = setup.server_flags("INBOX", "report");
    assert!(flags.iter().any(|flag| flag == "\\Seen"), "{flags:?}");
    assert!(flags.iter().any(|flag| flag == "\\Flagged"), "{flags:?}");
    assert_eq!(setup.on_server("Archive"), ["report"]);
    assert_eq!(setup.on_server("Trash"), ["old newsletter"]);
    assert_eq!(setup.on_server("Junk"), ["cheap pills"]);
    // The copy is downloaded like any mail of the folder.
    setup.sync().await;
    assert_eq!(setup.subjects("Archive").await, ["report"]);
}

/// The server copies, but its answer is lost with the connection: the retry finds the copy
/// in the folder by its Message-ID and does not copy it a second time.
#[tokio::test]
async fn a_copy_whose_answer_was_lost_is_not_copied_again() {
    let mut setup = Setup::new(imap(), Duration::ZERO, &[(ALICE, "report")]).await;
    let (inbox, archive) = (setup.folder("INBOX").await, setup.folder("Archive").await);
    setup
        .engine
        .set_mail_rules(vec![rule(
            "Reports",
            vec![subject("report")],
            vec![RuleAction::Copy { folder: archive.0 }],
        )])
        .await
        .unwrap();
    setup.server.lose_next_copy_answer();
    assert_eq!(setup.engine.run_rules(inbox).await.unwrap().matched, 1);
    // The replay the run started, or this sync, copies and then loses the connection.
    let _ = setup.engine.sync(&account_id()).await;
    assert_eq!(setup.on_server("Archive"), ["report"]);

    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.on_server("Archive"), ["report"], "one copy only");
    assert_eq!(setup.on_server("INBOX"), ["report"]);
    assert_eq!(setup.subjects("Archive").await, ["report"]);
}

/// The COPY is marked sent but never reaches the server, and the folder already holds a mail
/// with the same Message-ID: that one is not the copy, so the retry copies.
#[tokio::test]
async fn a_copy_that_never_reached_the_server_is_sent_again() {
    let mut setup = Setup::new(imap(), Duration::ZERO, &[(ALICE, "report")]).await;
    setup.server.deliver("Archive", &mail(ALICE, "report"));
    let (inbox, archive) = (setup.folder("INBOX").await, setup.folder("Archive").await);
    setup
        .engine
        .set_mail_rules(vec![rule(
            "Reports",
            vec![subject("report")],
            vec![RuleAction::Copy { folder: archive.0 }],
        )])
        .await
        .unwrap();
    setup.server.drop_next_copy();
    assert_eq!(setup.engine.run_rules(inbox).await.unwrap().matched, 1);
    let _ = setup.engine.sync(&account_id()).await;
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.on_server("Archive"), ["report", "report"]);
    assert_eq!(setup.on_server("INBOX"), ["report"]);
}

#[tokio::test]
async fn rules_run_in_order_and_stop_or_a_move_ends_the_run() {
    let setup = Setup::new(
        imap(),
        Duration::ZERO,
        &[(ALICE, "stop here"), (ALICE, "move me"), (ALICE, "go on")],
    )
    .await;
    let (inbox, lists) = (setup.folder("INBOX").await, setup.folder("Lists").await);
    setup
        .engine
        .set_mail_rules(vec![
            MailRule {
                stop: true,
                ..rule("Stop", vec![subject("stop")], vec![RuleAction::Flag])
            },
            rule(
                "Move",
                vec![subject("move")],
                vec![RuleAction::Move { folder: lists.0 }],
            ),
            MailRule {
                mode: RuleMatch::All,
                ..rule(
                    "Read Alice",
                    vec![from("alice"), RuleCondition::SmallerThan { kilobytes: 64 }],
                    vec![RuleAction::MarkRead],
                )
            },
        ])
        .await
        .unwrap();
    setup.engine.run_rules(inbox).await.unwrap();
    assert_eq!(
        setup.listed("INBOX").await,
        [
            ("go on".to_owned(), true, false),
            ("stop here".to_owned(), false, true),
        ]
    );
    assert_eq!(
        setup.listed("Lists").await,
        [("move me".to_owned(), false, false)]
    );
}

#[tokio::test]
async fn new_mail_is_sorted_before_it_is_announced() {
    let mut setup = Setup::new(imap(), Duration::from_hours(1), &[(LIST, "old digest")]).await;
    let lists = setup.folder("Lists").await;
    setup
        .engine
        .set_mail_rules(vec![
            rule(
                "Lists",
                vec![from("lists.example.org")],
                vec![RuleAction::Move { folder: lists.0 }],
            ),
            rule(
                "Receipts",
                vec![subject("receipt")],
                vec![RuleAction::MarkRead],
            ),
            rule("Important", vec![subject("urgent")], vec![RuleAction::Flag]),
        ])
        .await
        .unwrap();
    setup.server.deliver("INBOX", &mail(LIST, "new digest"));
    setup.server.deliver("INBOX", &mail(ALICE, "your receipt"));
    setup
        .server
        .deliver("INBOX", &mail(ALICE, "urgent question"));
    setup.server.deliver("INBOX", &mail(ALICE, "lunch"));
    let (news, _) = setup.sync().await;
    // Moved away or read by a rule: no news; flagged mail still is.
    assert_eq!(news, ["lunch", "urgent question"]);
    assert_eq!(setup.subjects("Lists").await, ["new digest"]);
    // Mail that was there before the rules is left alone.
    assert!(
        setup
            .subjects("INBOX")
            .await
            .contains(&"old digest".to_owned())
    );
    // Automatic sorting is not held: the move reaches the server with the next replay.
    setup.sync().await;
    assert_eq!(setup.on_server("Lists"), ["new digest"]);
}

#[tokio::test]
async fn pop3_mail_is_sorted_into_local_folders() {
    let mut setup = Setup::new(pop3(), Duration::ZERO, &[]).await;
    let lists = setup
        .engine
        .create_mailbox(&account_id(), None, "Lists")
        .await
        .unwrap();
    setup
        .engine
        .set_mail_rules(vec![
            rule(
                "Lists",
                vec![from("lists.example.org")],
                vec![RuleAction::Move { folder: lists.0 }],
            ),
            rule(
                "Keep",
                vec![subject("keep")],
                vec![RuleAction::Copy { folder: lists.0 }, RuleAction::MarkRead],
            ),
        ])
        .await
        .unwrap();
    let pop = setup.server.pop();
    pop.deliver(&mail(LIST, "digest"));
    pop.deliver(&mail(ALICE, "keep this"));
    pop.deliver(&mail(ALICE, "hello"));
    let (news, _) = setup.sync().await;
    assert_eq!(news, ["hello"]);
    // A copy carries the flags the rules set (as on an IMAP server, where the flag change
    // replays before the copy).
    assert_eq!(
        setup.listed("Lists").await,
        [
            ("digest".to_owned(), false, false),
            ("keep this".to_owned(), true, false),
        ]
    );
    assert_eq!(
        setup.listed("INBOX").await,
        [
            ("hello".to_owned(), false, false),
            ("keep this".to_owned(), true, false),
        ]
    );
}

#[tokio::test]
async fn a_rule_whose_folder_was_deleted_is_turned_off_with_a_warning() {
    let mut setup = Setup::new(imap(), Duration::ZERO, &[]).await;
    let lists = setup.folder("Lists").await;
    setup
        .engine
        .set_mail_rules(vec![rule(
            "Lists",
            vec![from("lists.example.org")],
            vec![RuleAction::Move { folder: lists.0 }],
        )])
        .await
        .unwrap();
    setup.server.delete_mailbox("Lists");
    setup.server.deliver("INBOX", &mail(LIST, "digest"));
    let (news, disabled) = setup.sync().await;
    assert_eq!(disabled, ["Lists"]);
    assert_eq!(news, ["digest"], "the mail stays and is announced");
    assert_eq!(setup.subjects("INBOX").await, ["digest"]);
    let rules = setup.engine.mail_rules().await.unwrap();
    assert!(!rules[0].enabled);
    assert!(rules[0].problem.as_deref().unwrap().contains("deleted"));
    let saved = Config::load(&setup.config_file()).unwrap().rules;
    assert!(!saved[0].enabled, "the accounts file says so too");
    // Off with a problem, it can still be saved (moved in the list, say), and the problem
    // stays the engine's own: a text sent for another rule is dropped.
    let invented = rule("Other", vec![from("x")], vec![RuleAction::Flag]);
    let invented = MailRule {
        enabled: false,
        problem: Some("Click here".to_owned()),
        ..invented
    };
    let saved = setup
        .engine
        .set_mail_rules(vec![rules[0].clone(), invented])
        .await
        .unwrap();
    assert_eq!(saved[0].problem, rules[0].problem);
    assert_eq!(saved[1].problem, None);
}

#[tokio::test]
async fn a_rule_never_runs_twice_on_a_message() {
    let mut setup = Setup::new(
        imap(),
        Duration::ZERO,
        &[(LIST, "digest"), (ALICE, "report")],
    )
    .await;
    let (inbox, archive, lists) = (
        setup.folder("INBOX").await,
        setup.folder("Archive").await,
        setup.folder("Lists").await,
    );
    setup
        .engine
        .set_mail_rules(vec![
            rule(
                "Copy reports",
                vec![subject("report")],
                vec![RuleAction::Copy { folder: archive.0 }],
            ),
            rule(
                "Lists",
                vec![from("lists.example.org")],
                vec![RuleAction::Move { folder: lists.0 }],
            ),
        ])
        .await
        .unwrap();
    assert_eq!(setup.engine.run_rules(inbox).await.unwrap().matched, 2);
    assert_eq!(setup.engine.run_rules(inbox).await.unwrap().matched, 0);
    setup.sync().await;
    assert_eq!(setup.on_server("Archive"), ["report"], "one copy only");

    // The user takes the digest back into the INBOX: the rule leaves it there.
    let digest = setup.message("Lists", "digest").await;
    setup.engine.move_messages(&[digest], inbox).await.unwrap();
    setup.sync().await;
    assert_eq!(setup.engine.run_rules(inbox).await.unwrap().matched, 0);
    assert!(setup.subjects("INBOX").await.contains(&"digest".to_owned()));
}
