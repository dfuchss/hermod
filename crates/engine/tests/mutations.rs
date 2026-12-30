//! Local changes and sending against the fake server: applied to the store at once, queued
//! while offline and replayed on the server when the account is reachable again.

use hermod_engine::fake::{
    CONDSTORE, CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer, PLAIN, PLAIN_UIDPLUS, QRESYNC,
};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineEvent, EngineSettings, Error,
    FailedDraft, ImapServer, Incoming, MailboxId, MessageId, SendOptions, Sender, SmtpServer,
};
use hermod_imap::{SpecialUse, Uid};
use hermod_mime::{Draft, Mailbox};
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

/// A synced engine on a server with `capabilities`, INBOX holding `subjects` and the extra
/// `mailboxes`.
struct Setup {
    _directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

/// Send options for a reply or forward of `original`.
fn replying(original: (MessageId, hermod_mime::ReplyKind)) -> SendOptions {
    SendOptions {
        original: Some(original),
        ..SendOptions::default()
    }
}

impl Setup {
    async fn new(
        capabilities: &[&str],
        subjects: &[&str],
        mailboxes: &[(&str, Option<SpecialUse>)],
    ) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(capabilities);
        for (name, special_use) in mailboxes {
            match special_use {
                Some(special_use) => server.add_special_mailbox(name, *special_use),
                None => server.add_mailbox(name),
            }
        }
        for subject in subjects {
            server.deliver("INBOX", &mail(subject));
        }
        let engine = Engine::open(
            directory.path(),
            vec![account()],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("open engine");
        engine.sync(&account_id()).await.expect("first sync");
        Self {
            _directory: directory,
            server,
            engine,
        }
    }

    /// The stored id of the INBOX message with `subject`.
    async fn message(&self, mailbox: &str, subject: &str) -> Option<MessageId> {
        self.engine
            .messages_named(&account_id(), mailbox, 0, 100)
            .await
            .expect("list messages")
            .into_iter()
            .find(|message| message.subject.as_deref() == Some(subject))
            .map(|message| MessageId(message.id))
    }

    /// The stored id of the mailbox `name`.
    async fn mailbox(&self, name: &str) -> MailboxId {
        self.engine
            .mailbox_named(&account_id(), name)
            .await
            .expect("mailbox")
    }

    async fn inbox_message(&self, subject: &str) -> MessageId {
        self.message("INBOX", subject)
            .await
            .expect("message in INBOX")
    }

    async fn local_flags(&self, message: MessageId) -> Vec<String> {
        self.engine.message(message).await.expect("message").flags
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
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the changes were not replayed");
    }

    async fn sync(&self) {
        self.engine.sync(&account_id()).await.expect("sync");
    }

