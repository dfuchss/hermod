//! Changes made in Hermod against a real Dovecot (docker-mailserver): offline changes replayed
//! once the connection is back (and the connection state reported meanwhile), undo of a held
//! batch, bulk actions on hundreds of messages, archive and junk, and folder management
//! (also renames with changes still queued, and a delete the server's new mail stops).
//! "Offline" is a [`Gate`] between the engine and the server that cuts the connections.
//!
//! `scripts/integration.sh mutations` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::{Engine, EngineEvent, EngineSettings, MailboxId, MessageId, TlsConnector};
use hermod_protocol::ConnectionState;
use hermod_testkit::accounts::{
    Passwords, account_id, engine_with, eventually, imap_account, incoming_on, mail_to, message,
    messages, subjects,
};
use hermod_testkit::gate::Gate;
use hermod_testkit::mail::{self, Bulk, MailServer, PASSWORD};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Quick reconnects and polls, so a test does not wait minutes for the engine to come back.
fn quick() -> EngineSettings {
    EngineSettings {
        poll_interval: Duration::from_secs(2),
        reconnect_delay: Duration::from_millis(500),
        max_reconnect_delay: Duration::from_secs(2),
        ..EngineSettings::default()
    }
}

/// An engine for `user` that reaches the server through a gate of its own.
struct Setup {
    _data: TempDir,
    gate: Gate,
    engine: Engine<TlsConnector>,
}

impl Setup {
    async fn new(server: &MailServer, user: &str, settings: EngineSettings) -> Self {
        let data = TempDir::new().expect("data directory");
        let gate = Gate::new(server.imaps).await;
        let account = incoming_on(imap_account(server, user), gate.port());
        let engine = engine_with(data.path(), account, Passwords::new(PASSWORD), settings);
        engine.sync(&account_id()).await.expect("first sync");
        Self {
            _data: data,
            gate,
            engine,
        }
    }

    async fn id(&self, mailbox: &str, subject: &str) -> MessageId {
        MessageId(message(&self.engine, mailbox, subject).await.id)
    }

    async fn mailbox(&self, name: &str) -> MailboxId {
        self.engine
            .mailbox_named(&account_id(), name)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"))
    }

    async fn pending(&self) -> usize {
        self.engine
            .pending_operations(&account_id())
            .await
            .expect("pending operations")
    }

    /// Syncs; the queue must be empty afterwards.
    async fn settle(&self) {
        self.engine.sync(&account_id()).await.expect("sync");
        assert_eq!(self.pending().await, 0, "changes left in the queue");
    }
}

async fn deliver(server: &MailServer, user: &str, mailbox: &str, subjects: &[&str]) {
    for subject in subjects {
        server.deliver(user, mailbox, &mail_to(user, subject)).await;
    }
}

/// How many hits `query` has everywhere; all of them must be in `mailbox`.
async fn found_in(setup: &Setup, query: &str, mailbox: &str) -> usize {
    let hits = setup.engine.search(query, 100).await.expect("search");
    let expected = setup.mailbox(mailbox).await;
    for hit in &hits {
        let shown = setup.engine.message(MessageId(hit.id)).await.expect("open");
        assert_eq!(
            setup.mailbox(&shown.mailbox).await,
            expected,
            "{query} found in {}",
            shown.mailbox
        );
    }
    hits.len()
}

/// The connection states the engine reports from now on, in order.
fn record_states(engine: &Engine<TlsConnector>) -> Arc<Mutex<Vec<ConnectionState>>> {
    let states = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&states);
    let mut events = engine.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(EngineEvent::ConnectionChanged { state, .. }) => recorded
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(state),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                _ => {}
            }
        }
    });
    states
}

fn seen(states: &Mutex<Vec<ConnectionState>>, state: ConnectionState) -> bool {
    states
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&state)
}

