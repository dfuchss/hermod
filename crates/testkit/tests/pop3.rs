//! POP3 against a real Dovecot (docker-mailserver): download into the local Inbox, leave on
//! the server, delete on the server (right away, after some days, or once deleted here),
//! no duplicates across polls and restarts, and a wrong password.
//!
//! `cargo test -p hermod-testkit --features it --test pop3 -- --ignored`
#![cfg(feature = "it")]

use hermod_engine::{ConnectionSecurity, Incoming, MessageId, PopServer};
use hermod_testkit::accounts::{
    Passwords, account_id, engine, mail_to, message, pop_account, subjects,
};
use hermod_testkit::mail::{self, MailServer, PASSWORD};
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
