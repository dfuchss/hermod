//! IMAP against a real Dovecot (docker-mailserver): sync, IDLE, flags both ways, move,
//! delete, non-ASCII mailbox names, a large message, a server restart, a wrong password, and
//! mail stored by its header only (search on the server, body on open, Free space; too large
//! to download by itself and downloaded by hand in pieces).
//! Tests that share the server each use their own user.
//!
//! `scripts/integration.sh imap` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::{
    ConnectionSecurity, DownloadLimits, Engine, EngineEvent, EngineSettings, Incoming, MessageId,
    TlsConnector, TransferControl,
};
use hermod_protocol::{
    BodyDownload, DownloadOptions, DownloadPolicy, FreeSpaceRequest, RemoteImageLoad,
    RemoteImageSettings, RemoteImageState, SearchRequest, SearchScope, SearchSort,
    ServerSearchRequest,
};
use hermod_testkit::accounts::{
    Passwords, account_id, closed_port, engine, engine_with, eventually, imap_account, incoming_on,
    mail_to, message, messages, subjects,
};
use hermod_testkit::mail::{self, Bulk, MailServer, PASSWORD};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;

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
    let flags = server.flags("carol", "INBOX", "Flag me").await;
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
    assert_eq!(server.subjects("dave", "Archive").await, ["Archive me"]);
    assert_eq!(server.subjects("dave", "Trash").await, ["Delete me"]);

    // Deleting it in Trash deletes it for good.
    let trashed = MessageId(message(&engine, "Trash", "Delete me").await.id);
    engine.delete_message(trashed).await.unwrap();
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(server.subjects("dave", "Trash").await, [""; 0]);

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
    assert_eq!(server.subjects("erin", "Übersicht & Co").await, ["Move me"]);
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

/// Over the (here lowered) limit, a message is stored by its header and downloaded by hand,
/// piece by piece (`BODY.PEEK[]<offset.length>`), to the same message.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_message_over_the_limit_is_downloaded_by_hand_in_pieces() {
    let server = mail::shared().await;
    server.deliver_large("leo", "Huge one", 3).await;
    let data = TempDir::new().unwrap();
    let settings = EngineSettings {
        download_limits: DownloadLimits {
            imap: 1_000_000,
            ..DownloadLimits::default()
        },
        ..EngineSettings::default()
    };
    let engine = engine_with(
        data.path(),
        imap_account(server, "leo"),
        Passwords::new(PASSWORD),
        settings,
    );
    engine.sync(&account_id()).await.unwrap();
    let summary = message(&engine, "INBOX", "Huge one").await;
    let id = MessageId(summary.id);
    let shown = engine.message(id).await.unwrap();
    assert_eq!(shown.download_size, Some(summary.size));
    assert_eq!(shown.attachments.len(), 0);

    let pieces = Arc::new(AtomicUsize::new(0));
    let control = TransferControl::new({
        let pieces = Arc::clone(&pieces);
        move |_| {
            pieces.fetch_add(1, Ordering::Relaxed);
        }
    });
    engine.download_message(id, control).await.unwrap();
    assert!(pieces.load(Ordering::Relaxed) >= 4, "{pieces:?}");
    let shown = engine.message(id).await.unwrap();
    assert_eq!(shown.download_size, None);
    let attachment = shown.attachments.first().expect("the attachment");
    assert_eq!(attachment.filename.as_deref(), Some("big.bin"));
    assert_eq!(attachment.size, 3 * 1024 * 1024);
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

/// How many messages INBOX lists, however many.
async fn inbox_count(engine: &Engine<TlsConnector>) -> usize {
    engine
        .messages_named(&account_id(), "INBOX", 0, 1_000_000)
        .await
        .expect("list INBOX")
        .len()
}

/// How long a search may take (M1), with the database pages it reads in the page cache.
const SEARCH_BUDGET: Duration = Duration::from_millis(100);

