//! Syncs a real account into a temporary store. Needs the `it` feature and the variables of
//! hermod-imap's real-server test: `HERMOD_IT_IMAP_HOST`, `HERMOD_IT_IMAP_USER`,
//! `HERMOD_IT_IMAP_PASSWORD`, optional `HERMOD_IT_IMAP_PORT` and `HERMOD_IT_IMAP_STARTTLS=1`.
//! It downloads every mailbox, so use a small test account. The send test also needs
//! `HERMOD_IT_SMTP_HOST`, `HERMOD_IT_SMTP_PORT`, `HERMOD_IT_SMTP_SECURITY` (`tls` or
//! `starttls`) and `HERMOD_IT_SMTP_FROM`; it sends one message to that address.
//!
//! `cargo test -p hermod-engine --features it -- --ignored`
#![cfg(feature = "it")]

use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineEvent, EngineSettings, Error,
    ImapServer, Incoming, MessageId, PasswordSource, Sender, SmtpServer, TlsConnector,
};
use std::env;
use std::sync::Arc;

fn required(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

struct EnvironmentPassword;

impl PasswordSource for EnvironmentPassword {
    fn password(&self, _account: &AccountId) -> Result<String, Error> {
        Ok(required("HERMOD_IT_IMAP_PASSWORD"))
    }

    fn rejected(&self, _account: &AccountId, _password: &str) {}
}

fn account() -> AccountConfig {
    let starttls = env::var("HERMOD_IT_IMAP_STARTTLS").is_ok_and(|value| value == "1");
    let default_port = if starttls { 143 } else { 993 };
    AccountConfig {
        id: AccountId::new("it").expect("valid account id"),
        incoming: Incoming::Imap(ImapServer {
            host: required("HERMOD_IT_IMAP_HOST"),
            port: env::var("HERMOD_IT_IMAP_PORT")
                .map_or(default_port, |port| port.parse().expect("numeric port")),
            security: if starttls {
                ConnectionSecurity::StartTls
            } else {
                ConnectionSecurity::Tls
            },
            username: required("HERMOD_IT_IMAP_USER"),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
        smtp: env::var("HERMOD_IT_SMTP_HOST").ok().map(|host| SmtpServer {
            host,
            port: required("HERMOD_IT_SMTP_PORT")
                .parse()
                .expect("numeric port"),
            security: if required("HERMOD_IT_SMTP_SECURITY") == "tls" {
                ConnectionSecurity::Tls
            } else {
                ConnectionSecurity::StartTls
            },
            username: required("HERMOD_IT_IMAP_USER"),
        }),
        sender: env::var("HERMOD_IT_SMTP_FROM")
            .ok()
            .map(|email| Sender { name: None, email }),
    }
}

fn open_engine(data_dir: &std::path::Path) -> Engine<TlsConnector> {
    let connector = TlsConnector::new(Arc::new(EnvironmentPassword));
    Engine::open(
        data_dir,
        vec![account()],
        connector,
        EngineSettings::default(),
    )
    .expect("open engine")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a real IMAP server (see module docs)"]
async fn syncs_reads_and_resyncs_a_real_account() {
    let data_dir = tempfile::TempDir::new().unwrap();
    let account_id = account().id;
    let engine = open_engine(data_dir.path());
    engine.sync(&account_id).await.unwrap();
    let mailboxes = engine.mailboxes(&account_id).await.unwrap();
    assert!(mailboxes.iter().any(|mailbox| mailbox.name == "INBOX"));
    let inbox = engine
        .messages_named(&account_id, "INBOX", 0, 5)
        .await
        .unwrap();
    if let Some(newest) = inbox.first() {
        engine.message(MessageId(newest.id)).await.unwrap();
    }
    engine.shutdown().await;
    drop(engine);

    // After a restart nothing is downloaded again (unless mail arrived meanwhile).
    let reopened = open_engine(data_dir.path());
    let mut events = reopened.subscribe();
    reopened.sync(&account_id).await.unwrap();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::MailboxSynced {
            mailbox, counts, ..
        } = event
        {
            println!("{mailbox}: {counts:?}");
            assert!(!counts.reset, "{mailbox} was reset");
        }
    }
    reopened.shutdown().await;
}

/// Flags the newest INBOX message and clears the flag again, both replayed on the server.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a real IMAP server (see module docs)"]
async fn flags_a_message_on_a_real_account() {
    let data_dir = tempfile::TempDir::new().unwrap();
    let account_id = account().id;
    let engine = open_engine(data_dir.path());
    engine.sync(&account_id).await.unwrap();
    let inbox = engine
        .messages_named(&account_id, "INBOX", 0, 1)
        .await
        .unwrap();
    let Some(newest) = inbox.first() else {
        return;
    };
    let id = MessageId(newest.id);
    let was_flagged = newest.flags.iter().any(|flag| flag == "\\Flagged");
    engine
        .set_flag(id, "\\Flagged", !was_flagged)
        .await
        .unwrap();
    engine.sync(&account_id).await.unwrap();
    engine.set_flag(id, "\\Flagged", was_flagged).await.unwrap();
    engine.sync(&account_id).await.unwrap();
    assert_eq!(engine.pending_operations(&account_id).await.unwrap(), 0);
    engine.shutdown().await;
}

/// Sends a message to the account itself (needs `HERMOD_IT_SMTP_HOST`, `_PORT`, `_SECURITY`
/// and `_FROM`; the password is the IMAP one) and checks the copy in Sent.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real IMAP and SMTP servers (see module docs)"]
async fn sends_and_keeps_a_copy_in_sent() {
    let data_dir = tempfile::TempDir::new().unwrap();
    let account = account();
    let sender = account.sender.clone().expect("set HERMOD_IT_SMTP_FROM");
    let engine = open_engine(data_dir.path());
    engine.sync(&account.id).await.unwrap();
    let subject = format!("Hermod integration test {}", std::process::id());
    let draft = hermod_mime::Draft {
        to: vec![hermod_mime::Mailbox {
            name: None,
            email: sender.email,
        }],
        subject: subject.clone(),
        body_markdown: "Sent by *hermod-engine*'s integration test.".to_owned(),
        html_alternative: true,
        ..hermod_mime::Draft::default()
    };
    engine
        .send(&account.id, draft, hermod_engine::SendOptions::default())
        .await
        .unwrap();
    engine.sync(&account.id).await.unwrap();
    assert_eq!(engine.pending_operations(&account.id).await.unwrap(), 0);
    let hits = engine.search(&subject, 10).await.unwrap();
    assert!(!hits.is_empty(), "the copy in Sent is stored");
    engine.shutdown().await;
}
