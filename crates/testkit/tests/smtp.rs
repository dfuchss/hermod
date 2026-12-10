//! SMTP submission through a real Postfix (docker-mailserver), delivered to Dovecot: mail sent
//! with the engine arrives in the recipient's IMAP INBOX and its copy in the sender's Sent,
//! both ports (STARTTLS and TLS from the first byte) log in, and an `OpenPGP` signature
//! still checks out after the trip through the server.
//!
//! `scripts/integration.sh smtp` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::{GpgBackend, MessageId, PassphrasePrompt, Protection, SendOptions};
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::SignatureLevel;
use hermod_testkit::accounts::{
    Passwords, account_id, engine, eventually, imap_account, message, subjects,
};
use hermod_testkit::ca::HOST;
use hermod_testkit::gnupg::GnupgHome;
use hermod_testkit::mail::{self, MailServer, PASSWORD};
use std::time::Duration;
use tempfile::TempDir;

fn draft(to: &str, subject: &str, body: &str) -> Draft {
    Draft {
        to: vec![Mailbox {
            name: None,
            email: mail::address(to),
        }],
        subject: subject.to_owned(),
        body_markdown: body.to_owned(),
        ..Draft::default()
    }
}

/// Waits until `user` has a message with `subject` in `mailbox` on the server.
async fn arrives(server: &MailServer, user: &str, mailbox: &str, subject: &str) {
    eventually(
        &format!("{subject:?} in {user}'s {mailbox}"),
        Duration::from_secs(30),
        || async {
            server
                .doveadm(user, &["search"], &["mailbox", mailbox, "subject", subject])
                .await
                .lines()
                .count()
                == 1
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn sent_mail_arrives_in_the_inbox_and_its_copy_in_sent() {
    let server = mail::shared().await;
    let sender_data = TempDir::new().unwrap();
    let sender = engine(
        sender_data.path(),
        imap_account(server, "grace"),
        Passwords::new(PASSWORD),
    );
    sender.sync(&account_id()).await.unwrap();
    let body = "Hello Heidi,\n\nthis came through *Postfix*: Grüße, ünïcödé.\n";
    sender
        .send(
            &account_id(),
            draft("heidi", "Über SMTP", body),
            SendOptions::default(),
        )
        .await
        .unwrap();
    sender.sync(&account_id()).await.unwrap();
    assert_eq!(sender.pending_operations(&account_id()).await.unwrap(), 0);
    assert_eq!(sender.failed_mail().await.unwrap().len(), 0);
    arrives(server, "grace", "Sent", "Über SMTP").await;
    assert_eq!(subjects(&sender, "Sent").await, ["Über SMTP"]);

    arrives(server, "heidi", "INBOX", "Über SMTP").await;
    let reader_data = TempDir::new().unwrap();
    let reader = engine(
        reader_data.path(),
        imap_account(server, "heidi"),
        Passwords::new(PASSWORD),
    );
    reader.sync(&account_id()).await.unwrap();
    let received = message(&reader, "INBOX", "Über SMTP").await;
    let shown = reader.message(MessageId(received.id)).await.unwrap();
    assert!(shown.body_text.contains("Grüße, ünïcödé"), "{shown:?}");
    assert_eq!(shown.from.as_deref(), Some(mail::address("grace").as_str()));
    sender.shutdown().await;
    reader.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn submission_with_tls_from_the_first_byte_logs_in_and_delivers() {
    let server = mail::shared().await;
    let smtp = hermod_smtp::SmtpServer {
        host: HOST.to_owned(),
        port: server.submissions,
        security: hermod_smtp::Security::ImplicitTls,
    };
    let credentials = hermod_smtp::SmtpCredentials {
        username: mail::address("ivan"),
        password: PASSWORD.to_owned(),
    };
    let raw = format!(
        "From: {}\r\nTo: {}\r\nSubject: Port 465\r\nMessage-ID: <port465@example.test>\r\n\r\nHi\r\n",
        mail::address("ivan"),
        mail::address("judy")
    );
    hermod_smtp::send(
        &smtp,
        &credentials,
        &mail::address("ivan"),
        &[mail::address("judy")],
        raw.as_bytes(),
    )
    .await
    .unwrap();
    arrives(server, "judy", "INBOX", "Port 465").await;

    let wrong = hermod_smtp::SmtpCredentials {
        password: "not-the-password".to_owned(),
        ..credentials
    };
    let error = hermod_smtp::send(
        &smtp,
        &wrong,
        &mail::address("ivan"),
        &[mail::address("judy")],
        raw.as_bytes(),
    )
    .await
    .unwrap_err();
    assert!(error.refused_credentials(), "{error:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_signed_message_still_verifies_after_the_trip_through_the_server() {
    let Some(home) = GnupgHome::new() else {
        eprintln!("gpg is not installed; skipped");
        return;
    };
    home.generate(&format!("Ken <{}>", mail::address("ken")));
    let backend = || {
        GpgBackend::discover(Some(home.gpg_binary()), Some(home.path().to_path_buf()))
            .expect("gpg backend")
    };
    let server = mail::shared().await;
    let sender_data = TempDir::new().unwrap();
    let sender = engine(
        sender_data.path(),
        imap_account(server, "ken"),
        Passwords::new(PASSWORD),
    )
    .with_crypto(backend());
    sender.sync(&account_id()).await.unwrap();
    let options = SendOptions {
        protection: Protection {
            sign: true,
            encrypt: false,
            ..Protection::default()
        },
        ..SendOptions::default()
    };
    // Trailing spaces, a dash line and "From " at a line start: what transports like to touch.
    let body = "Signed through Postfix.  \n\n-- \nFrom here on: Grüße\n";
    sender
        .send(&account_id(), draft("leo", "Signed", body), options)
        .await
        .unwrap();
    sender.sync(&account_id()).await.unwrap();
    assert_eq!(sender.failed_mail().await.unwrap().len(), 0);
    arrives(server, "leo", "INBOX", "Signed").await;

    let reader_data = TempDir::new().unwrap();
    let reader = engine(
        reader_data.path(),
        imap_account(server, "leo"),
        Passwords::new(PASSWORD),
    )
    .with_crypto(backend());
    reader.sync(&account_id()).await.unwrap();
    let received = message(&reader, "INBOX", "Signed").await;
    let shown = reader
        .open_message(MessageId(received.id), PassphrasePrompt::Never)
        .await
        .unwrap();
    let signature = shown.security.signature.clone().expect("signed");
    assert_eq!(signature.level, SignatureLevel::Verified, "{signature:?}");
    assert!(shown.body_text.contains("Grüße"), "{shown:?}");
    sender.shutdown().await;
    reader.shutdown().await;
}