/// Runs `query` as the search box does (keyset page) and as the quick search; returns the
/// slower time and the hits of the page.
async fn timed_search(engine: &Engine<TlsConnector>, query: &str) -> (Duration, usize) {
    let request = SearchRequest {
        query: query.to_owned(),
        scope: SearchScope::Everywhere,
        sort: SearchSort::Date,
        after: None,
        limit: 50,
    };
    let started = Instant::now();
    let page = engine.search_page(&request).await.expect("search page");
    let paged = started.elapsed();
    let started = Instant::now();
    engine.search(query, 50).await.expect("quick search");
    (paged.max(started.elapsed()), page.messages.len())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn ten_thousand_messages_sync_and_stay_readable_and_searchable_offline() {
    const COUNT: usize = 10_000;
    let server = mail::shared().await;
    server
        .deliver_many(
            "grace",
            "INBOX",
            Bulk {
                prefix: "Bulk",
                count: COUNT,
                padding: 1_000,
            },
        )
        .await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "grace"),
        Passwords::new(PASSWORD),
    );
    let started = Instant::now();
    engine.sync(&account_id()).await.unwrap();
    eprintln!("initial sync of {COUNT} messages: {:?}", started.elapsed());
    engine.shutdown().await;
    drop(engine);

    // Restarted with the server out of reach.
    let account = incoming_on(imap_account(server, "grace"), closed_port());
    let offline = self::engine(data.path(), account, Passwords::new(PASSWORD));
    assert!(offline.sync(&account_id()).await.is_err(), "no server");
    let listed = offline
        .messages_named(&account_id(), "INBOX", 0, COUNT + 1)
        .await
        .unwrap();
    assert_eq!(listed.len(), COUNT);
    assert_eq!(listed[0].subject.as_deref(), Some("Bulk 10000"));
    let oldest = listed.last().expect("messages");
    assert_eq!(oldest.subject.as_deref(), Some("Bulk 1"));
    let shown = offline.message(MessageId(oldest.id)).await.unwrap();
    assert!(
        shown
            .body_text
            .contains("Message 1 about topic1 and serial1."),
        "{shown:?}"
    );

    for (query, expected) in [
        ("serial4242", 1),
        ("topic7", 50),
        ("from:bob subject:bulk topic13", 50),
        ("lorem", 50),
        ("seri", 50),
    ] {
        // The budget holds for a warm cache: the same query run a second time, as the search
        // box reruns it while the user types on. The first run is reported, not held to it.
        let (cold, _) = timed_search(&offline, query).await;
        let (warm, hits) = timed_search(&offline, query).await;
        eprintln!("search {query:?}: {hits} hits, first run {cold:?}, warm {warm:?}");
        assert_eq!(hits, expected, "{query}");
        assert!(warm < SEARCH_BUDGET, "{query:?} took {warm:?} warm");
    }
    offline.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn html_mail_is_shown_as_text() {
    let server = mail::shared().await;
    let raw = "From: Shop <news@shop.example>\r\nTo: heidi@example.test\r\n\
               Subject: Only HTML\r\nMessage-ID: <html.heidi@example.test>\r\n\
               MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
               <html><head><style>p { color: red }</style><script>alert('x')</script></head>\
               <body><h1>Quarterly results</h1><p>Sales &amp; profits rose by 5&nbsp;%.<br>\
               See <a href=\"https://shop.example/q3\">the report</a>.</p>\
               <ul><li>First point</li><li>Second point</li></ul></body></html>\r\n";
    server.deliver("heidi", "INBOX", raw).await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "heidi"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();
    let id = MessageId(message(&engine, "INBOX", "Only HTML").await.id);
    let shown = engine.message(id).await.unwrap();

    let text = &shown.body_text;
    for expected in [
        "Quarterly results",
        "Sales & profits rose",
        "the report",
        "Second point",
    ] {
        assert!(text.contains(expected), "{expected:?} in {text:?}");
    }
    for leaked in ["<p>", "<br>", "&amp;", "alert(", "color: red"] {
        assert!(!text.contains(leaked), "{leaked:?} in {text:?}");
    }
    let html = shown
        .sanitized_html
        .as_deref()
        .expect("the HTML for the viewer");
    assert!(!html.contains("<script"), "{html}");
    // Found by the words of its text.
    let hits = engine.search("quarterly profits", 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn remote_images_on_this_machine_are_refused_without_a_connection() {
    let server = mail::shared().await;
    // A listener on loopback that counts who connects: nobody may.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&connections);
    let watcher = tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            counted.fetch_add(1, Ordering::SeqCst);
        }
    });
    let imaps = server.imaps;
    let raw = format!(
        "From: Shop <news@shop.example>\r\nTo: judy@example.test\r\nSubject: Images\r\n\
         Message-ID: <images.judy@example.test>\r\nMIME-Version: 1.0\r\n\
         Content-Type: text/html; charset=utf-8\r\n\r\n<p>Sale!</p>\
         <img src=\"https://127.0.0.1:{port}/a.png\" alt=\"A\">\
         <img src=\"http://localhost:{port}/b.png\" alt=\"B\">\
         <img src=\"https://[::1]:{port}/c.png\" alt=\"C\">\
         <img src=\"https://localhost:{imaps}/d.png\" alt=\"D\">\r\n"
    );
    server.deliver("judy", "INBOX", &raw).await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "judy"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();
    engine
        .set_remote_image_settings(RemoteImageSettings { allow_http: true })
        .await
        .unwrap();
    let id = MessageId(message(&engine, "INBOX", "Images").await.id);
    let blocked = engine.message(id).await.unwrap();
    assert_eq!(blocked.remote_images.state, RemoteImageState::Blocked);
    assert_eq!(blocked.remote_images.count, 4);

    let loaded = engine
        .load_remote_images(id, RemoteImageLoad::Once)
        .await
        .unwrap();
    assert_eq!(loaded.remote_images.state, RemoteImageState::Loaded);
    assert_eq!(loaded.remote_images.shown, 0, "{:?}", loaded.remote_images);
    let html = loaded.sanitized_html.as_deref().expect("HTML");
    for leaked in [port.to_string(), imaps.to_string()] {
        assert!(!html.contains(&leaked), "{leaked} in {html}");
    }
    assert_eq!(connections.load(Ordering::SeqCst), 0, "a fetch connected");
    watcher.abort();
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn a_flag_change_reaches_the_server_quickly_during_a_large_initial_sync() {
    const COUNT: usize = 3_000;
    let server = mail::shared().await;
    server
        .deliver_many(
            "ivan",
            "INBOX",
            Bulk {
                prefix: "Large",
                count: COUNT,
                padding: 20_000,
            },
        )
        .await;
    let data = TempDir::new().unwrap();
    let engine = Arc::new(engine(
        data.path(),
        imap_account(server, "ivan"),
        Passwords::new(PASSWORD),
    ));
    let syncing = Arc::clone(&engine);
    let started = Instant::now();
    let sync = tokio::spawn(async move { syncing.sync(&account_id()).await });

    // The newest mail comes first; flag it as soon as it is there.
    eventually("the first batch", Duration::from_mins(2), || async {
        // INBOX itself is stored with the first batch.
        engine
            .messages_named(&account_id(), "INBOX", 0, 1)
            .await
            .is_ok_and(|listed| !listed.is_empty())
    })
    .await;
    let first = messages(&engine, "INBOX").await.remove(0);
    let subject = first.subject.clone().expect("subject");
    let flagged = Instant::now();
    engine
        .set_flag(MessageId(first.id), "\\Flagged", true)
        .await
        .unwrap();
    eventually(
        "the flag on the server",
        Duration::from_secs(30),
        || async {
            server
                .flags("ivan", "INBOX", &subject)
                .await
                .contains("\\Flagged")
        },
    )
    .await;
    let took = flagged.elapsed();
    let still_syncing = !sync.is_finished();
    let stored = messages(&engine, "INBOX").await.len();
    sync.await.unwrap().unwrap();
    eprintln!(
        "flag on the server after {took:?} (sync still running: {still_syncing}, \
         {stored} stored then); whole sync {:?}",
        started.elapsed()
    );
    assert!(still_syncing, "the sync ended before the flag was replayed");
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert_eq!(inbox_count(&engine).await, COUNT);
    engine.shutdown().await;
}