/// The errors of refused changes the engine reports from now on.
fn record_refusals(engine: &Engine<TlsConnector>) -> Arc<Mutex<Vec<String>>> {
    let refusals = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&refusals);
    let mut events = engine.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(EngineEvent::OperationFailed { error, .. }) => recorded
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(error),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                _ => {}
            }
        }
    });
    refusals
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn offline_changes_replay_on_reconnect_and_the_state_is_reported() {
    let server = mail::shared().await;
    deliver(server, "ada", "INBOX", &["Flag me", "Move me", "Delete me"]).await;
    server
        .doveadm("ada", &["mailbox", "create"], &["Later"])
        .await;
    let setup = Setup::new(server, "ada", quick()).await;
    setup.engine.watch(&account_id()).await.unwrap();
    let states = record_states(&setup.engine);

    setup.gate.close();
    let (flagged, moved, deleted) = (
        setup.id("INBOX", "Flag me").await,
        setup.id("INBOX", "Move me").await,
        setup.id("INBOX", "Delete me").await,
    );
    setup
        .engine
        .set_flag(flagged, "\\Flagged", true)
        .await
        .unwrap();
    let later = setup.mailbox("Later").await;
    setup.engine.move_message(moved, later).await.unwrap();
    setup.engine.delete_message(deleted).await.unwrap();
    // Shown at once, queued, and the account is reported offline.
    assert_eq!(subjects(&setup.engine, "INBOX").await, ["Flag me"]);
    assert_eq!(subjects(&setup.engine, "Later").await, ["Move me"]);
    assert_eq!(subjects(&setup.engine, "Trash").await, ["Delete me"]);
    assert_eq!(setup.pending().await, 3);
    assert!(setup.engine.sync(&account_id()).await.is_err());
    eventually("the offline state", Duration::from_secs(30), || async {
        seen(&states, ConnectionState::Offline)
    })
    .await;
    assert_eq!(server.subjects("ada", "INBOX").await.len(), 3);

    // Back online: the watched account reconnects and replays by itself.
    setup.gate.open();
    eventually("the replay", Duration::from_mins(1), || async {
        setup.pending().await == 0
    })
    .await;
    assert!(seen(&states, ConnectionState::Online));
    assert_eq!(server.subjects("ada", "INBOX").await, ["Flag me"]);
    assert!(
        server
            .flags("ada", "INBOX", "Flag me")
            .await
            .contains("\\Flagged")
    );
    assert_eq!(server.subjects("ada", "Later").await, ["Move me"]);
    assert_eq!(server.subjects("ada", "Trash").await, ["Delete me"]);
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn an_undone_batch_never_reaches_the_server() {
    let server = mail::shared().await;
    deliver(server, "bob", "INBOX", &["One", "Two", "Three", "Four"]).await;
    server
        .doveadm("bob", &["mailbox", "create"], &["Archive"])
        .await;
    let settings = EngineSettings {
        undo_window: Duration::from_secs(8),
        ..EngineSettings::default()
    };
    let setup = Setup::new(server, "bob", settings).await;
    let (one, two, three, four) = (
        setup.id("INBOX", "One").await,
        setup.id("INBOX", "Two").await,
        setup.id("INBOX", "Three").await,
        setup.id("INBOX", "Four").await,
    );
    let deleted = setup.engine.delete_messages(&[one, two]).await.unwrap();
    let archived = setup.engine.archive_messages(&[three]).await.unwrap();
    let kept = setup.engine.junk_messages(&[four]).await.unwrap();
    // A sync inside the window sends nothing that is held.
    setup.engine.sync(&account_id()).await.unwrap();
    assert_eq!(server.subjects("bob", "INBOX").await.len(), 4);
    setup.engine.undo(deleted).await.unwrap();
    setup.engine.undo(archived).await.unwrap();
    assert_eq!(
        subjects(&setup.engine, "INBOX").await,
        ["One", "Three", "Two"]
    );

    tokio::time::sleep(Duration::from_secs(9)).await;
    assert!(setup.engine.undo(kept).await.is_err(), "too late");
    setup.settle().await;
    assert_eq!(
        server.subjects("bob", "INBOX").await,
        ["One", "Three", "Two"]
    );
    assert_eq!(server.subjects("bob", "Trash").await, [""; 0]);
    assert_eq!(server.subjects("bob", "Archive").await, [""; 0]);
    assert_eq!(server.subjects("bob", "Junk").await, ["Four"]);
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn bulk_actions_on_hundreds_of_messages_reach_the_server() {
    const COUNT: usize = 600;
    let server = mail::shared().await;
    let bulk = Bulk {
        prefix: "Many",
        count: COUNT,
        padding: 200,
    };
    server.deliver_many("carol", "INBOX", bulk).await;
    server
        .doveadm("carol", &["mailbox", "create"], &["Pile"])
        .await;
    let setup = Setup::new(server, "carol", EngineSettings::default()).await;
    let all: Vec<MessageId> = setup
        .engine
        .messages_named(&account_id(), "INBOX", 0, COUNT)
        .await
        .unwrap()
        .into_iter()
        .map(|message| MessageId(message.id))
        .collect();
    assert_eq!(all.len(), COUNT);

    let started = Instant::now();
    setup.engine.set_flags(&all, "\\Seen", true).await.unwrap();
    setup.settle().await;
    let flagged = started.elapsed();
    assert_eq!(server.count("carol", "INBOX", &["seen"]).await, COUNT);

    let started = Instant::now();
    let pile = setup.mailbox("Pile").await;
    setup.engine.move_messages(&all, pile).await.unwrap();
    setup.settle().await;
    let moved = started.elapsed();
    assert_eq!(server.count("carol", "INBOX", &["all"]).await, 0);
    assert_eq!(server.count("carol", "Pile", &["all"]).await, COUNT);
    assert_eq!(found_in(&setup, "serial599", "Pile").await, 1);

    let started = Instant::now();
    setup.engine.delete_messages(&all).await.unwrap();
    setup.settle().await;
    let deleted = started.elapsed();
    assert_eq!(server.count("carol", "Pile", &["all"]).await, 0);
    assert_eq!(server.count("carol", "Trash", &["all"]).await, COUNT);
    assert_eq!(found_in(&setup, "serial599", "Trash").await, 1);
    assert_eq!(
        setup
            .engine
            .messages_named(&account_id(), "Trash", 0, COUNT + 1)
            .await
            .unwrap()
            .len(),
        COUNT
    );
    eprintln!("{COUNT} messages: flag {flagged:?}, move {moved:?}, delete {deleted:?}");
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn archive_and_junk_move_to_the_special_folders() {
    let server = mail::shared().await;
    deliver(server, "dave", "INBOX", &["Done", "Spam", "Stays"]).await;
    // Dovecot marks Junk `\Junk`; Archive is found by its name.
    server
        .doveadm("dave", &["mailbox", "create"], &["Archive"])
        .await;
    let setup = Setup::new(server, "dave", EngineSettings::default()).await;
    let junk = setup
        .engine
        .mailboxes(&account_id())
        .await
        .unwrap()
        .into_iter()
        .find(|mailbox| mailbox.name == "Junk")
        .expect("Junk");
    assert_eq!(junk.special_use.as_deref(), Some("\\Junk"));

    let done = setup.id("INBOX", "Done").await;
    let spam = setup.id("INBOX", "Spam").await;
    setup.engine.archive_messages(&[done]).await.unwrap();
    setup.engine.junk_messages(&[spam]).await.unwrap();
    setup.settle().await;
    assert_eq!(server.subjects("dave", "INBOX").await, ["Stays"]);
    assert_eq!(server.subjects("dave", "Archive").await, ["Done"]);
    assert_eq!(server.subjects("dave", "Junk").await, ["Spam"]);
    assert_eq!(subjects(&setup.engine, "Archive").await, ["Done"]);
    assert_eq!(subjects(&setup.engine, "Junk").await, ["Spam"]);
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn folders_are_created_renamed_and_deleted_on_the_server() {
    let server = mail::shared().await;
    deliver(server, "erin", "INBOX", &["File me"]).await;
    let setup = Setup::new(server, "erin", EngineSettings::default()).await;
    let engine = &setup.engine;
    let projects = engine
        .create_mailbox(&account_id(), None, "Projects")
        .await
        .unwrap();
    let year = engine
        .create_mailbox(&account_id(), Some(projects), "2027")
        .await
        .unwrap();
    setup.settle().await;
    let listed = server.mailboxes("erin").await;
    assert!(listed.contains(&"Projects.2027".to_owned()), "{listed:?}");

    engine.rename_mailbox(projects, None, "Work").await.unwrap();
    let filed = setup.id("INBOX", "File me").await;
    engine.move_message(filed, projects).await.unwrap();
    setup.settle().await;
    let listed = server.mailboxes("erin").await;
    assert!(
        listed.contains(&"Work".to_owned()) && listed.contains(&"Work.2027".to_owned()),
        "{listed:?}"
    );
    assert!(
        !listed.iter().any(|name| name.starts_with("Projects")),
        "{listed:?}"
    );
    assert_eq!(server.subjects("erin", "Work").await, ["File me"]);

    engine.delete_mailbox(year).await.unwrap();
    engine.delete_mailbox(projects).await.unwrap();
    setup.settle().await;
    let listed = server.mailboxes("erin").await;
    assert!(
        !listed.iter().any(|name| name.starts_with("Work")),
        "{listed:?}"
    );
    assert_eq!(server.subjects("erin", "Trash").await, ["File me"]);
    assert_eq!(subjects(engine, "Trash").await, ["File me"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_folder_delete_is_refused_when_new_mail_arrived_there_meanwhile() {
    let server = mail::shared().await;
    server
        .doveadm("frank", &["mailbox", "create"], &["Old"])
        .await;
    deliver(server, "frank", "Old", &["Known"]).await;
    let setup = Setup::new(server, "frank", EngineSettings::default()).await;
    let refusals = record_refusals(&setup.engine);

    setup.gate.close();
    let old = setup.mailbox("Old").await;
    setup.engine.delete_mailbox(old).await.unwrap();
    assert!(
        !setup
            .engine
            .mailboxes(&account_id())
            .await
            .unwrap()
            .iter()
            .any(|mailbox| mailbox.name == "Old"),
        "hidden at once"
    );
    // Another client files new mail there before the delete reaches the server.
    deliver(server, "frank", "Old", &["Arrived meanwhile"]).await;
    setup.gate.open();
    setup.settle().await;

    let refused = refusals
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert!(
        refused
            .iter()
            .any(|error| error.contains("received new mail")),
        "{refused:?}"
    );
    assert!(server.mailboxes("frank").await.contains(&"Old".to_owned()));
    // The known message moved out and back: nothing is lost on either side.
    setup.settle().await;
    assert_eq!(
        server.subjects("frank", "Old").await,
        ["Arrived meanwhile", "Known"]
    );
    assert_eq!(
        subjects(&setup.engine, "Old").await,
        ["Arrived meanwhile", "Known"]
    );
    assert_eq!(server.subjects("frank", "Trash").await, [""; 0]);
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_rename_with_changes_still_queued_takes_them_along() {
    let server = mail::shared().await;
    server
        .doveadm("grace", &["mailbox", "create"], &["Team"])
        .await;
    deliver(server, "grace", "Team", &["Plan", "Old notes"]).await;
    deliver(server, "grace", "INBOX", &["Joins the team"]).await;
    let setup = Setup::new(server, "grace", EngineSettings::default()).await;
    let team = setup.mailbox("Team").await;
    let plan = setup.id("Team", "Plan").await;
    let notes = setup.id("Team", "Old notes").await;
    let joins = setup.id("INBOX", "Joins the team").await;

    setup.gate.close();
    setup
        .engine
        .set_flag(plan, "\\Flagged", true)
        .await
        .unwrap();
    setup.engine.move_message(joins, team).await.unwrap();
    setup
        .engine
        .rename_mailbox(team, None, "Crew")
        .await
        .unwrap();
    setup.engine.delete_message(notes).await.unwrap();
    setup.engine.set_flag(joins, "\\Seen", true).await.unwrap();
    assert_eq!(setup.mailbox("Crew").await, team, "the same folder");
    assert_eq!(
        subjects(&setup.engine, "Crew").await,
        ["Joins the team", "Plan"]
    );
    setup.gate.open();
    setup.settle().await;

    let listed = server.mailboxes("grace").await;
    assert!(listed.contains(&"Crew".to_owned()), "{listed:?}");
    assert!(!listed.contains(&"Team".to_owned()), "{listed:?}");
    assert_eq!(
        server.subjects("grace", "Crew").await,
        ["Joins the team", "Plan"]
    );
    assert!(
        server
            .flags("grace", "Crew", "Plan")
            .await
            .contains("\\Flagged")
    );
    assert!(
        server
            .flags("grace", "Crew", "Joins the team")
            .await
            .contains("\\Seen")
    );
    assert_eq!(server.subjects("grace", "Trash").await, ["Old notes"]);
    assert_eq!(server.subjects("grace", "INBOX").await, [""; 0]);
    // A second sync changes nothing here.
    setup.settle().await;
    assert_eq!(
        subjects(&setup.engine, "Crew").await,
        ["Joins the team", "Plan"]
    );
    assert_eq!(messages(&setup.engine, "INBOX").await.len(), 0);
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_queued_change_is_not_applied_to_new_mail_after_a_uidvalidity_reset() {
    let server = mail::shared().await;
    server
        .doveadm("heidi", &["mailbox", "create"], &["Box"])
        .await;
    deliver(server, "heidi", "Box", &["Old one"]).await;
    let setup = Setup::new(server, "heidi", EngineSettings::default()).await;
    let old = setup.id("Box", "Old one").await;

    setup.gate.close();
    setup.engine.set_flag(old, "\\Flagged", true).await.unwrap();
    setup.engine.set_flag(old, "\\Seen", true).await.unwrap();
    // Another client recreates the mailbox; its new first message gets the old one's UID.
    server
        .doveadm("heidi", &["mailbox", "delete"], &["-s", "Box"])
        .await;
    server
        .doveadm("heidi", &["mailbox", "create"], &["Box"])
        .await;
    deliver(server, "heidi", "Box", &["New one"]).await;
    setup.gate.open();
    setup.settle().await;

    let flags = server.flags("heidi", "Box", "New one").await;
    assert!(
        !flags.contains("\\Flagged") && !flags.contains("\\Seen"),
        "the old message's change hit the new one: {flags}"
    );
    assert_eq!(subjects(&setup.engine, "Box").await, ["New one"]);
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn mail_sent_while_imap_is_down_is_delivered_and_filed_in_sent_once() {
    let server = mail::shared().await;
    let setup = Setup::new(server, "ivan", quick()).await;
    setup.engine.watch(&account_id()).await.unwrap();
    setup.gate.close();
    let draft = hermod_mime::Draft {
        to: vec![hermod_mime::Mailbox {
            name: None,
            email: mail::address("judy"),
        }],
        subject: "While down".to_owned(),
        body_markdown: "IMAP is down, SMTP is not.\n".to_owned(),
        ..hermod_mime::Draft::default()
    };
    setup
        .engine
        .send(&account_id(), draft, hermod_engine::SendOptions::default())
        .await
        .unwrap();
    // Whether it goes out now or after the reconnect, it goes out once and is filed once.
    tokio::time::sleep(Duration::from_secs(3)).await;
    setup.gate.open();
    eventually("the outbox empties", Duration::from_mins(1), || async {
        setup.pending().await == 0
    })
    .await;
    setup.settle().await;
    eventually("delivery", Duration::from_secs(30), || async {
        server.count("judy", "INBOX", &["all"]).await == 1
    })
    .await;
    assert_eq!(server.count("ivan", "Sent", &["all"]).await, 1);
    assert_eq!(subjects(&setup.engine, "Sent").await, ["While down"]);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(server.count("judy", "INBOX", &["all"]).await, 1);
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn drafts_saved_offline_leave_one_copy_on_the_server() {
    let server = mail::shared().await;
    let setup = Setup::new(server, "ken", EngineSettings::default()).await;
    let account = account_id();
    let save = |id: Option<i64>, version: u32| {
        let draft = hermod_mime::Draft {
            subject: "Offline draft".to_owned(),
            body_markdown: format!("Version {version}.\n"),
            ..hermod_mime::Draft::default()
        };
        setup
            .engine
            .save_draft(&account, id, draft, hermod_engine::SendOptions::default())
    };
    let id = save(None, 1).await.unwrap();
    setup.settle().await;
    assert_eq!(server.count("ken", "Drafts", &["all"]).await, 1);

    setup.gate.close();
    for version in 2..=4 {
        save(Some(id), version).await.unwrap();
        assert!(setup.engine.sync(&account_id()).await.is_err());
    }
    setup.gate.open();
    setup.settle().await;
    setup.settle().await;
    assert_eq!(server.count("ken", "Drafts", &["all"]).await, 1);
    let copy = server
        .doveadm("ken", &["fetch"], &["text", "mailbox", "Drafts", "all"])
        .await;
    assert!(copy.contains("Version 4."), "{copy}");
    assert_eq!(setup.engine.drafts(&account_id()).await.unwrap().len(), 1);
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn non_ascii_folders_are_created_and_renamed_offline() {
    let server = mail::shared().await;
    deliver(server, "leo", "INBOX", &["Sorted"]).await;
    let setup = Setup::new(server, "leo", EngineSettings::default()).await;
    setup.gate.close();
    let created = setup
        .engine
        .create_mailbox(&account_id(), None, "Übersicht")
        .await
        .unwrap();
    let inner = setup
        .engine
        .create_mailbox(&account_id(), Some(created), "日本語")
        .await
        .unwrap();
    let sorted = setup.id("INBOX", "Sorted").await;
    setup.engine.move_message(sorted, inner).await.unwrap();
    setup
        .engine
        .rename_mailbox(created, None, "Prüfung & Co")
        .await
        .unwrap();
    setup.gate.open();
    setup.settle().await;
    setup.settle().await;

    let listed = server.mailboxes("leo").await;
    assert!(listed.contains(&"Prüfung & Co".to_owned()), "{listed:?}");
    assert!(
        listed.contains(&"Prüfung & Co.日本語".to_owned()),
        "{listed:?}"
    );
    assert!(
        !listed.iter().any(|name| name.starts_with("Übersicht")),
        "{listed:?}"
    );
    assert_eq!(
        server.subjects("leo", "Prüfung & Co.日本語").await,
        ["Sorted"]
    );
    let inner_name = setup
        .engine
        .mailboxes(&account_id())
        .await
        .unwrap()
        .into_iter()
        .find(|mailbox| MailboxId(mailbox.id) == inner)
        .expect("the inner folder")
        .name;
    assert_eq!(subjects(&setup.engine, &inner_name).await, ["Sorted"]);
    setup.engine.shutdown().await;
}

/// The ids `mailbox` lists here.
async fn listed_ids(setup: &Setup, mailbox: &str) -> Vec<MessageId> {
    setup
        .engine
        .messages_named(&account_id(), mailbox, 0, 100_000)
        .await
        .expect("list")
        .into_iter()
        .map(|message| MessageId(message.id))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_connection_cut_during_a_bulk_move_loses_and_doubles_nothing() {
    const COUNT: usize = 1_500;
    let server = mail::shared().await;
    let bulk = Bulk {
        prefix: "Cut",
        count: COUNT,
        padding: 500,
    };
    server.deliver_many("mia", "INBOX", bulk).await;
    server
        .doveadm("mia", &["mailbox", "create"], &["Pile"])
        .await;
    let setup = Setup::new(server, "mia", EngineSettings::default()).await;
    let (mut from, mut to) = ("INBOX", "Pile");
    for cut_after in [5, 40, 120, 300] {
        let ids = listed_ids(&setup, from).await;
        assert_eq!(ids.len(), COUNT, "{from} before the move");
        let target = setup.mailbox(to).await;
        setup.engine.move_messages(&ids, target).await.unwrap();
        tokio::time::sleep(Duration::from_millis(cut_after)).await;
        setup.gate.close();
        tokio::time::sleep(Duration::from_millis(500)).await;
        setup.gate.open();
        setup.settle().await;
        setup.settle().await;
        assert_eq!(
            server.count("mia", from, &["all"]).await,
            0,
            "cut after {cut_after} ms"
        );
        assert_eq!(
            server.count("mia", to, &["all"]).await,
            COUNT,
            "cut after {cut_after} ms"
        );
        assert_eq!(
            listed_ids(&setup, from).await.len(),
            0,
            "cut after {cut_after} ms"
        );
        assert_eq!(
            listed_ids(&setup, to).await.len(),
            COUNT,
            "cut after {cut_after} ms"
        );
        (from, to) = (to, from);
    }
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_connection_cut_while_a_draft_is_saved_leaves_one_copy() {
    let server = mail::shared().await;
    let setup = Setup::new(server, "nina", EngineSettings::default()).await;
    let account = account_id();
    let mut id = None;
    for (round, cut_after) in [0_u64, 2, 5, 10, 20, 40, 80].into_iter().enumerate() {
        let draft = hermod_mime::Draft {
            subject: "Cut draft".to_owned(),
            // Big enough that the APPEND takes a moment.
            body_markdown: format!("Round {round}.\n{}", "words ".repeat(50_000)),
            ..hermod_mime::Draft::default()
        };
        let saved = setup
            .engine
            .save_draft(&account, id, draft, hermod_engine::SendOptions::default())
            .await
            .unwrap();
        id = Some(saved);
        tokio::time::sleep(Duration::from_millis(cut_after)).await;
        setup.gate.close();
        tokio::time::sleep(Duration::from_millis(300)).await;
        setup.gate.open();
        setup.settle().await;
        setup.settle().await;
        assert_eq!(
            server.count("nina", "Drafts", &["all"]).await,
            1,
            "round {round}, cut after {cut_after} ms"
        );
    }
    assert_eq!(setup.engine.drafts(&account_id()).await.unwrap().len(), 1);
    setup.engine.shutdown().await;
}
