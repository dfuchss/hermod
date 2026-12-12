//! POP3 against a real Dovecot (docker-mailserver): download into the local Inbox, leave on
//! the server, delete on the server (right away, after some days, or once deleted here),
//! no duplicates across polls and restarts, a wrong password, and mail too large to download
//! by itself, listed by its header and downloaded by hand.
//!
//! `scripts/integration.sh pop3` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::{
    ConnectionSecurity, DownloadLimits, EngineSettings, Incoming, MessageId, PopServer,
    TransferControl,
};
use hermod_testkit::accounts::{
    Passwords, account_id, engine, engine_with, incoming_on, mail_to, message, pop_account,
    subjects,
};
use hermod_testkit::gate::Gate;
use hermod_testkit::mail::{self, Bulk, MailServer, PASSWORD};
use tempfile::TempDir;

/// The subjects the server still has in `user`'s INBOX (what POP3 serves).
async fn on_server(server: &MailServer, user: &str) -> Vec<String> {
    let output = server
        .doveadm(
            user,
            &["fetch"],
            &["hdr.subject", "mailbox", "INBOX", "all"],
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

async fn deliver(server: &MailServer, user: &str, subjects: &[&str]) {
    for subject in subjects {
        server.deliver(user, "INBOX", &mail_to(user, subject)).await;
    }
}

/// A POP3 engine for `user` on a data directory of its own.
struct Setup {
    data: TempDir,
    user: &'static str,
    options: fn(&mut PopServer),
}

impl Setup {
    fn new(user: &'static str, options: fn(&mut PopServer)) -> Self {
        Self {
            data: TempDir::new().expect("data directory"),
            user,
            options,
        }
    }

    fn engine(&self, server: &MailServer) -> hermod_engine::Engine<hermod_engine::TlsConnector> {
        engine(
            self.data.path(),
            pop_account(server, self.user, self.options),
            Passwords::new(PASSWORD),
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn mail_is_downloaded_once_and_left_on_the_server() {
    let server = mail::shared().await;
    let setup = Setup::new("mia", |_| {});
    deliver(server, "mia", &["one", "two"]).await;
    let engine = setup.engine(server);
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["one", "two"]);
    let shown = engine
        .message(MessageId(message(&engine, "INBOX", "one").await.id))
        .await
        .unwrap();
    assert!(shown.body_text.contains("All about one"), "{shown:?}");

    engine.sync(&account_id()).await.unwrap();
    deliver(server, "mia", &["three"]).await;
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["one", "three", "two"]);
    engine.shutdown().await;
    drop(engine);

    // After a restart nothing comes twice either.
    let engine = setup.engine(server);
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["one", "three", "two"]);
    assert_eq!(on_server(server, "mia").await, ["one", "three", "two"]);
    engine.shutdown().await;
}

/// Over the (here lowered) limit, a message stays on the server and is listed by its header
/// (`TOP`); downloaded by hand (a streamed `RETR`) it is stored whole and then deleted there as
/// the options say.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_message_over_the_limit_is_listed_and_downloaded_by_hand() {
    let server = mail::shared().await;
    server.deliver_large("carol", "Huge one", 2).await;
    let data = TempDir::new().unwrap();
    let settings = EngineSettings {
        download_limits: DownloadLimits {
            pop: 1_000_000,
            ..DownloadLimits::default()
        },
        ..EngineSettings::default()
    };
    let engine = engine_with(
        data.path(),
        pop_account(server, "carol", |pop| pop.leave_on_server = false),
        Passwords::new(PASSWORD),
        settings,
    );
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["Huge one"]);
    assert_eq!(on_server(server, "carol").await, ["Huge one"]);
    let id = MessageId(message(&engine, "INBOX", "Huge one").await.id);
    assert!(engine.message(id).await.unwrap().download_size.is_some());

    engine
        .download_message(id, TransferControl::new(|_| {}))
        .await
        .unwrap();
    let shown = engine.message(id).await.unwrap();
    assert_eq!(shown.download_size, None);
    let attachment = shown.attachments.first().expect("the attachment");
    assert_eq!(attachment.size, 2 * 1024 * 1024);
    assert_eq!(on_server(server, "carol").await, [""; 0]);
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["Huge one"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn without_leave_on_server_mail_is_deleted_there_once_stored() {
    let server = mail::shared().await;
    let setup = Setup::new("nina", |pop| pop.leave_on_server = false);
    deliver(server, "nina", &["one", "two"]).await;
    let engine = setup.engine(server);
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["one", "two"]);
    assert_eq!(on_server(server, "nina").await, [""; 0]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn mail_is_deleted_on_the_server_after_the_set_days() {
    let server = mail::shared().await;
    let setup = Setup::new("oscar", |pop| pop.delete_after_days = Some(7));
    deliver(server, "oscar", &["old"]).await;
    let engine = setup.engine(server);
    engine.sync(&account_id()).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(on_server(server, "oscar").await, ["old"], "too young to go");

    // "old" was downloaded eight days ago.
    let index = rusqlite::Connection::open(setup.data.path().join("index.sqlite")).unwrap();
    let aged = index
        .execute(
            "UPDATE pop_messages SET downloaded_at = downloaded_at - 8 * 86400",
            [],
        )
        .unwrap();
    assert_eq!(aged, 1);
    deliver(server, "oscar", &["new"]).await;
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(on_server(server, "oscar").await, ["new"]);
    assert_eq!(subjects(&engine, "INBOX").await, ["new", "old"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn mail_deleted_here_is_deleted_on_the_server_if_asked_to() {
    let server = mail::shared().await;
    let setup = Setup::new("pat", |pop| pop.delete_when_deleted_locally = true);
    deliver(server, "pat", &["keep", "drop"]).await;
    let engine = setup.engine(server);
    engine.sync(&account_id()).await.unwrap();
    let dropped = MessageId(message(&engine, "INBOX", "drop").await.id);
    engine.delete_message(dropped).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(on_server(server, "pat").await, ["keep"]);
    assert_eq!(subjects(&engine, "INBOX").await, ["keep"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_wrong_password_is_marked_as_rejected() {
    // A server of its own: Dovecot slows down further logins after a failed one.
    let server = MailServer::start().await;
    let data = TempDir::new().unwrap();
    let passwords = Passwords::new("not-the-password");
    let engine = engine(
        data.path(),
        pop_account(&server, "quinn", |_| {}),
        passwords.clone(),
    );
    let error = engine.sync(&account_id()).await.unwrap_err();
    assert_eq!(passwords.rejected(), ["not-the-password"], "{error:?}");
    engine.shutdown().await;
    server.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn starttls_on_the_plain_port_downloads_too() {
    let server = mail::shared().await;
    let setup = Setup::new("tom", |_| {});
    deliver(server, "tom", &["upgraded"]).await;
    let mut account = pop_account(server, "tom", |_| {});
    if let Incoming::Pop3(pop) = &mut account.incoming {
        pop.port = server.pop3;
        pop.security = ConnectionSecurity::StartTls;
    }
    let engine = engine(setup.data.path(), account, Passwords::new(PASSWORD));
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["upgraded"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn many_messages_come_once_across_polls_and_restarts_of_both_sides() {
    const COUNT: usize = 200;
    // A server of its own: Dovecot is restarted.
    let server = MailServer::start().await;
    let setup = Setup::new("ada", |_| {});
    let bulk = Bulk {
        prefix: "Pop",
        count: COUNT,
        padding: 2_000,
    };
    server.deliver_many("ada", "INBOX", bulk).await;
    let engine = setup.engine(&server);
    engine.sync(&account_id()).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(listed(&engine).await, COUNT);

    server.restart_dovecot().await;
    deliver(&server, "ada", &["After the restart"]).await;
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(listed(&engine).await, COUNT + 1);
    engine.shutdown().await;
    drop(engine);

    let engine = setup.engine(&server);
    for _ in 0..3 {
        engine.sync(&account_id()).await.unwrap();
    }
    assert_eq!(listed(&engine).await, COUNT + 1);
    assert_eq!(server.count("ada", "INBOX", &["all"]).await, COUNT + 1);
    engine.shutdown().await;
    server.remove().await;
}

/// How many messages the local Inbox lists.
async fn listed(engine: &hermod_engine::Engine<hermod_engine::TlsConnector>) -> usize {
    engine
        .messages_named(&account_id(), "INBOX", 0, 10_000)
        .await
        .expect("list the Inbox")
        .len()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_connection_cut_during_a_download_loses_and_doubles_nothing() {
    const COUNT: usize = 300;
    let server = mail::shared().await;
    let bulk = Bulk {
        prefix: "Cut",
        count: COUNT,
        padding: 20_000,
    };
    server.deliver_many("bob", "INBOX", bulk).await;
    let gate = Gate::new(server.pop3s).await;
    let data = TempDir::new().unwrap();
    let account = incoming_on(
        pop_account(server, "bob", |pop| pop.leave_on_server = false),
        gate.port(),
    );
    let engine = engine(data.path(), account, Passwords::new(PASSWORD));
    let id = account_id();
    for cut_after in [50, 150, 400] {
        let polling = engine.sync(&id);
        let cutting = async {
            tokio::time::sleep(std::time::Duration::from_millis(cut_after)).await;
            gate.close();
        };
        let (result, ()) = tokio::join!(polling, cutting);
        eprintln!(
            "cut after {cut_after} ms: {result:?}, {} stored",
            listed(&engine).await
        );
        gate.open();
    }
    engine.sync(&account_id()).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(listed(&engine).await, COUNT);
    assert_eq!(server.count("bob", "INBOX", &["all"]).await, 0);
    let mut subjects = subjects(&engine, "INBOX").await;
    subjects.dedup();
    assert_eq!(subjects.len(), COUNT, "no message twice");
    engine.shutdown().await;
}