/// A message to Ken from `from` with `subject`; `attachment` adds a PDF.
fn to_ken(from: &str, subject: &str, body: &str, attachment: bool) -> String {
    let id: String = subject
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let head = format!(
        "From: {from}\r\nTo: ken@example.test\r\nSubject: {subject}\r\n\
         Message-ID: <{id}.ken@example.test>\r\nMIME-Version: 1.0\r\n"
    );
    if attachment {
        format!(
            "{head}Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n--b\r\n\
             Content-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\
             Content-Disposition: attachment; filename=report.pdf\r\n\r\nJVBERi0xLjQK\r\n--b--\r\n"
        )
    } else {
        format!("{head}Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n")
    }
}

/// The subjects of the hits of `query` in `scope`, sorted.
async fn found(engine: &Engine<TlsConnector>, query: &str, scope: SearchScope) -> Vec<String> {
    let request = SearchRequest {
        query: query.to_owned(),
        scope,
        sort: SearchSort::Date,
        after: None,
        limit: 100,
    };
    let page = engine.search_page(&request).await.expect("search");
    let mut subjects: Vec<String> = page
        .messages
        .into_iter()
        .filter_map(|message| message.subject)
        .collect();
    subjects.sort();
    subjects
}

/// Ken's mail for the search test: four messages arriving today in INBOX and Reports, one on
/// 2026-11-30; Lunch is read and flagged, Annual report read.
async fn seed_searchable_mail(server: &MailServer) {
    let alice = "Alice <alice@example.org>";
    let bob = "Bob <bob@example.org>";
    server
        .doveadm("ken", &["mailbox", "create"], &["Reports"])
        .await;
    for (mailbox, raw) in [
        (
            "INBOX",
            to_ken(alice, "Quarterly report", "The budget numbers.", false),
        ),
        ("INBOX", to_ken(bob, "Lunch", "Pizza today?", false)),
        (
            "INBOX",
            to_ken(alice, "Report with file", "See the file.", true),
        ),
        (
            "Reports",
            to_ken(alice, "Annual report", "All of the year.", false),
        ),
    ] {
        server.deliver("ken", mailbox, &raw).await;
    }
    // Arrived on 2026-11-30, the others today (the date filters go by arrival).
    let old = Bulk {
        prefix: "Old report",
        count: 1,
        padding: 0,
    };
    server.deliver_many("ken", "Reports", old).await;
    for (flags, mailbox, subject) in [
        ("\\Seen \\Flagged", "INBOX", "Lunch"),
        ("\\Seen", "Reports", "Annual report"),
    ] {
        server
            .doveadm(
                "ken",
                &["flags", "add"],
                &[flags, "mailbox", mailbox, "subject", subject],
            )
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn search_filters_and_scopes_find_the_right_mail() {
    let server = mail::shared().await;
    seed_searchable_mail(server).await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "ken"),
        Passwords::new(PASSWORD),
    );
    engine.sync(&account_id()).await.unwrap();
    let inbox = engine.mailbox_named(&account_id(), "INBOX").await.unwrap();
    let everywhere = || SearchScope::Everywhere;

    let all_reports = [
        "Annual report",
        "Old report 1",
        "Quarterly report",
        "Report with file",
    ];
    assert_eq!(found(&engine, "report", everywhere()).await, all_reports);
    assert_eq!(
        found(&engine, "report", SearchScope::Account("it".to_owned())).await,
        all_reports
    );
    assert_eq!(
        found(&engine, "report", SearchScope::Mailbox(inbox.0)).await,
        ["Quarterly report", "Report with file"]
    );
    for (query, expected) in [
        ("budget", &["Quarterly report"][..]),
        ("from:alice has:attachment", &["Report with file"]),
        ("from:bob is:flagged", &["Lunch"]),
        ("subject:lunch", &["Lunch"]),
        (
            "is:unread report",
            &["Old report 1", "Quarterly report", "Report with file"],
        ),
        ("report before:2026-12-01", &["Old report 1"]),
        (
            "from:alice after:2026-12-01",
            &["Annual report", "Quarterly report", "Report with file"],
        ),
    ] {
        assert_eq!(
            found(&engine, query, everywhere()).await,
            expected,
            "{query}"
        );
    }
    engine.shutdown().await;
}

