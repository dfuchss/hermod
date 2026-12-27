//! The op queue, outbox and drafts against the fake server: bulk changes in one command, the
//! undo window, rename-safe mailbox references, crash durability and draft coalescing.

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer, PLAIN_UIDPLUS};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, Error, ImapServer,
    Incoming, MessageId, SendOptions, Sender, SmtpServer, UndoneSend,
};
use hermod_imap::{SpecialUse, Uid};
use hermod_mime::{Draft, Mailbox};
use std::path::Path;
use std::time::Duration;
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
        smtp: Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: "me@example.org".to_owned(),
        }),
        sender: Some(Sender {
            name: Some("Me".to_owned()),
            email: "me@example.org".to_owned(),
        }),
    }
}

fn mail(subject: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Message-ID: <{subject}@example.org>\r\n\r\nabout {subject}\r\n"
    )
    .into_bytes()
}

fn draft(subject: &str) -> Draft {
    Draft {
        to: vec![Mailbox {
            name: None,
            email: "bob@example.org".to_owned(),
        }],
        subject: subject.to_owned(),
        body_markdown: "Hello".to_owned(),
        ..Draft::default()
    }
}

fn open(directory: &Path, server: &FakeServer, settings: EngineSettings) -> Engine<FakeConnector> {
    Engine::open(
        directory,
        vec![account()],
        FakeConnector(server.clone()),
        settings,
    )
    .expect("open engine")
}

struct Setup {
    directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new(capabilities: &[&str], subjects: &[&str], undo_window: Duration) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(capabilities);
        server.add_mailbox("Archive");
        server.add_special_mailbox("Sent", SpecialUse::Sent);
        server.add_special_mailbox("Drafts", SpecialUse::Drafts);
        for subject in subjects {
            server.deliver("INBOX", &mail(subject));
        }
        let settings = EngineSettings {
            undo_window,
            ..EngineSettings::default()
        };
        let engine = open(directory.path(), &server, settings);
        engine.sync(&account_id()).await.expect("first sync");
        Self {
            directory,
            server,
            engine,
        }
    }

    async fn listed(&self, mailbox: &str) -> Vec<String> {
        let mut subjects: Vec<String> = self
            .engine
            .messages_named(&account_id(), mailbox, 0, 100)
            .await
            .expect("list messages")
            .into_iter()
            .filter_map(|message| message.subject)
            .collect();
        subjects.sort();
        subjects
    }

    async fn inbox(&self) -> Vec<MessageId> {
        self.engine
            .messages_named(&account_id(), "INBOX", 0, 100)
            .await
            .expect("list messages")
            .into_iter()
            .map(|message| MessageId(message.id))
            .collect()
    }

    async fn pending(&self) -> usize {
        self.engine
            .pending_operations(&account_id())
            .await
            .expect("pending operations")
    }

    /// Waits until the replay a change triggered is done, without a sync.
    async fn replayed(&self) {
        for _ in 0..200 {
            if self.pending().await == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the changes were not replayed");
    }

    async fn sync(&self) {
        self.engine.sync(&account_id()).await.expect("sync");
    }

    fn server_subjects(&self, mailbox: &str) -> Vec<String> {
        let mut subjects: Vec<String> = self
            .server
            .uids(mailbox)
            .into_iter()
            .filter_map(|uid| self.server.raw(mailbox, uid))
            .map(|raw| {
                let text = String::from_utf8_lossy(&raw).into_owned();
                text.lines()
                    .find_map(|line| line.strip_prefix("Subject: ").map(str::to_owned))
                    .unwrap_or_default()
            })
            .collect();
        subjects.sort();
        subjects
    }
}

