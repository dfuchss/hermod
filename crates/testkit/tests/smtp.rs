//! SMTP submission through a real Postfix (docker-mailserver), delivered to Dovecot: mail sent
//! with the engine arrives in the recipient's IMAP INBOX and its copy in the sender's Sent,
//! both ports (STARTTLS and TLS from the first byte) log in, and an `OpenPGP` signature
//! still checks out after the trip through the server.
//!
//! `scripts/integration.sh smtp` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::{
    Engine, EngineEvent, EngineSettings, GpgBackend, MessageId, PassphrasePrompt, Protection,
    SendOptions, TlsConnector,
};
use hermod_mime::{Draft, Mailbox, OutgoingAttachment, ReplyKind};
use hermod_protocol::SignatureLevel;
use hermod_testkit::accounts::{
    Passwords, account_id, engine, engine_with, eventually, imap_account, message, subjects,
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

/// How many `MessageSent` events arrive on `events` within a short while.
async fn sent_events(events: &mut tokio::sync::broadcast::Receiver<EngineEvent>) -> usize {
    let mut sent = 0;
    while let Ok(Ok(event)) = tokio::time::timeout(Duration::from_millis(500), events.recv()).await
    {
        sent += usize::from(matches!(event, EngineEvent::MessageSent { .. }));
    }
    sent
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn markdown_mail_goes_out_once_and_its_sent_copy_is_appended_exactly_once() {
    let server = mail::shared().await;
    let data = TempDir::new().unwrap();
    let account = || imap_account(server, "ada");
    let sender = engine(data.path(), account(), Passwords::new(PASSWORD));
    sender.sync(&account_id()).await.unwrap();
    let mut events = sender.subscribe();
    let mut draft = draft(
        "bob",
        "Markdown",
        "# Agenda\n\nThis is *important* and **bold**.\n\n- first\n- second\n",
    );
    draft.html_alternative = true;
    sender
        .send(&account_id(), draft, SendOptions::default())
        .await
        .unwrap();
    sender.sync(&account_id()).await.unwrap();
    sender.sync(&account_id()).await.unwrap();
    assert_eq!(sent_events(&mut events).await, 1);
    sender.shutdown().await;
    drop(sender);
    // Restarted: nothing goes out or is appended again.
    let sender = engine(data.path(), account(), Passwords::new(PASSWORD));
    sender.sync(&account_id()).await.unwrap();
    assert_eq!(sender.pending_operations(&account_id()).await.unwrap(), 0);
    arrives(server, "bob", "INBOX", "Markdown").await;
    assert_eq!(server.count("ada", "Sent", &["all"]).await, 1);
    assert_eq!(
        server.count("ada", "Sent", &["seen"]).await,
        1,
        "filed as read"
    );
    assert_eq!(server.count("bob", "INBOX", &["all"]).await, 1);
    assert_eq!(subjects(&sender, "Sent").await, ["Markdown"]);
    sender.shutdown().await;

    let reader_data = TempDir::new().unwrap();
    let reader = engine(
        reader_data.path(),
        imap_account(server, "bob"),
        Passwords::new(PASSWORD),
    );
    reader.sync(&account_id()).await.unwrap();
    let received = message(&reader, "INBOX", "Markdown").await;
    let shown = reader.message(MessageId(received.id)).await.unwrap();
    assert!(shown.body_text.contains("*important*"), "{shown:?}");
    let html = shown.sanitized_html.as_deref().expect("the HTML part");
    for tag in [
        "<h1>",
        "<em>important</em>",
        "<strong>bold</strong>",
        "<li>",
    ] {
        assert!(html.contains(tag), "{tag} in {html}");
    }
    reader.shutdown().await;
}

/// Files whose bytes transports like to touch: every byte value, a text file with bare LF and
/// no final newline, a non-ASCII name.
fn tricky_attachments() -> Vec<OutgoingAttachment> {
    let binary: Vec<u8> = (0..=255_u8).cycle().take(300_000).collect();
    vec![
        OutgoingAttachment {
            filename: "data.bin".to_owned(),
            mime_type: "application/octet-stream".to_owned(),
            data: binary,
        },
        OutgoingAttachment {
            filename: "Bericht März.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            data: b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\nfake\n".to_vec(),
        },
        OutgoingAttachment {
            filename: "notes.txt".to_owned(),
            mime_type: "text/plain".to_owned(),
            data: b"line one\nline two  \nFrom here\n.\nend".to_vec(),
        },
    ]
}

/// The attachments of the message with `subject` in `user`'s INBOX, as (name, type, bytes).
async fn received_attachments(
    reader: &Engine<TlsConnector>,
    subject: &str,
) -> Vec<(Option<String>, String, Vec<u8>)> {
    let received = message(reader, "INBOX", subject).await;
    reader
        .attachments(MessageId(received.id), PassphrasePrompt::Never)
        .await
        .expect("attachments")
        .into_iter()
        .map(|attachment| (attachment.filename, attachment.mime_type, attachment.data))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn attachments_survive_the_round_trip_and_a_forward() {
    let server = mail::shared().await;
    let expected: Vec<(Option<String>, String, Vec<u8>)> = tricky_attachments()
        .into_iter()
        .map(|file| (Some(file.filename), file.mime_type, file.data))
        .collect();
    let sender_data = TempDir::new().unwrap();
    let sender = engine(
        sender_data.path(),
        imap_account(server, "carol"),
        Passwords::new(PASSWORD),
    );
    let mut draft = draft("dave", "Files", "Three files.\n");
    draft.attachments = tricky_attachments();
    sender
        .send(&account_id(), draft, SendOptions::default())
        .await
        .unwrap();
    sender.sync(&account_id()).await.unwrap();
    arrives(server, "dave", "INBOX", "Files").await;
    sender.shutdown().await;

    let middle_data = TempDir::new().unwrap();
    let middle = engine(
        middle_data.path(),
        imap_account(server, "dave"),
        Passwords::new(PASSWORD),
    );
    middle.sync(&account_id()).await.unwrap();
    assert_eq!(received_attachments(&middle, "Files").await, expected);
    let original = MessageId(message(&middle, "INBOX", "Files").await.id);
    let mut forward = middle
        .reply_draft(original, ReplyKind::Forward)
        .await
        .unwrap();
    forward.to = vec![Mailbox {
        name: None,
        email: mail::address("erin"),
    }];
    let options = SendOptions {
        original: Some((original, ReplyKind::Forward)),
        ..SendOptions::default()
    };
    middle.send(&account_id(), forward, options).await.unwrap();
    middle.sync(&account_id()).await.unwrap();
    arrives(server, "erin", "INBOX", "Fwd: Files").await;
    let flags = server.flags("dave", "INBOX", "Files").await;
    assert!(flags.contains("$Forwarded"), "{flags}");
    middle.shutdown().await;

    let last_data = TempDir::new().unwrap();
    let last = engine(
        last_data.path(),
        imap_account(server, "erin"),
        Passwords::new(PASSWORD),
    );
    last.sync(&account_id()).await.unwrap();
    assert_eq!(received_attachments(&last, "Fwd: Files").await, expected);
    last.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn drafts_autosave_to_the_server_once_and_go_when_sent() {
    let server = mail::shared().await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "frank"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();
    let account = account_id();
    let save = |id: Option<i64>, version: u32| {
        let text = format!("Version {version} of the text.\n");
        engine.save_draft(
            &account,
            id,
            draft("mia", "Plan", &text),
            SendOptions::default(),
        )
    };
    let id = save(None, 1).await.unwrap();
    // Autosave: several saves in a row, some while a replay may be running, then a sync.
    for version in 2..=5 {
        assert_eq!(save(Some(id), version).await.unwrap(), id);
    }
    engine.sync(&account_id()).await.unwrap();
    for version in 6..=8 {
        save(Some(id), version).await.unwrap();
        engine.sync(&account_id()).await.unwrap();
    }
    assert_eq!(server.count("frank", "Drafts", &["all"]).await, 1);
    assert_eq!(
        server.count("frank", "Drafts", &["draft", "seen"]).await,
        1,
        "flagged as a draft"
    );
    let copy = server
        .doveadm("frank", &["fetch"], &["text", "mailbox", "Drafts", "all"])
        .await;
    assert!(copy.contains("Version 8 of the text."), "{copy}");
    assert_eq!(engine.drafts(&account_id()).await.unwrap().len(), 1);

    let options = SendOptions {
        draft: Some(id),
        ..SendOptions::default()
    };
    let saved = engine.draft(id).await.unwrap();
    engine
        .send(&account_id(), saved.draft, options)
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();
    arrives(server, "mia", "INBOX", "Plan").await;
    assert_eq!(server.count("frank", "Drafts", &["all"]).await, 0);
    assert_eq!(server.count("frank", "Sent", &["all"]).await, 1);
    assert_eq!(engine.drafts(&account_id()).await.unwrap().len(), 0);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn mail_taken_back_in_the_undo_window_is_never_sent() {
    let server = mail::shared().await;
    let data = TempDir::new().unwrap();
    let settings = EngineSettings {
        undo_window: Duration::from_secs(6),
        ..EngineSettings::default()
    };
    let engine = engine_with(
        data.path(),
        imap_account(server, "nina"),
        Passwords::new(PASSWORD),
        settings,
    );
    engine.sync(&account_id()).await.unwrap();
    let action = engine
        .send(
            &account_id(),
            draft("oscar", "Oops", "Not yet.\n"),
            SendOptions::default(),
        )
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();
    let hermod_engine::UndoneSend::Fields(back) = engine.undo_send(action).await.unwrap() else {
        panic!("unencrypted mail comes back as its fields");
    };
    assert_eq!(back.draft.subject, "Oops");

    tokio::time::sleep(Duration::from_secs(7)).await;
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    // Postfix would have delivered within the wait; give it a little more anyway.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(server.count("oscar", "INBOX", &["all"]).await, 0);
    assert_eq!(server.count("nina", "Sent", &["all"]).await, 0);
    engine.shutdown().await;
}