/// The subjects the IMAP servers find for `query` (stored mail only), sorted.
async fn found_on_server(engine: &Engine<TlsConnector>, query: &str) -> Vec<String> {
    let request = ServerSearchRequest {
        query: query.to_owned(),
        scope: SearchScope::Everywhere,
    };
    let result = engine.search_on_server(&request).await.expect("search");
    assert_eq!(result.failed, Vec::<String>::new(), "{query}");
    let mut subjects: Vec<String> = result
        .messages
        .into_iter()
        .filter_map(|message| message.subject)
        .collect();
    subjects.sort();
    subjects
}

/// How many of the account's messages are stored by their header only.
async fn headers_only(engine: &Engine<TlsConnector>) -> u64 {
    engine.storage().await.expect("storage")[0].headers_only
}

/// Nina's mail: a 28 KB plan and a greeting in UTF-8.
async fn seed_headers_only_mail(server: &MailServer) {
    let head = |subject: &str| {
        format!(
            "From: Alice <alice@example.org>\r\nTo: nina@example.test\r\nSubject: {subject}\r\n\
             Message-ID: <{subject}.nina@example.test>\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n"
        )
    };
    let plan = format!(
        "{}The zebra crossing plan.\r\n{}\r\n",
        head("Plan"),
        "padding line\r\n".repeat(2000)
    );
    server.deliver("nina", "INBOX", &plan).await;
    let greeting = format!("{}Viele Grüße aus Köln\r\n", head("Greeting"));
    server.deliver("nina", "INBOX", &greeting).await;
}