#[tokio::test]
async fn a_bulk_move_is_one_command_and_a_bulk_flag_change_one_store() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["a", "b", "c"], Duration::ZERO).await;
    let messages = setup.inbox().await;
    setup.server.set_offline(true);
    setup
        .engine
        .set_flags(&messages, "\\Flagged", true)
        .await
        .unwrap();
    let archive = setup
        .engine
        .mailbox_named(&account_id(), "Archive")
        .await
        .unwrap();
    setup
        .engine
        .move_messages(&messages, archive)
        .await
        .unwrap();
    let (stores, transfers) = (
        setup.server.store_commands(),
        setup.server.transfer_commands(),
    );

    setup.server.set_offline(false);
    setup.sync().await;

    assert_eq!(setup.server.store_commands() - stores, 1);
    assert_eq!(setup.server.transfer_commands() - transfers, 1);
    assert_eq!(setup.server.uids("INBOX"), []);
    assert_eq!(setup.server_subjects("Archive"), ["a", "b", "c"]);
    for uid in setup.server.uids("Archive") {
        assert_eq!(
            setup.server.flags("Archive", uid),
            Some(vec!["\\Flagged".to_owned()])
        );
    }
    assert_eq!(setup.listed("Archive").await, ["a", "b", "c"]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn changes_replay_in_the_order_they_were_made() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["a"], Duration::ZERO).await;
    let message = setup.inbox().await[0];
    let archive = setup
        .engine
        .mailbox_named(&account_id(), "Archive")
        .await
        .unwrap();
    setup.server.set_offline(true);
    // Flagged in INBOX, moved, then unflagged in Archive: the server ends unflagged.
    setup
        .engine
        .set_flag(message, "\\Flagged", true)
        .await
        .unwrap();
    setup.engine.move_message(message, archive).await.unwrap();
    setup
        .engine
        .set_flag(message, "\\Flagged", false)
        .await
        .unwrap();

    setup.server.set_offline(false);
    setup.sync().await;

    assert_eq!(setup.server.uids("Archive"), [Uid(1)]);
    assert_eq!(setup.server.flags("Archive", Uid(1)), Some(Vec::new()));
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_held_move_can_be_undone_until_it_is_due() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["a", "b"], Duration::from_hours(1)).await;
    let messages = setup.inbox().await;
    let archive = setup
        .engine
        .mailbox_named(&account_id(), "Archive")
        .await
        .unwrap();

    let action = setup
        .engine
        .move_messages(&messages, archive)
        .await
        .unwrap();
    assert_eq!(setup.listed("Archive").await, ["a", "b"]);
    setup.sync().await;
    assert_eq!(setup.server.uids("Archive"), [], "held, not replayed");

    setup.engine.undo(action).await.unwrap();
    assert_eq!(setup.listed("INBOX").await, ["a", "b"]);
    assert_eq!(setup.listed("Archive").await, Vec::<String>::new());
    assert_eq!(setup.pending().await, 0);
    assert!(matches!(
        setup.engine.undo(action).await,
        Err(Error::TooLateToUndo)
    ));
    setup.sync().await;
    assert_eq!(setup.server.uids("INBOX").len(), 2);
    setup.engine.shutdown().await;
}