    async fn sync_offline(&self) {
        assert!(self.engine.sync(&account_id()).await.is_err());
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[tokio::test]
async fn queued_flag_change_is_replayed_after_reconnect() {
    for capabilities in [QRESYNC, CONDSTORE, PLAIN] {
        let setup = Setup::new(capabilities, &["one"], &[]).await;
        let message = setup.inbox_message("one").await;
        setup.server.set_offline(true);

        setup
            .engine
            .set_flag(message, "\\Seen", true)
            .await
            .unwrap();
        setup.sync_offline().await;

        assert_eq!(setup.local_flags(message).await, ["\\Seen"]);
        assert_eq!(setup.server.flags("INBOX", Uid(1)), Some(Vec::new()));
        assert_eq!(setup.pending().await, 1);

        setup.server.set_offline(false);
        setup.sync().await;
        assert_eq!(
            setup.server.flags("INBOX", Uid(1)),
            Some(strings(&["\\Seen"]))
        );
        assert_eq!(setup.pending().await, 0);
        assert_eq!(setup.local_flags(message).await, ["\\Seen"]);
        setup.engine.shutdown().await;
    }
}

#[tokio::test]
async fn a_connection_that_died_unused_is_replaced_for_the_next_sync_and_replay() {
    let setup = Setup::new(QRESYNC, &["one"], &[]).await;
    let message = setup.inbox_message("one").await;
    // The network went away and came back while the worker connection sat unused.
    setup.server.drop_connections();
    setup.sync().await;

    setup.server.drop_connections();
    setup
        .engine
        .set_flag(message, "\\Seen", true)
        .await
        .unwrap();
    for _ in 0..200 {
        if setup.pending().await == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        setup.pending().await,
        0,
        "replayed without waiting for a sync"
    );
    assert_eq!(
        setup.server.flags("INBOX", Uid(1)),
        Some(strings(&["\\Seen"]))
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn consecutive_flag_changes_of_a_message_merge() {
    let setup = Setup::new(CONDSTORE, &["one", "two"], &[]).await;
    let one = setup.inbox_message("one").await;
    let two = setup.inbox_message("two").await;
    setup.server.set_offline(true);

    setup.engine.set_flag(one, "\\Seen", true).await.unwrap();
    setup.engine.set_flag(two, "\\Seen", true).await.unwrap();
    setup.engine.set_flag(one, "\\Flagged", true).await.unwrap();
    setup.engine.set_flag(one, "\\Seen", false).await.unwrap();
    setup.sync_offline().await;
    assert_eq!(setup.pending().await, 2);

    setup.server.set_offline(false);
    setup.sync().await;
    assert_eq!(
        setup.server.flags("INBOX", Uid(1)),
        Some(strings(&["\\Flagged"]))
    );
    assert_eq!(
        setup.server.flags("INBOX", Uid(2)),
        Some(strings(&["\\Seen"]))
    );
    // One STORE adds \Flagged and one removes \Seen on "one", one adds \Seen on "two".
    assert_eq!(setup.server.store_commands(), 3);
    assert_eq!(setup.local_flags(one).await, ["\\Flagged"]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn move_uses_uid_move_and_keeps_the_stored_copy() {
    let setup = Setup::new(
        CONDSTORE_MOVE_UIDPLUS,
        &["one", "two"],
        &[("Archive", None)],
    )
    .await;
    let message = setup.inbox_message("one").await;
    let downloaded = setup.server.downloaded_messages();

    setup
        .engine
        .move_message(message, setup.mailbox("Archive").await)
        .await
        .unwrap();
    assert_eq!(setup.message("INBOX", "one").await, None);
    setup.sync().await;

    assert_eq!(setup.server.uids("INBOX"), [Uid(2)]);
    assert_eq!(setup.server.uids("Archive"), [Uid(1)]);
    assert_eq!(setup.message("Archive", "one").await, Some(message));
    assert_eq!(setup.server.downloaded_messages(), downloaded);
    setup.engine.shutdown().await;
}

/// The INBOX and Archive listings as subjects.
async fn listed(setup: &Setup, mailbox: &str) -> Vec<String> {
    setup
        .engine
        .messages_named(&account_id(), mailbox, 0, 100)
        .await
        .expect("list messages")
        .into_iter()
        .filter_map(|message| message.subject)
        .collect()
}

#[tokio::test]
async fn moved_message_is_listed_in_the_target_at_once() {
    for capabilities in [CONDSTORE_MOVE_UIDPLUS, PLAIN_UIDPLUS, PLAIN] {
        let setup = Setup::new(capabilities, &["one", "two"], &[("Archive", None)]).await;
        let message = setup.inbox_message("one").await;
        setup.server.set_offline(true);

        setup
            .engine
            .move_message(message, setup.mailbox("Archive").await)
            .await
            .unwrap();
        setup.sync_offline().await;
        assert_eq!(listed(&setup, "INBOX").await, ["two"]);
        assert_eq!(setup.message("Archive", "one").await, Some(message));
        let counts: Vec<u64> = setup
            .engine
            .mailboxes(&account_id())
            .await
            .unwrap()
            .iter()
            .map(|mailbox| mailbox.message_count)
            .collect();
        assert_eq!(counts, [1, 1], "{capabilities:?}");
        let shown = setup.engine.message(message).await.unwrap();
        assert_eq!(shown.mailbox, "Archive");
        // Flagged while the move is pending: the flag follows it to the target.
        setup
            .engine
            .set_flag(message, "\\Flagged", true)
            .await
            .unwrap();

        setup.server.set_offline(false);
        setup.sync().await;
        setup.sync().await;

        assert_eq!(listed(&setup, "INBOX").await, ["two"], "{capabilities:?}");
        assert_eq!(listed(&setup, "Archive").await, ["one"], "{capabilities:?}");
        assert_eq!(setup.server.uids("Archive"), [Uid(1)]);
        assert_eq!(setup.pending().await, 0);
        if capabilities != PLAIN {
            // With UIDPLUS the row moved along and the flag reached the server.
            assert_eq!(setup.message("Archive", "one").await, Some(message));
            assert_eq!(
                setup.server.flags("Archive", Uid(1)),
                Some(strings(&["\\Flagged"]))
            );
        }
        setup.engine.shutdown().await;
    }
}

#[tokio::test]
async fn flag_set_while_moving_reaches_a_target_with_higher_modseqs() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["one"], &[("Archive", None)]).await;
    // The target's modseqs run far ahead of the source's.
    for subject in ["a", "b", "c", "d", "e", "f"] {
        let uid = setup.server.deliver("Archive", &mail(subject));
        setup.server.set_flags("Archive", uid, &["\\Seen"]);
    }
    setup.sync().await;
    let message = setup.inbox_message("one").await;
    setup.server.set_offline(true);
    setup
        .engine
        .move_message(message, setup.mailbox("Archive").await)
        .await
        .unwrap();
    setup
        .engine
        .set_flag(message, "\\Flagged", true)
        .await
        .unwrap();

    setup.server.set_offline(false);
    setup.sync().await;

    assert_eq!(
        setup.server.flags("Archive", Uid(7)),
        Some(strings(&["\\Flagged"]))
    );
    assert_eq!(setup.local_flags(message).await, ["\\Flagged"]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

/// The move is replayed, but its target not synced since: the modseq recorded for the target
/// says nothing about the message, so a flag set now is not taken for a conflict.
#[tokio::test]
async fn flag_set_after_a_move_was_replayed_reaches_the_server() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["one"], &[("Archive", None)]).await;
    setup.server.deliver("Archive", &mail("a"));
    setup.sync().await;
    let message = setup.inbox_message("one").await;
    setup
        .engine
        .move_message(message, setup.mailbox("Archive").await)
        .await
        .unwrap();
    setup.replayed().await;
    assert_eq!(setup.server.uids("Archive"), [Uid(1), Uid(2)]);

    setup
        .engine
        .set_flag(message, "\\Flagged", true)
        .await
        .unwrap();
    setup.replayed().await;
    assert_eq!(
        setup.server.flags("Archive", Uid(2)),
        Some(strings(&["\\Flagged"]))
    );
    assert_eq!(setup.local_flags(message).await, ["\\Flagged"]);

    // From here on its own modseq is known: another client's change wins again.
    setup.server.set_offline(true);
    setup
        .engine
        .set_flag(message, "\\Flagged", false)
        .await
        .unwrap();
    setup.server.set_flags("Archive", Uid(2), &["\\Seen"]);
    setup.server.set_offline(false);
    setup.sync().await;
    assert_eq!(
        setup.server.flags("Archive", Uid(2)),
        Some(strings(&["\\Seen"]))
    );
    assert_eq!(setup.local_flags(message).await, ["\\Seen"]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

/// New mail is listed while the sync that brings it still downloads older batches: a flag set
/// then is replayed between two batches, before the sync recorded the mailbox's modseq.
#[tokio::test]
async fn flag_set_on_new_mail_while_its_sync_runs_reaches_the_server() {
    let setup = Setup::new(CONDSTORE, &["old"], &[]).await;
    // More than two batches of 200, the newest first.
    for number in 0..450 {
        setup
            .server
            .deliver("INBOX", &mail(&format!("new{number}")));
    }
    setup
        .server
        .set_fetch_delay(std::time::Duration::from_millis(300));
    let flag_the_newest = async {
        let message = loop {
            if let Some(message) = setup.message("INBOX", "new449").await {
                break message;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        setup
            .engine
            .set_flag(message, "\\Flagged", true)
            .await
            .unwrap();
        message
    };
    let ((), message) = tokio::join!(setup.sync(), flag_the_newest);
    setup.replayed().await;

    assert_eq!(
        setup.server.flags("INBOX", Uid(451)),
        Some(strings(&["\\Flagged"]))
    );
    assert_eq!(setup.local_flags(message).await, ["\\Flagged"]);
    setup.engine.shutdown().await;
}

/// Mail that arrives between the sync's EXAMINE and its FETCH is above the modseq the sync
/// records for the mailbox: a flag set on it afterwards is no conflict.
#[tokio::test]
async fn flag_set_on_mail_that_arrived_while_its_sync_opened_the_mailbox_reaches_the_server() {
    let setup = Setup::new(CONDSTORE, &["old"], &[]).await;
    setup.server.deliver("INBOX", &mail("new"));
    setup
        .server
        .deliver_before_next_flag_fetch("INBOX", &mail("late"));
    setup.sync().await;
    let message = setup.inbox_message("late").await;

    setup
        .engine
        .set_flag(message, "\\Flagged", true)
        .await
        .unwrap();
    setup.replayed().await;

    assert_eq!(
        setup.server.flags("INBOX", Uid(3)),
        Some(strings(&["\\Flagged"]))
    );
    assert_eq!(setup.local_flags(message).await, ["\\Flagged"]);
    setup.engine.shutdown().await;
}

/// A message moved into a folder that was never synced is stored there under the UID the
/// server gave it: if the folder is renumbered before its first sync, that UID names another
/// message, which must not get the flag nor pass for the moved one.
#[tokio::test]
async fn a_move_into_a_never_synced_folder_notices_that_it_was_renumbered() {
    for capabilities in [CONDSTORE_MOVE_UIDPLUS, PLAIN_UIDPLUS] {
        let setup = Setup::new(capabilities, &["one"], &[]).await;
        let message = setup.inbox_message("one").await;
        let folder = setup
            .engine
            .create_mailbox(&account_id(), None, "Later")
            .await
            .unwrap();
        setup.engine.move_message(message, folder).await.unwrap();
        setup.replayed().await;
        assert_eq!(setup.server.uids("Later"), [Uid(1)], "{capabilities:?}");
        assert_eq!(setup.message("Later", "one").await, Some(message));

        setup.server.deliver("Later", &mail("two"));
        setup.server.expunge("Later", Uid(1));
        setup.server.renumber("Later", 4242);
        setup
            .engine
            .set_flag(message, "\\Flagged", true)
            .await
            .unwrap();
        setup.replayed().await;
        assert_eq!(setup.server.flags("Later", Uid(1)), Some(Vec::new()));
        setup.sync().await;
        assert_eq!(listed(&setup, "Later").await, ["two"], "{capabilities:?}");
        setup.engine.shutdown().await;
    }
}

/// The running sync showed what another client did to an older message; a flag the user sets
/// then is no conflict with it.
#[tokio::test]
async fn flag_set_on_a_message_the_running_sync_updated_reaches_the_server() {
    let setup = Setup::new(CONDSTORE, &["old"], &[]).await;
    let message = setup.inbox_message("old").await;
    setup.server.set_flags("INBOX", Uid(1), &["\\Seen"]);
    // More than two batches of 200, the newest first.
    for number in 0..450 {
        setup
            .server
            .deliver("INBOX", &mail(&format!("new{number}")));
    }
    setup
        .server
        .set_fetch_delay(std::time::Duration::from_millis(300));
    let flag_the_old = async {
        while setup.local_flags(message).await != ["\\Seen"] {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        setup
            .engine
            .set_flag(message, "\\Flagged", true)
            .await
            .unwrap();
    };
    tokio::join!(setup.sync(), flag_the_old);
    setup.replayed().await;

    let mut there = setup.server.flags("INBOX", Uid(1)).expect("on the server");
    there.sort();
    assert_eq!(there, ["\\Flagged", "\\Seen"]);
    let mut here = setup.local_flags(message).await;
    here.sort();
    assert_eq!(here, ["\\Flagged", "\\Seen"]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn refused_move_lists_the_message_in_its_mailbox_again() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["one"], &[("Archive", None)]).await;
    let message = setup.inbox_message("one").await;
    setup.server.set_offline(true);
    setup
        .engine
        .move_message(message, setup.mailbox("Archive").await)
        .await
        .unwrap();
    setup.sync_offline().await;
    setup.server.delete_mailbox("Archive");

    setup.server.set_offline(false);
    setup.sync().await;

    assert_eq!(setup.message("INBOX", "one").await, Some(message));
    assert_eq!(setup.server.uids("INBOX"), [Uid(1)]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn message_deleted_while_moving_to_trash_is_deleted_for_good() {
    let trash = [("Bin", Some(SpecialUse::Trash))];
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["one"], &trash).await;
    let message = setup.inbox_message("one").await;
    setup.server.set_offline(true);
    setup.engine.delete_message(message).await.unwrap();
    assert_eq!(setup.message("Bin", "one").await, Some(message));

    setup.engine.delete_message(message).await.unwrap();
    assert_eq!(setup.message("Bin", "one").await, None);
    setup.server.set_offline(false);
    setup.sync().await;

    assert_eq!(setup.server.uids("INBOX"), []);
    assert_eq!(setup.server.uids("Bin"), []);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn move_without_move_copies_deletes_and_expunges_with_uidplus() {
    let setup = Setup::new(PLAIN_UIDPLUS, &["one"], &[("Archive", None)]).await;
    let message = setup.inbox_message("one").await;

    setup
        .engine
        .move_message(message, setup.mailbox("Archive").await)
        .await
        .unwrap();
    setup.sync().await;

    assert_eq!(setup.server.uids("INBOX"), []);
    assert_eq!(setup.server.uids("Archive"), [Uid(1)]);
    assert_eq!(setup.message("Archive", "one").await, Some(message));
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn move_by_copy_is_not_copied_again_after_a_broken_connection() {
    for capabilities in [PLAIN_UIDPLUS, PLAIN] {
        let setup = Setup::new(capabilities, &["one"], &[("Archive", None)]).await;
        let message = setup.inbox_message("one").await;
        setup.server.break_after_next_copy();

        setup
            .engine
            .move_message(message, setup.mailbox("Archive").await)
            .await
            .unwrap();
        // The replay the move started, or this sync, copies and then loses the connection.
        let _ = setup.engine.sync(&account_id()).await;
        assert_eq!(setup.server.uids("Archive"), [Uid(1)], "{capabilities:?}");
        assert_eq!(setup.pending().await, 1);

        setup.server.set_offline(false);
        setup.sync().await;
        setup.sync().await;
        assert_eq!(setup.server.uids("Archive"), [Uid(1)], "{capabilities:?}");
        assert_eq!(listed(&setup, "Archive").await, ["one"], "{capabilities:?}");
        assert_eq!(listed(&setup, "INBOX").await, Vec::<String>::new());
        assert_eq!(setup.pending().await, 0);
        setup.engine.shutdown().await;
    }
}

/// The original of a move by COPY on the server: expunged with UIDPLUS, else left `\Deleted`.
fn assert_original_deleted(setup: &Setup, capabilities: &[&str]) {
    if capabilities == PLAIN_UIDPLUS {
        assert_eq!(setup.server.uids("INBOX"), []);
    } else {
        assert_eq!(setup.server.uids("INBOX"), [Uid(1)]);
        assert_eq!(
            setup.server.flags("INBOX", Uid(1)),
            Some(strings(&["\\Deleted"]))
        );
    }
}

/// Without MOVE, the server copies but the COPY's answer is lost with the connection: the
/// retry finds the copy by its Message-ID, copies nothing, and deletes the original.
#[tokio::test]
async fn move_by_copy_whose_answer_was_lost_is_not_copied_again() {
    for capabilities in [PLAIN_UIDPLUS, PLAIN] {
        let setup = Setup::new(capabilities, &["one"], &[("Archive", None)]).await;
        let message = setup.inbox_message("one").await;
        setup.server.lose_next_copy_answer();

        setup
            .engine
            .move_message(message, setup.mailbox("Archive").await)
            .await
            .unwrap();
        // The replay the move started, or this sync, copies and then loses the connection.
        let _ = setup.engine.sync(&account_id()).await;
        assert_eq!(setup.server.uids("Archive"), [Uid(1)], "{capabilities:?}");

        setup.sync().await;
        setup.sync().await;
        assert_eq!(setup.server.uids("Archive"), [Uid(1)], "{capabilities:?}");
        assert_original_deleted(&setup, capabilities);
        assert_eq!(listed(&setup, "Archive").await, ["one"], "{capabilities:?}");
        assert_eq!(listed(&setup, "INBOX").await, Vec::<String>::new());
        assert_eq!(setup.pending().await, 0);
        setup.engine.shutdown().await;
    }
}

/// Without MOVE, the server copies but the COPY's answer is lost, and another mail with the
/// same Message-ID and INTERNALDATE but another size came into the target just before: the
/// retry takes the copy for the copy, not that mail, and copies nothing again. Taken for the
/// copy, that mail would stand for the moved message and never be listed itself.
#[tokio::test]
async fn move_by_copy_whose_answer_was_lost_takes_its_own_copy() {
    for capabilities in [PLAIN_UIDPLUS, PLAIN] {
        let setup = Setup::new(capabilities, &["one"], &[("Archive", None)]).await;
        let message = setup.inbox_message("one").await;
        let received = setup.server.received("INBOX", Uid(1));
        let other = String::from_utf8(mail("one"))
            .unwrap()
            .replace("Subject: one", "Subject: other one");
        let other = other.as_bytes();
        setup
            .server
            .deliver_before_next_copy("Archive", other, received);
        setup.server.lose_next_copy_answer();

        setup
            .engine
            .move_message(message, setup.mailbox("Archive").await)
            .await
            .unwrap();
        let _ = setup.engine.sync(&account_id()).await;

        setup.sync().await;
        setup.sync().await;
        assert_eq!(
            setup.server.uids("Archive"),
            [Uid(1), Uid(2)],
            "{capabilities:?}"
        );
        assert_eq!(setup.server.raw("Archive", Uid(2)), Some(mail("one")));
        assert_original_deleted(&setup, capabilities);
        let mut archived = listed(&setup, "Archive").await;
        archived.sort();
        assert_eq!(archived, ["one", "other one"], "{capabilities:?}");
        assert_eq!(listed(&setup, "INBOX").await, Vec::<String>::new());
        assert_eq!(setup.pending().await, 0);
        setup.engine.shutdown().await;
    }
}

/// Without MOVE, the COPY is marked sent but never reaches the server, and meanwhile another
/// mail with the same Message-ID comes into the target (another size, or the same bytes
/// received at another time): it is not the copy, so the original is not deleted for it and
/// the retry copies.
#[tokio::test]
async fn move_by_copy_does_not_take_a_later_mail_with_its_message_id_for_the_copy() {
    for capabilities in [PLAIN_UIDPLUS, PLAIN] {
        for other_size in [true, false] {
            let setup = Setup::new(capabilities, &["one"], &[("Archive", None)]).await;
            let message = setup.inbox_message("one").await;
            let received = setup.server.received("INBOX", Uid(1)).unwrap();
            setup.server.drop_next_copy_offline();

            setup
                .engine
                .move_message(message, setup.mailbox("Archive").await)
                .await
                .unwrap();
            let _ = setup.engine.sync(&account_id()).await;
            assert_eq!(setup.pending().await, 1, "{capabilities:?}");
            if other_size {
                let other = [mail("one").as_slice(), b"and more\r\n"].concat();
                setup
                    .server
                    .deliver_received("Archive", &other, Some(received));
            } else {
                let other = Some(received + 3600);
                setup
                    .server
                    .deliver_received("Archive", &mail("one"), other);
            }
            setup.server.set_offline(false);

            setup.sync().await;
            setup.sync().await;
            let case = format!("{capabilities:?}, other size: {other_size}");
            assert_eq!(setup.server.uids("Archive"), [Uid(1), Uid(2)], "{case}");
            assert_eq!(setup.server.raw("Archive", Uid(2)), Some(mail("one")));
            assert_eq!(setup.server.received("Archive", Uid(2)), Some(received));
            assert_original_deleted(&setup, capabilities);
            assert_eq!(listed(&setup, "Archive").await, ["one", "one"], "{case}");
            assert_eq!(listed(&setup, "INBOX").await, Vec::<String>::new());
            assert_eq!(setup.pending().await, 0);
            setup.engine.shutdown().await;
        }
    }
}

/// Without MOVE, the COPY is marked sent but never reaches the server, and the target already
/// holds a mail with the same Message-ID: that one is not the copy, so the retry copies.
#[tokio::test]
async fn move_by_copy_that_never_reached_the_server_is_sent_again() {
    for capabilities in [PLAIN_UIDPLUS, PLAIN] {
        let setup = Setup::new(capabilities, &["one"], &[("Archive", None)]).await;
        setup.server.deliver("Archive", &mail("one"));
        setup.sync().await;
        let message = setup.inbox_message("one").await;
        setup.server.drop_next_copy();

        setup
            .engine
            .move_message(message, setup.mailbox("Archive").await)
            .await
            .unwrap();
        let _ = setup.engine.sync(&account_id()).await;

        setup.sync().await;
        setup.sync().await;
        assert_eq!(
            setup.server.uids("Archive"),
            [Uid(1), Uid(2)],
            "{capabilities:?}"
        );
        assert_original_deleted(&setup, capabilities);
        assert_eq!(listed(&setup, "Archive").await, ["one", "one"]);
        assert_eq!(listed(&setup, "INBOX").await, Vec::<String>::new());
        assert_eq!(setup.pending().await, 0);
        setup.engine.shutdown().await;
    }
}

/// Without MOVE, the COPY is marked sent but never reaches the server, and the target, which
/// already holds a mail with the same Message-ID, is renumbered meanwhile: its UIDNEXT says
/// nothing then, so that mail is not taken for the copy and the retry copies.
#[tokio::test]
async fn move_by_copy_into_a_renumbered_target_is_sent_again() {
    for capabilities in [PLAIN_UIDPLUS, PLAIN] {
        let setup = Setup::new(capabilities, &["one"], &[("Archive", None)]).await;
        setup.server.deliver("Archive", &mail("one"));
        setup.sync().await;
        let message = setup.inbox_message("one").await;
        setup.server.drop_next_copy_offline();

        setup
            .engine
            .move_message(message, setup.mailbox("Archive").await)
            .await
            .unwrap();
        let _ = setup.engine.sync(&account_id()).await;
        assert_eq!(setup.pending().await, 1, "{capabilities:?}");
        setup.server.renumber("Archive", 4242);
        setup.server.set_offline(false);

        setup.sync().await;
        setup.sync().await;
        assert_eq!(
            setup.server.uids("Archive"),
            [Uid(1), Uid(2)],
            "{capabilities:?}"
        );
        assert_original_deleted(&setup, capabilities);
        assert_eq!(listed(&setup, "Archive").await, ["one", "one"]);
        assert_eq!(listed(&setup, "INBOX").await, Vec::<String>::new());
        assert_eq!(setup.pending().await, 0);
        setup.engine.shutdown().await;
    }
}

/// A move by COPY interrupted before the original is deleted: if the source's UIDVALIDITY
/// changed meanwhile, the old UID names another message, which must not be deleted.
#[tokio::test]
async fn interrupted_copy_deletes_nothing_after_the_source_renumbered() {
    let setup = Setup::new(PLAIN, &["one", "two"], &[("Archive", None)]).await;
    let message = setup.inbox_message("two").await;
    setup.server.break_after_next_copy();
    setup
        .engine
        .move_message(message, setup.mailbox("Archive").await)
        .await
        .unwrap();
    let _ = setup.engine.sync(&account_id()).await;
    assert_eq!(setup.server.uids("Archive"), [Uid(1)]);

    // "two" becomes UID 1; UID 2, the one queued, now is another message.
    setup.server.expunge("INBOX", Uid(1));
    setup.server.renumber("INBOX", 4242);
    let other = setup.server.deliver("INBOX", &mail("other"));
    assert_eq!(other, Uid(2));
    setup.server.set_offline(false);
    setup.sync().await;

    assert_eq!(setup.server.flags("INBOX", Uid(2)), Some(Vec::new()));
    assert_eq!(setup.server.uids("Archive"), [Uid(1)]);
    assert_eq!(listed(&setup, "INBOX").await, ["other", "two"]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn move_without_uidplus_expunges_nothing() {
    let setup = Setup::new(PLAIN, &["one", "theirs"], &[("Archive", None)]).await;
    // Another client's deleted message must survive.
    setup.server.set_flags("INBOX", Uid(2), &["\\Deleted"]);
    setup.sync().await;
    let message = setup.inbox_message("one").await;

    setup
        .engine
        .move_message(message, setup.mailbox("Archive").await)
        .await
        .unwrap();
    setup.sync().await;

    assert_eq!(setup.server.uids("INBOX"), [Uid(1), Uid(2)]);
    assert_eq!(
        setup.server.flags("INBOX", Uid(1)),
        Some(strings(&["\\Deleted"]))
    );
    assert_eq!(setup.server.uids("Archive"), [Uid(1)]);
    assert_eq!(setup.message("INBOX", "one").await, None);
    assert!(setup.message("Archive", "one").await.is_some());
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

/// Without UIDPLUS the moved message's new UID is unknown until the target syncs: changes
/// queued after the move are reported failed, never sent to the copy left in the source.
#[tokio::test]
async fn changes_after_a_move_without_uidplus_are_reported_not_misdirected() {
    let mailboxes = [("Archive", None), ("Other", None)];
    let setup = Setup::new(PLAIN, &["one"], &mailboxes).await;
    let message = setup.inbox_message("one").await;
    let mut events = setup.engine.subscribe();
    setup.server.set_offline(true);
    setup
        .engine
        .move_message(message, setup.mailbox("Archive").await)
        .await
        .unwrap();
    setup
        .engine
        .set_flag(message, "\\Flagged", true)
        .await
        .unwrap();
    setup
        .engine
        .move_message(message, setup.mailbox("Other").await)
        .await
        .unwrap();

    setup.server.set_offline(false);
    setup.sync().await;

    assert_eq!(
        setup.server.flags("INBOX", Uid(1)),
        Some(strings(&["\\Deleted"]))
    );
    assert_eq!(setup.server.uids("Archive"), [Uid(1)]);
    assert_eq!(setup.server.flags("Archive", Uid(1)), Some(Vec::new()));
    assert_eq!(setup.server.uids("Other"), []);
    assert!(setup.message("Archive", "one").await.is_some());
    assert_eq!(setup.pending().await, 0);
    let mut failures = 0;
    while let Ok(event) = events.try_recv() {
        failures += usize::from(matches!(event, EngineEvent::OperationFailed { .. }));
    }
    assert_eq!(failures, 2);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn delete_moves_to_trash() {
    let trash = [("Bin", Some(SpecialUse::Trash))];
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["one"], &trash).await;
    let message = setup.inbox_message("one").await;

    setup.engine.delete_message(message).await.unwrap();
    setup.sync().await;

    assert_eq!(setup.server.uids("INBOX"), []);
    assert_eq!(setup.server.uids("Bin"), [Uid(1)]);
    // Deleting it in Trash removes it for good.
    let in_trash = setup.message("Bin", "one").await.expect("in Trash");
    setup.engine.delete_message(in_trash).await.unwrap();
    setup.sync().await;
    assert_eq!(setup.server.uids("Bin"), []);
    assert_eq!(setup.message("Bin", "one").await, None);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn delete_without_trash_expunges() {
    let setup = Setup::new(PLAIN_UIDPLUS, &["one", "two"], &[]).await;
    let message = setup.inbox_message("one").await;

    setup.engine.delete_message(message).await.unwrap();
    setup.sync().await;

    assert_eq!(setup.server.uids("INBOX"), [Uid(2)]);
    assert_eq!(setup.message("INBOX", "one").await, None);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn message_expunged_on_the_server_drops_the_change() {
    let setup = Setup::new(QRESYNC, &["one", "two"], &[("Archive", None)]).await;
    let one = setup.inbox_message("one").await;
    let two = setup.inbox_message("two").await;
    setup.server.set_offline(true);
    setup.engine.set_flag(one, "\\Flagged", true).await.unwrap();
    setup
        .engine
        .move_message(two, setup.mailbox("Archive").await)
        .await
        .unwrap();
    setup.sync_offline().await;
    setup.server.expunge("INBOX", Uid(1));
    setup.server.expunge("INBOX", Uid(2));

    setup.server.set_offline(false);
    setup.sync().await;

    assert_eq!(setup.pending().await, 0);
    assert_eq!(setup.server.uids("Archive"), []);
    assert_eq!(setup.message("INBOX", "one").await, None);
    assert_eq!(setup.server.store_commands(), 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn condstore_conflict_lets_the_server_win() {
    for capabilities in [QRESYNC, CONDSTORE] {
        let setup = Setup::new(capabilities, &["one"], &[]).await;
        let message = setup.inbox_message("one").await;
        setup.server.set_offline(true);
        setup
            .engine
            .set_flag(message, "\\Flagged", true)
            .await
            .unwrap();
        setup.sync_offline().await;
        // Another client reads the message meanwhile.
        setup.server.set_flags("INBOX", Uid(1), &["\\Seen"]);

        setup.server.set_offline(false);
        setup.sync().await;

        assert_eq!(
            setup.server.flags("INBOX", Uid(1)),
            Some(strings(&["\\Seen"]))
        );
        assert_eq!(setup.local_flags(message).await, ["\\Seen"]);
        assert_eq!(setup.pending().await, 0);
        setup.engine.shutdown().await;
    }
}

#[tokio::test]
async fn refused_flag_change_restores_the_server_flags() {
    for capabilities in [QRESYNC, CONDSTORE, PLAIN] {
        let setup = Setup::new(capabilities, &["one"], &[]).await;
        let message = setup.inbox_message("one").await;
        setup.server.refuse_flag_changes(true);
        let mut events = setup.engine.subscribe();

        // Offline, the change waits: the reader shows it at once.
        setup.server.set_imap_offline(true);
        setup
            .engine
            .set_flag(message, "\\Flagged", true)
            .await
            .unwrap();
        assert_eq!(setup.local_flags(message).await, ["\\Flagged"]);
        setup.server.set_imap_offline(false);
        setup.sync().await;

        assert_eq!(setup.server.flags("INBOX", Uid(1)), Some(Vec::new()));
        assert_eq!(setup.local_flags(message).await, Vec::<String>::new());
        assert_eq!(setup.pending().await, 0);
        let mut reported = false;
        while let Ok(event) = events.try_recv() {
            reported |= matches!(event, EngineEvent::OperationFailed { .. });
        }
        assert!(reported, "{capabilities:?}");
        setup.engine.shutdown().await;
    }
}

#[tokio::test]
async fn own_changes_in_a_row_do_not_conflict() {
    let setup = Setup::new(CONDSTORE, &["one"], &[]).await;
    let message = setup.inbox_message("one").await;
    setup
        .engine
        .set_flag(message, "\\Flagged", true)
        .await
        .unwrap();
    // Wait for the replay the change triggered; no sync runs in between, so the next change
    // must start from the modseq that replay recorded, not the older HIGHESTMODSEQ.
    for _ in 0..100 {
        if setup.pending().await == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(setup.pending().await, 0);
    setup
        .engine
        .set_flag(message, "\\Seen", true)
        .await
        .unwrap();
    setup.sync().await;
    assert_eq!(
        setup.server.flags("INBOX", Uid(1)),
        Some(strings(&["\\Flagged", "\\Seen"]))
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn moving_to_an_unknown_mailbox_fails_at_once() {
    let setup = Setup::new(PLAIN, &["one"], &[]).await;
    let message = setup.inbox_message("one").await;
    let result = setup.engine.move_message(message, MailboxId(9_999)).await;
    assert!(
        matches!(result, Err(Error::UnknownMailbox { .. })),
        "{result:?}"
    );
    assert!(matches!(
        setup.engine.set_flag(message, "\\Seen) X", true).await,
        Err(Error::InvalidFlag(_))
    ));
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

fn draft(subject: &str) -> Draft {
    Draft {
        to: vec![Mailbox {
            name: None,
            email: "bob@example.org".to_owned(),
        }],
        bcc: vec![Mailbox {
            name: None,
            email: "carol@example.org".to_owned(),
        }],
        subject: subject.to_owned(),
        body_markdown: "Hello *Bob*".to_owned(),
        html_alternative: true,
        ..Draft::default()
    }
}

const SENT: [(&str, Option<SpecialUse>); 1] = [("Gesendet", Some(SpecialUse::Sent))];

#[tokio::test]
async fn sent_message_is_appended_to_sent_unchanged() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &[], &SENT).await;
    let mut events = setup.engine.subscribe();

    setup
        .engine
        .send(&account_id(), draft("Hi"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;

    let sent = setup.server.sent_mail();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].envelope_from, "me@example.org");
    assert_eq!(sent[0].recipients, ["bob@example.org", "carol@example.org"]);
    assert!(
        sent[0].raw.contains("From: \"Me\" <me@example.org>")
            || sent[0].raw.contains("From: Me <me@example.org>"),
        "{}",
        sent[0].raw
    );
    assert!(!sent[0].raw.contains("carol"), "Bcc must not be written");
    let copy = setup.server.raw("Gesendet", Uid(1)).expect("copy in Sent");
    assert_eq!(copy, sent[0].raw.as_bytes());
    assert_eq!(
        setup.server.flags("Gesendet", Uid(1)),
        Some(strings(&["\\Seen"]))
    );
    assert!(setup.message("Gesendet", "Hi").await.is_some());
    assert_eq!(setup.pending().await, 0);
    let mut announced = false;
    while let Ok(event) = events.try_recv() {
        announced |= matches!(event, EngineEvent::MessageSent { .. });
    }
    assert!(announced);
    setup.engine.shutdown().await;
}

/// The Sent copy is downloaded right after it was filed, not at the next scheduled sync.
#[tokio::test]
async fn sent_mail_shows_in_sent_without_another_sync() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &[], &SENT).await;
    setup
        .engine
        .send(&account_id(), draft("Hi"), SendOptions::default())
        .await
        .unwrap();
    let mut listed = false;
    for _ in 0..100 {
        listed = setup.message("Gesendet", "Hi").await.is_some();
        if listed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(listed, "the sent mail is not in Sent");
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn offline_send_waits_in_the_outbox() {
    let setup = Setup::new(PLAIN, &[], &SENT).await;
    setup.server.set_offline(true);
    setup
        .engine
        .send(&account_id(), draft("Later"), SendOptions::default())
        .await
        .unwrap();
    setup.sync_offline().await;
    assert_eq!(setup.server.sent_mail(), []);
    assert_eq!(setup.pending().await, 1);

    setup.server.set_offline(false);
    setup.sync().await;
    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.server.uids("Gesendet"), [Uid(1)]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn mail_is_sent_while_imap_is_down_and_appended_to_sent_later() {
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &[], &SENT).await;
    setup.server.set_imap_offline(true);
    setup
        .engine
        .send(&account_id(), draft("Now"), SendOptions::default())
        .await
        .unwrap();
    setup.sync_offline().await;
    setup.sync_offline().await;

    // Sent once at once; only the APPEND to Sent waits.
    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.pending().await, 1);
    assert_eq!(setup.server.uids("Gesendet"), []);

    setup.server.set_imap_offline(false);
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.server.uids("Gesendet"), [Uid(1)]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn sent_reply_and_forward_mark_their_original() {
    for permanent_flags in [None, Some(&["\\Seen", "\\Answered", "\\*"][..])] {
        let setup = Setup::new(QRESYNC, &["question", "news"], &SENT).await;
        if let Some(flags) = permanent_flags {
            setup.server.set_permanent_flags(flags);
        }
        let question = setup.inbox_message("question").await;
        let news = setup.inbox_message("news").await;

        let reply = (question, hermod_mime::ReplyKind::Reply);
        setup
            .engine
            .send(&account_id(), draft("Re: question"), replying(reply))
            .await
            .unwrap();
        let forward = (news, hermod_mime::ReplyKind::Forward);
        setup
            .engine
            .send(&account_id(), draft("Fwd: news"), replying(forward))
            .await
            .unwrap();
        setup.sync().await;

        assert_eq!(
            setup.server.flags("INBOX", Uid(1)),
            Some(strings(&["\\Answered"]))
        );
        assert_eq!(
            setup.server.flags("INBOX", Uid(2)),
            Some(strings(&["$Forwarded"]))
        );
        assert_eq!(setup.local_flags(question).await, ["\\Answered"]);
        assert_eq!(setup.local_flags(news).await, ["$Forwarded"]);
        assert_eq!(setup.pending().await, 0);
        setup.engine.shutdown().await;
    }
}

#[tokio::test]
async fn forward_mark_is_skipped_where_keywords_are_not_kept() {
    let setup = Setup::new(CONDSTORE, &["news"], &SENT).await;
    setup
        .server
        .set_permanent_flags(&["\\Seen", "\\Answered", "\\Deleted"]);
    let news = setup.inbox_message("news").await;
    let forward = (news, hermod_mime::ReplyKind::Forward);

    setup
        .engine
        .send(&account_id(), draft("Fwd: news"), replying(forward))
        .await
        .unwrap();
    setup.sync().await;

    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.server.flags("INBOX", Uid(1)), Some(Vec::new()));
    assert_eq!(setup.server.store_commands(), 0);
    assert_eq!(setup.local_flags(news).await, Vec::<String>::new());
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn refused_message_is_kept_to_retry_edit_or_discard() {
    let setup = Setup::new(PLAIN, &["question"], &SENT).await;
    let question = setup.inbox_message("question").await;
    setup.server.reject_mail(true);
    let mut events = setup.engine.subscribe();
    let reply = (question, hermod_mime::ReplyKind::Reply);
    setup
        .engine
        .send(&account_id(), draft("Refused"), replying(reply))
        .await
        .unwrap();
    setup.sync().await;
    setup.sync().await;

    assert_eq!(setup.server.sent_mail(), []);
    assert_eq!(setup.server.uids("Gesendet"), []);
    let failed = setup.engine.failed_mail().await.unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].subject.as_deref(), Some("Refused"));
    assert_eq!(
        failed[0].recipients,
        ["bob@example.org", "carol@example.org"]
    );
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, EngineEvent::SendFailed { .. }))
    );
    // Its draft can be edited and sent again.
    let FailedDraft {
        account,
        draft: edited,
        options,
    } = setup.engine.failed_mail_draft(failed[0].id).await.unwrap();
    assert_eq!(account, account_id());
    assert_eq!(edited.subject, "Refused");
    assert_eq!(edited.bcc[0].email, "carol@example.org");
    assert_eq!(options.original, Some(reply));

    // Retried once the server takes it: sent once, the original marked.
    setup.server.reject_mail(false);
    setup.engine.retry_failed_mail(failed[0].id).await.unwrap();
    setup.sync().await;
    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.engine.failed_mail().await.unwrap(), []);
    assert_eq!(setup.server.uids("Gesendet"), [Uid(1)]);
    assert_eq!(
        setup.server.flags("INBOX", Uid(1)),
        Some(strings(&["\\Answered"]))
    );

    // Discarding drops it for good.
    setup.server.reject_mail(true);
    setup
        .engine
        .send(&account_id(), draft("Again"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    let failed = setup.engine.failed_mail().await.unwrap();
    setup
        .engine
        .discard_failed_mail(failed[0].id)
        .await
        .unwrap();
    assert_eq!(setup.engine.failed_mail().await.unwrap(), []);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

/// An account that encrypts by default sends nothing unencrypted unless the user turned
/// encryption off themselves: a compose window that lost the default cannot leak the mail.
#[tokio::test]
async fn an_account_that_encrypts_by_default_needs_an_explicit_choice_to_send_in_clear() {
    let directory = TempDir::new().expect("temp dir");
    let server = FakeServer::new(PLAIN);
    server.add_special_mailbox("Gesendet", SpecialUse::Sent);
    let mut config = account();
    config.openpgp.encrypt_by_default = true;
    let engine = Engine::open(
        directory.path(),
        vec![config],
        FakeConnector(server.clone()),
        EngineSettings::default(),
    )
    .expect("open engine");

    let refused = engine
        .send(&account_id(), draft("Clear"), SendOptions::default())
        .await;
    assert!(
        matches!(refused, Err(Error::UnencryptedNotChosen(_))),
        "{refused:?}"
    );
    engine.sync(&account_id()).await.expect("sync");
    assert_eq!(server.sent_mail(), []);

    let chosen = SendOptions {
        unencrypted_chosen: true,
        ..SendOptions::default()
    };
    engine
        .send(&account_id(), draft("Clear"), chosen)
        .await
        .expect("sent as the user chose");
    engine.sync(&account_id()).await.expect("sync");
    assert_eq!(server.sent_mail().len(), 1);
    engine.shutdown().await;
}

/// The connection breaks after the server took the message, before its 250: the mail is
/// parked for the user ("may have been sent"), never sent a second time on its own.
#[tokio::test]
async fn mail_interrupted_after_data_is_parked_not_sent_again() {
    let setup = Setup::new(PLAIN, &[], &SENT).await;
    setup.server.interrupt_next_mail();
    setup
        .engine
        .send(&account_id(), draft("Once"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    setup.sync().await;

    assert_eq!(setup.server.sent_mail().len(), 1);
    let failed = setup.engine.failed_mail().await.unwrap();
    assert_eq!(failed.len(), 1);
    assert!(
        failed[0].error.contains("may have been sent"),
        "{}",
        failed[0].error
    );
    assert_eq!(setup.server.uids("Gesendet"), []);

    // Only the user sends it again.
    setup.engine.retry_failed_mail(failed[0].id).await.unwrap();
    setup.sync().await;
    assert_eq!(setup.server.sent_mail().len(), 2);
    assert_eq!(setup.engine.failed_mail().await.unwrap(), []);
    setup.engine.shutdown().await;
}

/// An SMTP server that takes the message and then never answers does not hold the account: the
/// send ends at the engine's limit, the mail is parked ("may have been sent") and IMAP syncs on.
/// Time is paused once the server took the mail, so the limit runs out at once.
#[tokio::test]
async fn a_stalled_send_is_parked_and_does_not_stop_the_sync() {
    let setup = Setup::new(PLAIN, &[], &SENT).await;
    setup.server.stall_next_mail();
    setup.server.deliver("INBOX", &mail("Later"));
    setup
        .engine
        .send(&account_id(), draft("Stalled"), SendOptions::default())
        .await
        .unwrap();
    tokio::join!(setup.sync(), async {
        while setup.server.sent_mail().is_empty() {
            tokio::task::yield_now().await;
        }
        tokio::time::pause();
    });

    assert!(setup.message("INBOX", "Later").await.is_some(), "synced");
    let failed = setup.engine.failed_mail().await.unwrap();
    assert_eq!(failed.len(), 1);
    assert!(
        failed[0].error.contains("may have been sent"),
        "{}",
        failed[0].error
    );
    assert_eq!(setup.server.sent_mail().len(), 1, "not sent again");
    setup.engine.shutdown().await;
}

/// Sending the edit of refused mail discards the refused one: a later Retry finds nothing, so
/// the mail goes out once, as edited.
#[tokio::test]
async fn edited_refused_mail_replaces_it() {
    let setup = Setup::new(PLAIN, &[], &SENT).await;
    setup.server.reject_mail(true);
    setup
        .engine
        .send(&account_id(), draft("Refused"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    let id = setup.engine.failed_mail().await.unwrap()[0].id;
    let FailedDraft {
        account,
        draft: mut edited,
        options,
    } = setup.engine.failed_mail_draft(id).await.unwrap();
    edited.subject = "Edited".to_owned();

    setup.server.reject_mail(false);
    setup
        .engine
        .send_edited_failed_mail(id, &account, edited, options)
        .await
        .unwrap();
    assert!(setup.engine.retry_failed_mail(id).await.is_err());
    setup.sync().await;

    let sent = setup.server.sent_mail();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].raw.contains("Subject: Edited"));
    assert_eq!(setup.engine.failed_mail().await.unwrap(), []);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

/// Retry and Discard of one refused mail (two clicks, two windows): whichever comes second
/// finds it no longer refused and changes nothing.
#[tokio::test]
async fn retried_mail_cannot_be_discarded_nor_retried_after_discarding() {
    let setup = Setup::new(PLAIN, &[], &SENT).await;
    setup.server.reject_mail(true);
    setup
        .engine
        .send(&account_id(), draft("Refused"), SendOptions::default())
        .await
        .unwrap();
    setup.sync().await;
    let id = setup.engine.failed_mail().await.unwrap()[0].id;

    setup.server.set_offline(true);
    setup.engine.retry_failed_mail(id).await.unwrap();
    assert!(matches!(
        setup.engine.discard_failed_mail(id).await,
        Err(hermod_engine::Error::UnknownFailedMail(_))
    ));
    assert_eq!(setup.pending().await, 1);

    setup.server.set_offline(false);
    setup.sync().await;
    assert_eq!(setup.engine.failed_mail().await.unwrap().len(), 1);
    setup.engine.discard_failed_mail(id).await.unwrap();
    assert!(matches!(
        setup.engine.retry_failed_mail(id).await,
        Err(hermod_engine::Error::UnknownFailedMail(_))
    ));
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn invalid_address_is_refused_before_queueing() {
    let setup = Setup::new(PLAIN, &[], &SENT).await;
    let mut bad = draft("Bad");
    bad.to[0].email = "bob@exa mple".to_owned();
    let result = setup
        .engine
        .send(&account_id(), bad, SendOptions::default())
        .await;
    assert!(
        matches!(result, Err(Error::InvalidAddress(_))),
        "{result:?}"
    );
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn reply_draft_quotes_and_leaves_out_the_account_itself() {
    let setup = Setup::new(PLAIN, &["question"], &[]).await;
    let message = setup.inbox_message("question").await;
    let draft = setup
        .engine
        .reply_draft(message, hermod_mime::ReplyKind::ReplyAll)
        .await
        .unwrap();
    assert_eq!(draft.subject, "Re: question");
    assert_eq!(draft.to.len(), 1);
    assert_eq!(draft.to[0].email, "alice@example.org");
    assert_eq!(draft.in_reply_to.as_deref(), Some("question@example.org"));
    assert!(draft.body_markdown.contains("> about question"));
    setup.engine.shutdown().await;
}

/// A message window follows its message: where it is listed and its flags, and that it is
/// gone once moved to Trash, deleted for good or expunged elsewhere.
#[tokio::test]
async fn the_place_of_a_message_follows_moves_and_deletes() {
    let trash = [("Bin", Some(SpecialUse::Trash))];
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["one", "two"], &trash).await;
    let inbox = setup.mailbox("INBOX").await;
    let bin = setup.mailbox("Bin").await;
    let one = setup.inbox_message("one").await;

    let place = setup
        .engine
        .message_place(one)
        .await
        .unwrap()
        .expect("listed");
    assert_eq!((place.account, place.mailbox), (account_id(), inbox));
    assert!(!place.flags.contains(&"\\Flagged".to_owned()));
    setup.engine.set_flag(one, "\\Flagged", true).await.unwrap();
    let place = setup
        .engine
        .message_place(one)
        .await
        .unwrap()
        .expect("listed");
    assert!(place.flags.contains(&"\\Flagged".to_owned()));

    // Moved to Trash: listed there at once, before the server has it.
    setup.engine.delete_message(one).await.unwrap();
    let place = setup
        .engine
        .message_place(one)
        .await
        .unwrap()
        .expect("in Trash");
    assert_eq!(place.mailbox, bin);
    setup.sync().await;
    let in_trash = setup.message("Bin", "one").await.expect("in Trash");
    setup.engine.delete_message(in_trash).await.unwrap();
    assert_eq!(setup.engine.message_place(in_trash).await.unwrap(), None);

    // Expunged by another client: gone after the next sync.
    let two = setup.inbox_message("two").await;
    setup.server.expunge("INBOX", Uid(2));
    setup.sync().await;
    assert_eq!(setup.engine.message_place(two).await.unwrap(), None);
    setup.engine.shutdown().await;
}

/// A message in Drafts opens for writing: with the saved draft that owns its copy, or to be
/// taken over; mail elsewhere is read.
#[tokio::test]
async fn a_message_in_drafts_is_known_as_a_draft() {
    let drafts = [("Drafts", Some(SpecialUse::Drafts))];
    let setup = Setup::new(CONDSTORE_MOVE_UIDPLUS, &["one"], &drafts).await;
    setup.server.deliver(
        "Drafts",
        b"From: me@example.org\r\nSubject: Elsewhere\r\nMessage-ID: <elsewhere@example.org>\r\n\r\nx\r\n",
    );
    setup.sync().await;
    let inbox = setup.inbox_message("one").await;
    assert_eq!(setup.engine.draft_of_message(inbox).await.unwrap(), None);
    let copy = setup.message("Drafts", "Elsewhere").await.expect("copy");
    assert_eq!(
        setup.engine.draft_of_message(copy).await.unwrap(),
        Some(None)
    );
    let owner = setup.engine.adopt_draft(copy).await.unwrap();
    assert_eq!(
        setup.engine.draft_of_message(copy).await.unwrap(),
        Some(Some(owner))
    );
    setup.engine.shutdown().await;
}

/// Marking a folder read reaches every unread message, also those no list loaded: at once
/// here, queued while offline and replayed with one STORE.
#[tokio::test]
async fn marking_a_folder_read_is_queued_and_replayed_with_one_store() {
    for capabilities in [CONDSTORE_MOVE_UIDPLUS, PLAIN] {
        let setup = Setup::new(capabilities, &["one", "two", "three"], &[]).await;
        let inbox = setup.mailbox("INBOX").await;
        let two = setup.inbox_message("two").await;
        setup.engine.set_flag(two, "\\Seen", true).await.unwrap();
        setup.sync().await;
        setup.server.set_offline(true);

        assert_eq!(setup.engine.mark_mailbox_read(inbox).await.unwrap(), 2);
        setup.sync_offline().await;
        for subject in ["one", "two", "three"] {
            let message = setup.inbox_message(subject).await;
            assert_eq!(setup.local_flags(message).await, ["\\Seen"], "{subject}");
        }
        assert_eq!(setup.server.flags("INBOX", Uid(1)), Some(Vec::new()));
        assert!(setup.pending().await > 0, "queued");

        let stores = setup.server.store_commands();
        setup.server.set_offline(false);
        setup.sync().await;
        assert_eq!(setup.server.store_commands() - stores, 1, "one STORE");
        for uid in 1..=3 {
            assert_eq!(
                setup.server.flags("INBOX", Uid(uid)),
                Some(strings(&["\\Seen"])),
                "{uid}"
            );
        }
        assert_eq!(setup.pending().await, 0);
        // Nothing unread: nothing to do.
        assert_eq!(setup.engine.mark_mailbox_read(inbox).await.unwrap(), 0);
        setup.engine.shutdown().await;
    }
}
