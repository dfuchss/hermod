//! IMAP against a real Dovecot (docker-mailserver): sync, IDLE, flags both ways, move,
//! delete, non-ASCII mailbox names, a large message, a server restart and a wrong password.
//! Tests that share the server each use their own user.
//!
//! `scripts/integration.sh imap` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::{ConnectionSecurity, EngineEvent, Incoming, MessageId};
use hermod_testkit::accounts::{
    Passwords, account_id, engine, eventually, imap_account, mail_to, message, subjects,
};
use hermod_testkit::mail::{self, MailServer, PASSWORD};
use std::time::Duration;
use tempfile::TempDir;

/// The server's flags of the message with `subject` in `mailbox`, e.g. `\Seen \Flagged`.
async fn server_flags(server: &MailServer, user: &str, mailbox: &str, subject: &str) -> String {
    let output = server
        .doveadm(
            user,
            &["fetch"],
            &["flags", "mailbox", mailbox, "subject", subject],
        )
        .await;
    output
        .lines()
        .find_map(|line| line.strip_prefix("flags:"))
        .unwrap_or_else(|| panic!("{subject:?} not in {mailbox}: {output}"))
        .trim()
        .to_owned()
}

/// The subjects the server has in `mailbox`.
async fn server_subjects(server: &MailServer, user: &str, mailbox: &str) -> Vec<String> {
    let output = server
        .doveadm(
            user,
            &["fetch"],
            &["hdr.subject", "mailbox", mailbox, "all"],
        )
        .await;
    let mut subjects: Vec<String> = output
        .lines()
        .filter_map(|line| line.strip_prefix("hdr.subject:"))
        .map(|subject| subject.trim().to_owned())
        .collect();
    subjects.sort();
    subjects
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn initial_sync_lists_mail_and_special_mailboxes_and_resync_downloads_nothing_again() {
    let server = mail::shared().await;
    for subject in ["First", "Second", "Third"] {
        server
            .deliver("ada", "INBOX", &mail_to("ada", subject))
            .await;
    }
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "ada"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();

    assert_eq!(
        subjects(&engine, "INBOX").await,
        ["First", "Second", "Third"]
    );
    let mailboxes = engine.mailboxes(&account_id()).await.unwrap();
    for (name, special) in [
        ("Sent", "\\Sent"),
        ("Trash", "\\Trash"),
        ("Drafts", "\\Drafts"),
    ] {
        let mailbox = mailboxes
            .iter()
            .find(|mailbox| mailbox.name == name)
            .unwrap_or_else(|| panic!("{name} in {mailboxes:?}"));
        assert_eq!(mailbox.special_use.as_deref(), Some(special));
    }
    let first = message(&engine, "INBOX", "First").await;
    let shown = engine.message(MessageId(first.id)).await.unwrap();
    assert!(shown.body_text.contains("All about First"), "{shown:?}");
    engine.shutdown().await;
    drop(engine);

    let reopened = self::engine(
        data.path(),
        imap_account(server, "ada"),
        Passwords::new(PASSWORD),
    );
    let mut events = reopened.subscribe();
    reopened.sync(&account_id()).await.unwrap();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::MailboxSynced {
            mailbox, counts, ..
        } = event
        {
            assert!(!counts.reset, "{mailbox} was reset: {counts:?}");
            assert_eq!(
                counts.new_messages, 0,
                "{mailbox} downloaded again: {counts:?}"
            );
        }
    }
    reopened.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn idle_brings_new_mail_without_a_sync() {
    let server = mail::shared().await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "bob"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();
    engine.watch(&account_id()).await.unwrap();
    // Let the IDLE connection start before the mail arrives.
    tokio::time::sleep(Duration::from_secs(2)).await;

    server
        .deliver("bob", "INBOX", &mail_to("bob", "Pushed"))
        .await;

    eventually("the new mail shows up", Duration::from_secs(30), || async {
        subjects(&engine, "INBOX").await == ["Pushed"]
    })
    .await;
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn flags_go_to_the_server_and_come_back_from_it() {
    let server = mail::shared().await;
    server
        .deliver("carol", "INBOX", &mail_to("carol", "Flag me"))
        .await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "carol"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();
    let id = MessageId(message(&engine, "INBOX", "Flag me").await.id);

    engine.set_flag(id, "\\Flagged", true).await.unwrap();
    engine.set_flag(id, "\\Seen", true).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    let flags = server_flags(server, "carol", "INBOX", "Flag me").await;
    assert!(
        flags.contains("\\Flagged") && flags.contains("\\Seen"),
        "{flags}"
    );

    // Another client changes them.
    server
        .doveadm(
            "carol",
            &["flags", "remove"],
            &["\\Flagged \\Seen", "mailbox", "INBOX", "all"],
        )
        .await;
    server
        .doveadm(
            "carol",
            &["flags", "add"],
            &["\\Answered", "mailbox", "INBOX", "all"],
        )
        .await;
    engine.sync(&account_id()).await.unwrap();
    let flags = message(&engine, "INBOX", "Flag me").await.flags;
    assert_eq!(flags, ["\\Answered"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn move_delete_and_expunge_reach_the_server() {
    let server = mail::shared().await;
    for subject in ["Keep", "Archive me", "Delete me", "Gone elsewhere"] {
        server
            .deliver("dave", "INBOX", &mail_to("dave", subject))
            .await;
    }
    server
        .doveadm("dave", &["mailbox", "create"], &["Archive"])
        .await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "dave"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();

    let archived = MessageId(message(&engine, "INBOX", "Archive me").await.id);
    let archive = engine
        .mailbox_named(&account_id(), "Archive")
        .await
        .unwrap();
    engine.move_message(archived, archive).await.unwrap();
    let deleted = MessageId(message(&engine, "INBOX", "Delete me").await.id);
    engine.delete_message(deleted).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    assert_eq!(
        server_subjects(server, "dave", "Archive").await,
        ["Archive me"]
    );
    assert_eq!(
        server_subjects(server, "dave", "Trash").await,
        ["Delete me"]
    );

    // Deleting it in Trash deletes it for good.
    let trashed = MessageId(message(&engine, "Trash", "Delete me").await.id);
    engine.delete_message(trashed).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(server_subjects(server, "dave", "Trash").await, [""; 0]);

    // Another client expunges a message.
    server
        .doveadm(
            "dave",
            &["expunge"],
            &["mailbox", "INBOX", "subject", "Gone elsewhere"],
        )
        .await;
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["Keep"]);
    assert_eq!(subjects(&engine, "Archive").await, ["Archive me"]);
    assert_eq!(subjects(&engine, "Trash").await, [""; 0]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn mailboxes_with_non_ascii_names_are_shown_decoded_and_addressed_encoded() {
    let server = mail::shared().await;
    let names = ["Übersicht & Co", "Привет", "Привет.日本語"];
    for name in names {
        server
            .doveadm("erin", &["mailbox", "create"], &[name])
            .await;
    }
    server
        .deliver("erin", "Привет.日本語", &mail_to("erin", "Nested"))
        .await;
    server
        .deliver("erin", "INBOX", &mail_to("erin", "Move me"))
        .await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "erin"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();

    let mailboxes = engine.mailboxes(&account_id()).await.unwrap();
    let find = |display: &str| {
        mailboxes
            .iter()
            .find(|mailbox| mailbox.display_name.ends_with(display))
            .unwrap_or_else(|| panic!("{display} in {mailboxes:?}"))
            .name
            .clone()
    };
    let overview = find("Übersicht & Co");
    assert_eq!(overview, "&ANw-bersicht &- Co");
    let nested = find("日本語");
    assert_eq!(subjects(&engine, &nested).await, ["Nested"]);

    let moved = MessageId(message(&engine, "INBOX", "Move me").await.id);
    let overview = engine
        .mailbox_named(&account_id(), &overview)
        .await
        .unwrap();
    engine.move_message(moved, overview).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    assert_eq!(
        server_subjects(server, "erin", "Übersicht & Co").await,
        ["Move me"]
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_large_message_is_downloaded_whole() {
    let server = mail::shared().await;
    server.deliver_large("frank", "Big one", 20).await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "frank"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();

    let summary = message(&engine, "INBOX", "Big one").await;
    assert!(summary.size > 27_000_000, "{summary:?}");
    assert!(summary.has_attachments);
    let shown = engine.message(MessageId(summary.id)).await.unwrap();
    let attachment = shown.attachments.first().expect("the attachment");
    assert_eq!(attachment.filename.as_deref(), Some("big.bin"));
    assert_eq!(attachment.size, 20 * 1024 * 1024);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn the_engine_reconnects_after_the_server_restarts() {
    let server = MailServer::start().await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(&server, "ada"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();
    engine.watch(&account_id()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;

    server.restart_dovecot().await;
    server
        .deliver("ada", "INBOX", &mail_to("ada", "After restart"))
        .await;

    // The IDLE connection comes back by itself (or the poll finds it).
    eventually(
        "mail after the restart shows up",
        Duration::from_mins(2),
        || async { subjects(&engine, "INBOX").await == ["After restart"] },
    )
    .await;
    // The worker connection was cut too; the next sync works.
    engine.sync(&account_id()).await.unwrap();
    engine.shutdown().await;
    server.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_wrong_password_is_marked_as_rejected() {
    // A server of its own: Dovecot slows down further logins after a failed one.
    let server = MailServer::start().await;
    let data = TempDir::new().unwrap();
    let passwords = Passwords::new("not-the-password");
    let engine = engine(data.path(), imap_account(&server, "ada"), passwords.clone());

    let error = engine.sync(&account_id()).await.unwrap_err();

    assert_eq!(passwords.rejected(), ["not-the-password"], "{error:?}");
    assert_eq!(engine.mailboxes(&account_id()).await.unwrap().len(), 0);
    engine.shutdown().await;
    server.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn starttls_on_the_plain_port_syncs_too() {
    let server = mail::shared().await;
    server
        .deliver("rita", "INBOX", &mail_to("rita", "Upgraded"))
        .await;
    let mut account = imap_account(server, "rita");
    if let Incoming::Imap(imap) = &mut account.incoming {
        imap.port = server.imap;
        imap.security = ConnectionSecurity::StartTls;
    }
    let data = TempDir::new().unwrap();
    let engine = engine(data.path(), account, Passwords::new(PASSWORD));
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["Upgraded"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_recreated_mailbox_with_a_new_uidvalidity_is_downloaded_afresh() {
    let server = mail::shared().await;
    server
        .doveadm("sam", &["mailbox", "create"], &["Projects"])
        .await;
    server
        .deliver("sam", "Projects", &mail_to("sam", "Old plan"))
        .await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "sam"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "Projects").await, ["Old plan"]);

    // Another client deletes the mailbox and makes a new one of the same name.
    server
        .doveadm("sam", &["mailbox", "delete"], &["-s", "Projects"])
        .await;
    server
        .doveadm("sam", &["mailbox", "create"], &["Projects"])
        .await;
    server
        .deliver("sam", "Projects", &mail_to("sam", "New plan"))
        .await;
    let mut events = engine.subscribe();
    engine.sync(&account_id()).await.unwrap();

    assert_eq!(subjects(&engine, "Projects").await, ["New plan"]);
    let mut reset = false;
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::MailboxSynced {
            mailbox, counts, ..
        } = event
        {
            reset |= mailbox == "Projects" && counts.reset;
        }
    }
    assert!(reset, "the mailbox was reset");
    engine.shutdown().await;
}