/// Two moves of one message wait: undoing either lists it where the other one puts it.
#[tokio::test]
async fn undoing_one_of_two_held_moves_lists_the_message_where_the_other_puts_it() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["a"], Duration::from_hours(1)).await;
    setup.server.add_mailbox("Other");
    setup.sync().await;
    let messages = setup.inbox().await;
    let mut folders = Vec::new();
    for name in ["Archive", "Other"] {
        let folder = setup.engine.mailbox_named(&account_id(), name).await;
        folders.push(folder.unwrap());
    }
    for undo_newest_first in [true, false] {
        let older = setup.engine.move_messages(&messages, folders[0]).await;
        let newer = setup.engine.move_messages(&messages, folders[1]).await;
        let (older, newer) = (older.unwrap(), newer.unwrap());
        assert_eq!(setup.listed("Other").await, ["a"]);
        let (first, second, listed_in, not_in) = if undo_newest_first {
            (newer, older, "Archive", "Other")
        } else {
            (older, newer, "Other", "Archive")
        };

        setup.engine.undo(first).await.unwrap();
        assert_eq!(setup.listed(listed_in).await, ["a"]);
        assert_eq!(setup.listed(not_in).await, Vec::<String>::new());
        assert_eq!(setup.listed("INBOX").await, Vec::<String>::new());

        setup.engine.undo(second).await.unwrap();
        assert_eq!(setup.listed("INBOX").await, ["a"]);
        assert_eq!(setup.listed(listed_in).await, Vec::<String>::new());
        assert_eq!(setup.pending().await, 0);
    }
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_held_move_is_replayed_when_its_hold_ends() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["a"], Duration::from_millis(200)).await;
    let message = setup.inbox().await[0];
    let archive = setup
        .engine
        .mailbox_named(&account_id(), "Archive")
        .await
        .unwrap();
    setup.engine.move_message(message, archive).await.unwrap();
    // The actor wakes up when the hold ends, without a sync. The server has moved it a moment
    // before the replay records that: waited for both.
    for _ in 0..100 {
        if setup.server.uids("Archive").len() == 1 && setup.pending().await == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(setup.server.uids("Archive"), [Uid(1)]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn held_mail_is_not_sent_and_undo_send_returns_the_draft() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::from_hours(1)).await;
    let action = setup
        .engine
        .send(&account_id(), draft("held"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    assert_eq!(setup.server.sent_mail().len(), 0);
    assert_eq!(setup.pending().await, 1);

    let UndoneSend::Fields(undone) = setup.engine.undo_send(action).await.unwrap() else {
        panic!("unencrypted mail comes back as its fields");
    };
    assert_eq!(undone.draft.subject, "held");
    assert_eq!(undone.draft.to[0].email, "bob@example.org");
    assert_eq!(setup.pending().await, 0);
    assert!(matches!(
        setup.engine.undo_send(action).await,
        Err(Error::TooLateToUndo)
    ));
    setup.sync().await;
    assert_eq!(setup.server.sent_mail().len(), 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_queued_move_follows_its_destination_through_a_rename() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["a"], Duration::ZERO).await;
    let message = setup.inbox().await[0];
    let archive = setup
        .engine
        .mailbox_named(&account_id(), "Archive")
        .await
        .unwrap();
    setup.server.set_offline(true);
    setup.engine.move_message(message, archive).await.unwrap();

    // Renamed elsewhere, and the stored mailbox row learned the new name.
    setup.server.delete_mailbox("Archive");
    setup.server.add_mailbox("Old mail");
    let index = rusqlite::Connection::open(setup.directory.path().join("index.sqlite")).unwrap();
    let renamed = index
        .execute(
            "UPDATE mailboxes SET name = 'Old mail' WHERE id = ?1",
            [archive.0],
        )
        .unwrap();
    assert_eq!(renamed, 1);
    drop(index);

    setup.server.set_offline(false);
    setup.sync().await;
    assert_eq!(setup.server_subjects("Old mail"), ["a"]);
    assert_eq!(setup.server.uids("INBOX"), []);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

/// The server puts off the oldest mail (450 for its recipient): the mail behind it goes out in
/// order, and the oldest stays queued until the server takes it.
#[tokio::test]
async fn mail_the_server_puts_off_does_not_hold_up_the_mail_behind_it() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    setup.server.set_offline(true);
    setup.server.defer_mail_to(Some("bob@nowhere.example"));
    let mut stuck = draft("stuck");
    stuck.to[0].email = "bob@nowhere.example".to_owned();
    for draft in [stuck, draft("second"), draft("third")] {
        setup
            .engine
            .send(&account_id(), draft, SendOptions::default())
            .await
            .unwrap();
    }
    let sent = || -> Vec<String> {
        let subject = |raw: &str| {
            raw.lines()
                .find_map(|line| line.strip_prefix("Subject: ").map(str::to_owned))
                .unwrap_or_default()
        };
        let sent = setup.server.sent_mail();
        sent.iter().map(|mail| subject(&mail.raw)).collect()
    };

    setup.server.set_offline(false);
    setup.sync().await;
    setup.sync().await;
    assert_eq!(sent(), ["second", "third"]);
    assert_eq!(setup.pending().await, 1, "still queued");
    assert_eq!(setup.engine.failed_mail().await.unwrap().len(), 0);

    setup.server.defer_mail_to(None);
    setup.sync().await;
    setup.sync().await;
    assert_eq!(sent(), ["second", "third", "stuck"]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn queued_mail_survives_a_restart_and_is_sent_once() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    setup.server.set_offline(true);
    setup
        .engine
        .send(&account_id(), draft("durable"), SendOptions::default())
        .await
        .unwrap();
    setup.engine.shutdown().await;
    drop(setup.engine);

    setup.server.set_offline(false);
    let engine = open(
        setup.directory.path(),
        &setup.server,
        EngineSettings::default(),
    );
    engine.sync(&account_id()).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.server.uids("Sent").len(), 1);
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    engine.shutdown().await;
}

#[tokio::test]
async fn mail_sent_before_a_restart_gets_its_sent_copy_without_being_sent_again() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    // SMTP takes it; the Sent copy waits for IMAP.
    setup.server.set_imap_offline(true);
    setup
        .engine
        .send(&account_id(), draft("half way"), SendOptions::default())
        .await
        .unwrap();
    for _ in 0..100 {
        if !setup.server.sent_mail().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(setup.server.sent_mail().len(), 1);
    setup.engine.shutdown().await;
    drop(setup.engine);

    setup.server.set_imap_offline(false);
    let engine = open(
        setup.directory.path(),
        &setup.server,
        EngineSettings::default(),
    );
    engine.sync(&account_id()).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(setup.server.sent_mail().len(), 1, "not sent again");
    assert_eq!(setup.server.uids("Sent").len(), 1);
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    engine.shutdown().await;
}

#[tokio::test]
async fn mail_a_crash_left_sending_is_parked_and_not_sent_again() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    setup.server.set_offline(true);
    setup
        .engine
        .send(&account_id(), draft("in flight"), SendOptions::default())
        .await
        .unwrap();
    setup.engine.shutdown().await;
    drop(setup.engine);
    // The state a crash right after the SMTP server took the mail leaves behind.
    let index = rusqlite::Connection::open(setup.directory.path().join("index.sqlite")).unwrap();
    let claimed = index
        .execute("UPDATE outbox SET state = 'sending'", [])
        .unwrap();
    assert_eq!(claimed, 1);
    drop(index);

    setup.server.set_offline(false);
    let engine = open(
        setup.directory.path(),
        &setup.server,
        EngineSettings::default(),
    );
    engine.sync(&account_id()).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(
        setup.server.sent_mail().len(),
        0,
        "never sent again unasked"
    );
    let failed = engine.failed_mail().await.unwrap();
    assert_eq!(failed.len(), 1);
    assert!(failed[0].error.contains("may have been sent"), "{failed:?}");

    // The user decides: retried, it goes out once.
    engine.retry_failed_mail(failed[0].id).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(setup.server.sent_mail().len(), 1);
    engine.shutdown().await;
}

#[tokio::test]
async fn mail_the_server_took_is_not_sent_again_when_recording_it_fails() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    // The store fails to record the sending (a full disk, say) after the SMTP server took it.
    let index = rusqlite::Connection::open(setup.directory.path().join("index.sqlite")).unwrap();
    index
        .execute_batch(
            "CREATE TRIGGER fail_sent BEFORE UPDATE OF state ON outbox
             WHEN new.state = 'sent' BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
    setup
        .engine
        .send(&account_id(), draft("once"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    assert_eq!(setup.server.sent_mail().len(), 1);

    index.execute_batch("DROP TRIGGER fail_sent").unwrap();
    setup.sync().await;
    setup.sync().await;
    assert_eq!(
        setup.server.sent_mail().len(),
        1,
        "never sent again unasked"
    );
    let failed = setup.engine.failed_mail().await.unwrap();
    assert_eq!(failed.len(), 1, "the user sees it");
    assert!(failed[0].error.contains("may have been sent"), "{failed:?}");
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn the_draft_of_mail_stays_until_the_mail_is_sent() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::from_hours(1)).await;
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft("kept"), SendOptions::default())
        .await
        .unwrap();
    let options = SendOptions {
        draft: Some(id),
        ..SendOptions::default()
    };
    // Held, then undone: the draft is still there to go on with.
    let action = setup
        .engine
        .send(&account_id(), draft("kept"), options)
        .await
        .unwrap();
    assert_eq!(setup.engine.drafts(&account_id()).await.unwrap().len(), 1);
    let UndoneSend::Fields(undone) = setup.engine.undo_send(action).await.unwrap() else {
        panic!("unencrypted mail comes back as its fields");
    };
    assert_eq!(undone.options.draft, Some(id));
    assert_eq!(setup.engine.drafts(&account_id()).await.unwrap().len(), 1);
    setup.engine.shutdown().await;

    // Refused for good: still there, and editing the refused mail goes on with it.
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    let id = setup
        .engine
        .save_draft(
            &account_id(),
            None,
            draft("refused"),
            SendOptions::default(),
        )
        .await
        .unwrap();
    setup.server.reject_mail(true);
    let options = SendOptions {
        draft: Some(id),
        ..SendOptions::default()
    };
    setup
        .engine
        .send(&account_id(), draft("refused"), options)
        .await
        .unwrap();
    setup.sync().await;
    let failed = setup.engine.failed_mail().await.unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(setup.engine.drafts(&account_id()).await.unwrap().len(), 1);
    let edit = setup.engine.failed_mail_draft(failed[0].id).await.unwrap();
    assert_eq!(edit.options.draft, Some(id));

    // Sent at last: now it goes.
    setup.server.reject_mail(false);
    setup
        .engine
        .send_edited_failed_mail(failed[0].id, &account_id(), edit.draft, edit.options)
        .await
        .unwrap();
    setup.sync().await;
    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.engine.drafts(&account_id()).await.unwrap().len(), 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_draft_and_a_sent_copy_before_the_first_sync_reach_the_server() {
    let directory = TempDir::new().expect("temp dir");
    let server = FakeServer::new(PLAIN_UIDPLUS);
    server.add_special_mailbox("Sent", SpecialUse::Sent);
    server.add_special_mailbox("Drafts", SpecialUse::Drafts);
    let engine = open(directory.path(), &server, EngineSettings::default());
    engine
        .save_draft(&account_id(), None, draft("early"), SendOptions::default())
        .await
        .unwrap();
    engine
        .send(&account_id(), draft("sent early"), SendOptions::default())
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(
        server.uids("Drafts").len(),
        1,
        "the draft's save was not dropped"
    );
    assert_eq!(
        server.uids("Sent").len(),
        1,
        "the Sent copy was not dropped"
    );
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    engine.shutdown().await;
}

/// The Drafts folder was never synced, so its UIDVALIDITY is not stored: the older copy of a
/// draft is deleted on the server all the same.
#[tokio::test]
async fn a_draft_saved_again_before_the_first_sync_replaces_its_copy() {
    let directory = TempDir::new().expect("temp dir");
    let server = FakeServer::new(PLAIN_UIDPLUS);
    server.add_special_mailbox("Drafts", SpecialUse::Drafts);
    let engine = open(directory.path(), &server, EngineSettings::default());
    let setup = Setup {
        directory,
        server,
        engine,
    };
    let mut id = None;
    for version in ["v1", "v2"] {
        let saved = setup
            .engine
            .save_draft(&account_id(), id, draft(version), SendOptions::default())
            .await
            .unwrap();
        id = Some(saved);
        setup.replayed().await;
    }
    assert_eq!(setup.server_subjects("Drafts"), ["v2"]);
    setup.engine.shutdown().await;
}

/// Drafts is renumbered between two saves: the older copy's UID names another message then,
/// which stays.
#[tokio::test]
async fn a_draft_saved_again_after_a_renumbering_deletes_no_other_message() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    let gone = setup.server.deliver("Drafts", &mail("gone"));
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft("v1"), SendOptions::default())
        .await
        .unwrap();
    setup.replayed().await;
    assert_eq!(setup.server.uids("Drafts"), [Uid(1), Uid(2)]);
    // v1 becomes UID 1, and its old UID 2 is another client's message now.
    setup.server.deliver("Drafts", &mail("theirs"));
    setup.server.expunge("Drafts", gone);
    setup.server.renumber("Drafts", 4242);

    setup
        .engine
        .save_draft(&account_id(), Some(id), draft("v2"), SendOptions::default())
        .await
        .unwrap();
    setup.replayed().await;
    assert_eq!(setup.server_subjects("Drafts"), ["theirs", "v1", "v2"]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn draft_saves_coalesce_into_one_server_copy() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    setup.server.set_offline(true);
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft("v1"), SendOptions::default())
        .await
        .unwrap();
    for version in ["v2", "v3"] {
        let saved = setup
            .engine
            .save_draft(
                &account_id(),
                Some(id),
                draft(version),
                SendOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(saved, id);
    }
    assert_eq!(setup.pending().await, 1, "one save waits, not three");

    setup.server.set_offline(false);
    setup.sync().await;
    assert_eq!(setup.server_subjects("Drafts"), ["v3"]);

    // Saved again online: the new copy replaces the old one.
    setup
        .engine
        .save_draft(&account_id(), Some(id), draft("v4"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.server_subjects("Drafts"), ["v4"]);
    assert_eq!(setup.engine.draft(id).await.unwrap().draft.subject, "v4");

    // Sending it removes the draft, here and on the server.
    let options = SendOptions {
        draft: Some(id),
        ..SendOptions::default()
    };
    setup
        .engine
        .send(&account_id(), draft("v4"), options)
        .await
        .unwrap();
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.server_subjects("Drafts"), Vec::<String>::new());
    assert_eq!(setup.engine.drafts(&account_id()).await.unwrap().len(), 0);
    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_draft_copy_whose_append_answer_was_lost_is_not_left_behind() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft("v1"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    assert_eq!(setup.server_subjects("Drafts"), ["v1"]);

    // The server stores v2, but the connection breaks before its answer: v2 is saved again.
    setup.server.break_after_next_append();
    setup
        .engine
        .save_draft(&account_id(), Some(id), draft("v2"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.server_subjects("Drafts"), ["v2"]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn another_clients_copy_of_a_draft_survives_the_removal_of_lost_appends() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft("v1"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    // Another client edits the draft and keeps its Message-ID, as many do.
    let first = setup.server.uids("Drafts")[0];
    let ours = String::from_utf8(setup.server.raw("Drafts", first).unwrap()).unwrap();
    let theirs = ours.replace("Subject: v1", "Subject: elsewhere");
    assert_ne!(ours, theirs);
    setup.server.deliver("Drafts", theirs.as_bytes());

    setup.server.break_after_next_append();
    setup
        .engine
        .save_draft(&account_id(), Some(id), draft("v2"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.server_subjects("Drafts"), ["elsewhere", "v2"]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_sent_copy_whose_append_answer_was_lost_is_filed_once() {
    let setup = Setup::new(PLAIN_UIDPLUS, &[], Duration::ZERO).await;
    // The server files the copy, but the connection breaks before its answer.
    setup.server.break_after_next_append();
    setup
        .engine
        .send(&account_id(), draft("once"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.server_subjects("Sent"), ["once"]);
    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn archive_and_junk_find_their_mailbox_by_special_use_or_by_name() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["a", "b", "c"], Duration::ZERO).await;
    // The Junk mailbox is only known by its special use; Archive (in Setup) only by its name.
    setup
        .server
        .add_special_mailbox("Bulk Mail", SpecialUse::Junk);
    setup.sync().await;
    let messages = setup.inbox().await;

    setup.engine.archive_messages(&messages[..1]).await.unwrap();
    setup.engine.junk_messages(&messages[1..2]).await.unwrap();
    assert_eq!(setup.listed("Archive").await.len(), 1);
    assert_eq!(setup.listed("Bulk Mail").await.len(), 1);
    setup.sync().await;
    assert_eq!(setup.server.uids("Archive").len(), 1);
    assert_eq!(setup.server.uids("Bulk Mail").len(), 1);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn archive_without_an_archive_mailbox_changes_nothing() {
    let directory = TempDir::new().expect("temp dir");
    let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
    server.deliver("INBOX", &mail("a"));
    let engine = open(directory.path(), &server, EngineSettings::default());
    engine.sync(&account_id()).await.unwrap();
    let message = engine
        .messages_named(&account_id(), "INBOX", 0, 10)
        .await
        .unwrap()[0]
        .id;

    let refused = engine.junk_messages(&[MessageId(message)]).await;
    assert!(
        matches!(refused, Err(Error::NoRoleMailbox { role: "Junk", .. })),
        "{refused:?}"
    );
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    engine.shutdown().await;
}

#[tokio::test]
async fn one_undo_takes_back_a_whole_bulk_archive() {
    let setup = Setup::new(
        CONDSTORE_MOVE_UIDPLUS,
        &["a", "b", "c"],
        Duration::from_hours(1),
    )
    .await;
    let messages = setup.inbox().await;

    let action = setup.engine.archive_messages(&messages).await.unwrap();
    assert_eq!(setup.listed("Archive").await, ["a", "b", "c"]);
    assert_eq!(setup.pending().await, 3);

    setup.engine.undo(action).await.unwrap();
    assert_eq!(setup.listed("INBOX").await, ["a", "b", "c"]);
    assert_eq!(setup.pending().await, 0);
    setup.sync().await;
    assert_eq!(setup.server.uids("Archive"), []);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn deleting_for_good_in_trash_is_held_and_can_be_undone() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["a"], Duration::from_hours(1)).await;
    setup.server.add_special_mailbox("Trash", SpecialUse::Trash);
    setup.sync().await;
    let message = setup.inbox().await[0];
    let trash = setup
        .engine
        .mailbox_named(&account_id(), "Trash")
        .await
        .unwrap();
    setup.engine.move_messages(&[message], trash).await.unwrap();
    // Still held in Trash: deleting there now deletes for good, which waits as well.
    let deleted = setup.engine.delete_messages(&[message]).await.unwrap();
    assert_eq!(setup.listed("Trash").await, Vec::<String>::new());

    setup.engine.undo(deleted).await.unwrap();
    assert_eq!(setup.listed("Trash").await, ["a"]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn archive_and_junk_find_localized_and_prefixed_names() {
    let directory = TempDir::new().expect("temp dir");
    let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
    server.add_mailbox("Archiv");
    server.add_mailbox("INBOX.Junk E-mail");
    server.deliver("INBOX", &mail("a"));
    server.deliver("INBOX", &mail("b"));
    let engine = open(directory.path(), &server, EngineSettings::default());
    engine.sync(&account_id()).await.unwrap();
    let messages: Vec<MessageId> = engine
        .messages_named(&account_id(), "INBOX", 0, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|message| MessageId(message.id))
        .collect();

    engine.archive_messages(&messages[..1]).await.unwrap();
    engine.junk_messages(&messages[1..]).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(server.uids("Archiv").len(), 1);
    assert_eq!(server.uids("INBOX.Junk E-mail").len(), 1);
    engine.shutdown().await;
}

/// Every message id in INBOX, up to 1000.
async fn all_in_inbox(engine: &Engine<FakeConnector>) -> Vec<MessageId> {
    engine
        .messages_named(&account_id(), "INBOX", 0, 1000)
        .await
        .expect("list INBOX")
        .into_iter()
        .map(|message| MessageId(message.id))
        .collect()
}

#[tokio::test]
async fn a_held_bulk_action_of_several_replay_groups_survives_a_restart_and_undoes_whole() {
    let subjects: Vec<String> = (0..600).map(|n| format!("m{n}")).collect();
    let subjects: Vec<&str> = subjects.iter().map(String::as_str).collect();
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &subjects, Duration::from_hours(1)).await;
    let action = setup
        .engine
        .archive_messages(&all_in_inbox(&setup.engine).await)
        .await
        .unwrap();
    setup.engine.shutdown().await;
    drop(setup.engine);

    // After a restart the batch is still held (its hold is stored), so it still undoes whole.
    let settings = EngineSettings {
        undo_window: Duration::from_hours(1),
        ..EngineSettings::default()
    };
    let engine = open(setup.directory.path(), &setup.server, settings);
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 600);
    engine.undo(action).await.unwrap();
    assert_eq!(all_in_inbox(&engine).await.len(), 600);

    // Held across a restart and due meanwhile: replayed then, in groups of at most 500.
    let short = Duration::from_millis(100);
    engine.shutdown().await;
    drop(engine);
    let settings = EngineSettings {
        undo_window: short,
        ..EngineSettings::default()
    };
    let engine = open(setup.directory.path(), &setup.server, settings);
    let held = engine
        .archive_messages(&all_in_inbox(&engine).await)
        .await
        .unwrap();
    engine.shutdown().await;
    drop(engine);
    tokio::time::sleep(short * 2).await;
    let engine = open(setup.directory.path(), &setup.server, settings);
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(setup.server.uids("Archive").len(), 600);
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    assert!(matches!(engine.undo(held).await, Err(Error::TooLateToUndo)));
    engine.shutdown().await;
}
