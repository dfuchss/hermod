//! Import and export against a real Dovecot (docker-mailserver): an mbox file imported into a
//! folder goes up by APPEND with its flags and its original date, once (also when imported
//! again, or while the server was out of reach), and a folder exported to mboxrd reads back
//! with its messages and flags.
//!
//! `scripts/integration.sh transfer` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::{EngineSettings, TransferControl};
use hermod_mime::{MboxReader, mbox_flags};
use hermod_testkit::accounts::{
    Passwords, account_id, engine_with, eventually, imap_account, incoming_on, subjects,
};
use hermod_testkit::gate::Gate;
use hermod_testkit::mail::{self, PASSWORD};
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;

/// Three messages: one read and flagged, one unread, one a mail program marked deleted.
const MBOX: &str = "From alice@example.test Wed Jan  3 01:05:34 1996
Status: RO
X-Status: F
From: Alice <alice@example.test>
Subject: Old and flagged
Message-ID: <old.flagged@example.test>

>From the archive.

From bob@example.test Thu Feb  1 10:00:00 2001
Status: O
From: Bob <bob@example.test>
Subject: Old and unread
Message-ID: <old.unread@example.test>

Body.

From carol@example.test Thu Feb  1 10:00:00 2001
X-Status: D
From: Carol <carol@example.test>
Subject: Deleted long ago
Message-ID: <deleted@example.test>

Gone.
";

fn quiet() -> TransferControl {
    TransferControl::new(|_| {})
}

/// The server's receive date (INTERNALDATE) of the message with `subject` in INBOX.
async fn received(server: &mail::MailServer, user: &str, subject: &str) -> String {
    let arguments = ["date.received", "mailbox", "INBOX", "subject", subject];
    server.doveadm(user, &["fetch"], &arguments).await
}

fn write_mbox(directory: &TempDir) -> PathBuf {
    let path = directory.path().join("old.mbox");
    std::fs::write(&path, MBOX).expect("write the mbox file");
    path
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn an_mbox_import_appends_once_with_flags_and_date_and_exports_back() {
    let server = mail::shared().await;
    let data = TempDir::new().expect("data directory");
    let engine = engine_with(
        data.path(),
        imap_account(server, "ada"),
        Passwords::new(PASSWORD),
        EngineSettings::default(),
    );
    engine.sync(&account_id()).await.expect("first sync");
    let inbox = engine
        .mailbox_named(&account_id(), "INBOX")
        .await
        .expect("INBOX");
    let file = write_mbox(&data);

    let report = engine
        .import_files(inbox, vec![file.clone()], quiet())
        .await
        .expect("import");
    assert_eq!((report.imported, report.skipped, report.failed), (2, 1, 0));
    engine.sync(&account_id()).await.expect("sync");
    assert_eq!(
        server.subjects("ada", "INBOX").await,
        ["Old and flagged", "Old and unread"]
    );
    let flags = server.flags("ada", "INBOX", "Old and flagged").await;
    assert!(
        flags.contains("\\Seen") && flags.contains("\\Flagged"),
        "{flags}"
    );
    assert!(
        !server
            .flags("ada", "INBOX", "Old and unread")
            .await
            .contains("\\Seen")
    );
    let received = received(server, "ada", "Old and flagged").await;
    assert!(received.contains("1996-01-03 01:05:34"), "{received}");
    assert_eq!(
        subjects(&engine, "INBOX").await.len(),
        2,
        "synced back into Hermod"
    );

    // Again: both are there already.
    let again = engine
        .import_files(inbox, vec![file], quiet())
        .await
        .expect("second import");
    assert_eq!((again.imported, again.duplicates), (0, 2));
    engine.sync(&account_id()).await.expect("sync");
    assert_eq!(server.count("ada", "INBOX", &["all"]).await, 2);

    assert_exports_back(&engine, inbox, &data).await;
    engine.shutdown().await;
}

/// Exports `inbox` and reads the file back: the flagged message keeps its date and flags.
async fn assert_exports_back(
    engine: &hermod_engine::Engine<hermod_engine::TlsConnector>,
    inbox: hermod_engine::MailboxId,
    data: &TempDir,
) {
    let exported = data.path().join("inbox.mbox");
    let export = engine
        .export_mailbox(inbox, exported.clone(), quiet())
        .await
        .expect("export");
    assert_eq!((export.messages, export.cancelled), (2, false));
    let reader = std::io::BufReader::new(std::fs::File::open(&exported).expect("open export"));
    let mut reader = MboxReader::new(reader, 1 << 20);
    let mut read = Vec::new();
    while let Some(message) = reader.next_message().expect("read export") {
        read.push((message.internal_date, mbox_flags(&message.bytes).flags));
    }
    assert!(
        read.contains(&(
            Some(820_631_134),
            vec!["\\Seen".to_owned(), "\\Flagged".to_owned()]
        )),
        "{read:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn an_import_made_offline_goes_up_once_the_server_is_back() {
    let server = mail::shared().await;
    let data = TempDir::new().expect("data directory");
    let gate = Gate::new(server.imaps).await;
    let account = incoming_on(imap_account(server, "bob"), gate.port());
    let engine = engine_with(
        data.path(),
        account,
        Passwords::new(PASSWORD),
        EngineSettings::default(),
    );
    engine.sync(&account_id()).await.expect("first sync");
    let inbox = engine
        .mailbox_named(&account_id(), "INBOX")
        .await
        .expect("INBOX");

    gate.close();
    let report = engine
        .import_files(inbox, vec![write_mbox(&data)], quiet())
        .await
        .expect("import");
    assert_eq!(report.imported, 2);
    assert!(report.uploading);
    assert_eq!(server.count("bob", "INBOX", &["all"]).await, 0);

    gate.open();
    eventually("the upload", Duration::from_mins(1), || async {
        let _ = engine.sync(&account_id()).await;
        engine.pending_operations(&account_id()).await.ok() == Some(0)
    })
    .await;
    assert_eq!(
        server.subjects("bob", "INBOX").await,
        ["Old and flagged", "Old and unread"]
    );
    engine.shutdown().await;
}