/// Free space drops the body of `id` (the only one over 10 KB); opened, it comes back.
async fn free_space_drops_the_body_again(engine: &Engine<TlsConnector>, id: MessageId) {
    let request = FreeSpaceRequest {
        account: account_id().to_string(),
        older_than_days: None,
        larger_than_kb: Some(10),
    };
    assert_eq!(
        engine
            .free_space_preview(&request)
            .await
            .expect("preview")
            .messages,
        1
    );
    assert_eq!(
        engine
            .free_space(&request)
            .await
            .expect("free space")
            .messages,
        1
    );
    assert_eq!(headers_only(engine).await, 2);
    assert_eq!(
        found(engine, "zebra", SearchScope::Everywhere).await,
        Vec::<String>::new()
    );
    let shown = engine.message(id).await.expect("fetched again");
    assert!(shown.body_text.contains("zebra crossing"), "{shown:?}");
}

/// Nina downloads headers only: Dovecot's UID SEARCH finds what only the bodies say (also
/// in UTF-8, sent as a literal), opening a message fetches its body, and Free space drops it
/// again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn headers_only_mail_is_searched_on_the_server_and_fetched_when_opened() {
    let server = mail::shared().await;
    seed_headers_only_mail(server).await;
    let data = TempDir::new().unwrap();
    let engine = engine(
        data.path(),
        imap_account(server, "nina"),
        Passwords::new(PASSWORD),
    );
    engine
        .set_download_options(DownloadOptions {
            account: account_id().to_string(),
            policy: DownloadPolicy {
                bodies: BodyDownload::Headers,
                ..DownloadPolicy::default()
            },
            folders: Vec::new(),
        })
        .await
        .unwrap();
    engine.sync(&account_id()).await.unwrap();

    assert_eq!(subjects(&engine, "INBOX").await, ["Greeting", "Plan"]);
    assert_eq!(headers_only(&engine).await, 2);
    assert_eq!(
        found(&engine, "zebra", SearchScope::Everywhere).await,
        Vec::<String>::new()
    );
    assert_eq!(found_on_server(&engine, "zebra").await, ["Plan"]);
    assert_eq!(found_on_server(&engine, "grüße").await, ["Greeting"]);
    assert_eq!(
        found_on_server(&engine, "from:alice subject:plan").await,
        ["Plan"]
    );

    let summary = message(&engine, "INBOX", "Plan").await;
    assert!(summary.size > 20_000, "the server's size: {summary:?}");
    let shown = engine.message(MessageId(summary.id)).await.unwrap();
    assert!(shown.body_text.contains("zebra crossing"), "{shown:?}");
    assert_eq!(headers_only(&engine).await, 1);
    assert_eq!(
        found(&engine, "zebra", SearchScope::Everywhere).await,
        ["Plan"]
    );

    free_space_drops_the_body_again(&engine, MessageId(summary.id)).await;
    engine.shutdown().await;
}
