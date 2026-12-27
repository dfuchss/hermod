use hermod_core::{AccountId, Flags, MailboxId, MessageId, ModSeq, Uid, UidValidity};
use hermod_store::{Envelope, Error, KeptMessages, NewMessage, Store, SyncState};
use std::path::Path;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn open_with_inbox() -> (TempDir, Store, MailboxId) {
    let data_dir = TempDir::new().expect("temp dir");
    let store = Store::open(data_dir.path()).expect("open store");
    let account = AccountId::new("private").expect("account id");
    store.upsert_account(&account).expect("upsert account");
    let inbox = store
        .upsert_mailbox(&account, "INBOX", Some('/'))
        .expect("upsert mailbox");
    (data_dir, store, inbox)
}

fn message<'a>(uid: u32, subject: &str, raw: &'a [u8], body_text: &'a str) -> NewMessage<'a> {
    NewMessage {
        uid: Uid(uid),
        flags: Flags::default(),
        internal_date: 1_700_000_000 + i64::from(uid),
        envelope: Envelope {
            subject: Some(subject.to_owned()),
            from: Some("Alice <alice@example.org>".to_owned()),
            to: Some("bob@example.org".to_owned()),
            message_id: Some(format!("<{uid}@example.org>")),
            ..Envelope::default()
        },
        raw,
        body_text,
        has_attachments: false,
    }
}

fn blob_count(data_dir: &Path) -> usize {
    std::fs::read_dir(data_dir.join("blobs"))
        .expect("blob dir")
        .map(|shard| {
            let shard = shard.expect("shard entry").path();
            std::fs::read_dir(shard).expect("shard dir").count()
        })
        .sum()
}

#[test]
fn message_round_trips() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let mut new_message = message(7, "Hello", b"Subject: Hello\r\n\r\nHi Bob", "Hi Bob");
    new_message.flags = ["\\Seen", "$Forwarded"].into_iter().collect();
    let id = store.insert_message(inbox, &new_message).unwrap();

    assert_eq!(store.raw_message(id).unwrap(), new_message.raw);
    let listed = store.list_messages(inbox, 0, 10).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    assert_eq!(listed[0].uid, Uid(7));
    assert_eq!(listed[0].flags, new_message.flags);
    assert_eq!(listed[0].size, new_message.raw.len() as u64);
    assert_eq!(listed[0].envelope, new_message.envelope);

    let flagged: Flags = ["\\Flagged"].into_iter().collect();
    store.update_flags(inbox, Uid(7), &flagged).unwrap();
    assert_eq!(store.list_messages(inbox, 0, 10).unwrap()[0].flags, flagged);
}

#[test]
fn damaged_blob_is_reported_as_missing() {
    let (data_dir, mut store, inbox) = open_with_inbox();
    let raw: &[u8] = b"Subject: Hello\r\n\r\nHi Bob";
    let id = store
        .insert_message(inbox, &message(1, "Hello", raw, "Hi Bob"))
        .unwrap();
    let hash = blake3::hash(raw).to_hex().to_string();
    let blob_path = data_dir
        .path()
        .join("blobs")
        .join(&hash[..2])
        .join(&hash[2..]);

    std::fs::write(&blob_path, b"Subject: Hel").unwrap();
    assert!(matches!(store.raw_message(id), Err(Error::MissingBlob(missing)) if missing == hash));

    std::fs::remove_file(&blob_path).unwrap();
    assert!(matches!(store.raw_message(id), Err(Error::MissingBlob(missing)) if missing == hash));
}

#[test]
fn messages_are_listed_newest_first_in_pages() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let messages: Vec<_> = (1..=5)
        .map(|uid| message(uid, "page", b"raw", ""))
        .collect();
    store.insert_messages(inbox, &messages).unwrap();

    let uids =
        |page: Vec<hermod_store::MessageSummary>| page.iter().map(|m| m.uid.0).collect::<Vec<_>>();
    assert_eq!(uids(store.list_messages(inbox, 0, 2).unwrap()), [5, 4]);
    assert_eq!(uids(store.list_messages(inbox, 2, 2).unwrap()), [3, 2]);
    assert_eq!(uids(store.list_messages(inbox, 4, 2).unwrap()), [1]);
}

#[test]
fn inserting_the_same_uid_twice_is_idempotent() {
    let (data_dir, mut store, inbox) = open_with_inbox();
    let first = store
        .insert_message(inbox, &message(1, "Once", b"raw", "body"))
        .unwrap();
    let second = store
        .insert_message(inbox, &message(1, "Once", b"raw", "body"))
        .unwrap();

    assert_eq!(first, second);
    assert_eq!(store.list_messages(inbox, 0, 10).unwrap().len(), 1);
    assert_eq!(store.search("once", 10).unwrap(), [first]);
    assert_eq!(blob_count(data_dir.path()), 1);
}

#[test]
fn uidvalidity_reset_keeps_blobs_until_gc() {
    let (data_dir, mut store, inbox) = open_with_inbox();
    let id = store
        .insert_message(inbox, &message(1, "Old", b"old raw", "old"))
        .unwrap();
    store
        .insert_message(inbox, &message(2, "Kept", b"kept raw", "kept"))
        .unwrap();
    store
        .record_sync_state(
            inbox,
            &SyncState {
                uid_validity: Some(UidValidity(1)),
                highest_modseq: Some(ModSeq(99)),
                uid_next: Some(Uid(3)),
                last_synced_at: Some(1_700_000_000),
            },
        )
        .unwrap();

    assert_eq!(store.reset_mailbox(inbox, UidValidity(2)).unwrap(), 2);
    assert_eq!(store.list_messages(inbox, 0, 10).unwrap(), Vec::new());
    assert_eq!(store.search("old", 10).unwrap(), Vec::new());
    assert!(store.raw_message(id).is_err());
    let state = store.sync_state(inbox).unwrap();
    assert_eq!(state.uid_validity, Some(UidValidity(2)));
    assert_eq!((state.highest_modseq, state.uid_next), (None, None));
    assert_eq!(blob_count(data_dir.path()), 2);

    // The server re-sends one of them under a new UID: its blob is re-used, the other is orphaned.
    store
        .insert_message(inbox, &message(10, "Kept", b"kept raw", "kept"))
        .unwrap();
    assert_eq!(store.gc_blobs().unwrap(), 1);
    assert_eq!(blob_count(data_dir.path()), 1);
    let kept = store.list_messages(inbox, 0, 10).unwrap()[0].id;
    assert_eq!(store.raw_message(kept).unwrap(), b"kept raw");
}

#[test]
fn schema_is_created_fresh_and_kept_on_reopen() {
    let data_dir = TempDir::new().unwrap();
    let account = AccountId::new("work").unwrap();
    let inbox = {
        let store = Store::open(data_dir.path()).unwrap();
        store.upsert_account(&account).unwrap();
        store.upsert_mailbox(&account, "INBOX", None).unwrap()
    };
    let reopened = Store::open(data_dir.path()).unwrap();
    assert_eq!(
        reopened.upsert_mailbox(&account, "INBOX", None).unwrap(),
        inbox
    );

    let connection = rusqlite::Connection::open(data_dir.path().join("index.sqlite")).unwrap();
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 8);
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode, "wal");
    for table in [
        "accounts",
        "mailboxes",
        "messages",
        "headers_only",
        "message_search",
        "operations",
        "outbox",
        "drafts",
        "dav_collections",
    ] {
        let count: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "table {table} missing");
    }
}

#[test]
fn search_takes_special_characters_literally() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let id = store
        .insert_message(
            inbox,
            &message(
                1,
                "Quarterly report",
                b"raw",
                "numbers: c++ \"draft\" NEAR end",
            ),
        )
        .unwrap();

    assert_eq!(store.search("quart", 10).unwrap(), [id]);
    assert_eq!(store.search("alice", 10).unwrap(), [id]);
    assert_eq!(store.search("REPORT draft", 10).unwrap(), [id]);
    assert_eq!(store.search("report missing", 10).unwrap(), Vec::new());
    for query in [
        "\"",
        "\"draft",
        "c++",
        "*",
        "-report",
        "report OR",
        "AND",
        "NEAR(a b)",
        "subject:report",
        "^report",
        "a'b",
        "(",
        "{x}",
        "",
        "   ",
        "über-straße",
        "\0",
    ] {
        assert!(store.search(query, 10).is_ok(), "query {query:?} failed");
    }
}

// Slow (one synced blob file per message): run with `cargo test --release -- --ignored`.
#[test]
#[ignore = "inserts 20k messages"]
fn all_unread_of_20k_unread_messages_is_fast() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let account = AccountId::new("private").unwrap();
    let mut mailboxes = vec![inbox];
    for n in 1..20 {
        let name = format!("Folder {n}");
        mailboxes.push(store.upsert_mailbox(&account, &name, Some('/')).unwrap());
    }
    let mut ids = Vec::new();
    for mailbox in &mailboxes {
        let messages: Vec<NewMessage<'_>> = (1..=1000)
            .map(|uid| message(uid, &format!("Message {uid}"), b"raw", "Text"))
            .collect();
        ids.extend(store.insert_messages(*mailbox, &messages).unwrap());
    }

    for key in [
        hermod_protocol::SortKey::Date,
        hermod_protocol::SortKey::Subject,
    ] {
        let sort = hermod_protocol::MessageSort {
            key,
            descending: true,
        };
        let started = Instant::now();
        let listed = store
            .unread_ids_across(
                &mailboxes,
                sort,
                &hermod_protocol::MessageFilter::default(),
                KeptMessages {
                    listed: &ids,
                    selected: &[],
                },
            )
            .unwrap();
        let elapsed = started.elapsed();
        println!("listed 20k unread messages by {key:?} in {elapsed:?}");
        assert_eq!(listed.len(), 20_000);
        assert!(
            elapsed < Duration::from_millis(500),
            "the list took {elapsed:?}"
        );
    }
}

// Slow (one synced blob file per message): run with `cargo test --release -- --ignored`.
#[test]
#[ignore = "inserts 10k messages, takes ~40 s"]
fn search_in_10k_messages_is_fast() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let words = [
        "invoice", "meeting", "holiday", "project", "release", "budget", "travel",
    ];
    let raws: Vec<String> = (0..10_000)
        .map(|n| format!("Subject: Message {n}\r\n\r\nBody {n}"))
        .collect();
    let bodies: Vec<String> = (0..10_000)
        .map(|n| {
            format!(
                "{} notes about the {} with number {n}",
                words[n % 7],
                words[(n / 7) % 7]
            )
        })
        .collect();
    let messages: Vec<NewMessage<'_>> = (0..10_000)
        .map(|n| {
            let subject = format!("{} update {n}", words[(n / 3) % 7]);
            message(
                u32::try_from(n).unwrap() + 1,
                &subject,
                raws[n].as_bytes(),
                &bodies[n],
            )
        })
        .collect();
    let insert_started = Instant::now();
    for chunk in messages.chunks(500) {
        store.insert_messages(inbox, chunk).unwrap();
    }
    println!("inserted 10k messages in {:?}", insert_started.elapsed());

    let search_started = Instant::now();
    let hits = store.search("invoice meet", 50).unwrap();
    let elapsed = search_started.elapsed();
    println!("searched 10k messages in {elapsed:?}");
    assert_eq!(hits.len(), 50);
    assert!(
        elapsed < Duration::from_millis(100),
        "search took {elapsed:?}"
    );
}

#[test]
fn expunged_messages_leave_index_and_search_but_keep_blobs() {
    let (data_dir, mut store, inbox) = open_with_inbox();
    let messages = [
        message(1, "keep", b"raw one", "alpha"),
        message(2, "drop", b"raw two", "alpha"),
    ];
    let ids = store.insert_messages(inbox, &messages).unwrap();

    assert_eq!(store.remove_messages(inbox, &[Uid(2), Uid(99)]).unwrap(), 1);

    assert_eq!(store.search("alpha", 10).unwrap(), [ids[0]]);
    let flags = store.message_flags(inbox).unwrap();
    assert_eq!(flags.keys().copied().collect::<Vec<_>>(), [Uid(1)]);
    assert_eq!(blob_count(data_dir.path()), 2);
    assert_eq!(store.gc_blobs().unwrap(), 1);
}

#[test]
fn mailboxes_are_listed_with_message_counts() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let account = AccountId::new("private").unwrap();
    let archive = store.upsert_mailbox(&account, "Archive", None).unwrap();
    store
        .insert_message(inbox, &message(1, "one", b"raw", ""))
        .unwrap();
    let mut read = message(2, "two", b"raw two", "");
    read.flags = ["$Forwarded", "\\Seen"].into_iter().collect();
    store.insert_message(inbox, &read).unwrap();

    let mailboxes = store.mailboxes(&account).unwrap();
    let listed: Vec<_> = mailboxes
        .iter()
        .map(|mailbox| {
            (
                mailbox.id,
                mailbox.name.as_str(),
                mailbox.message_count,
                mailbox.unread_count,
            )
        })
        .collect();
    assert_eq!(listed, [(archive, "Archive", 0, 0), (inbox, "INBOX", 2, 1)]);
    assert_eq!(mailboxes[1].delimiter.as_deref(), Some("/"));
}

#[test]
fn damaged_blob_is_restored_and_located() {
    let (data_dir, mut store, inbox) = open_with_inbox();
    let raw: &[u8] = b"Subject: Hello\r\n\r\nHi Bob";
    let id = store
        .insert_message(inbox, &message(4, "Hello", raw, "Hi Bob"))
        .unwrap();
    let hash = blake3::hash(raw).to_hex().to_string();
    let blob_path = data_dir
        .path()
        .join("blobs")
        .join(&hash[..2])
        .join(&hash[2..]);
    std::fs::write(&blob_path, b"Subject: Hel").unwrap();

    let location = store.message_location(id).unwrap();
    assert_eq!(location.account, AccountId::new("private").unwrap());
    assert_eq!((location.mailbox, location.uid), (inbox, Uid(4)));
    assert_eq!(location.mailbox_name, "INBOX");

    store.restore_blob(id, raw).unwrap();
    assert_eq!(store.raw_message(id).unwrap(), raw);
    assert_eq!(store.message_summary(id).unwrap().uid, Uid(4));

    // The server sent other bytes this time: the old blob is collected, the new one kept.
    let refetched: &[u8] = b"Subject: Hello\r\n\r\nHi Bob\r\n";
    store.restore_blob(id, refetched).unwrap();
    assert_eq!(store.gc_blobs().unwrap(), 1);
    assert!(!blob_path.exists());
    assert_eq!(store.raw_message(id).unwrap(), refetched);
}

#[test]
fn hidden_messages_are_neither_listed_nor_found() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let id = store
        .insert_message(
            inbox,
            &message(1, "Hidden", b"Subject: Hidden\r\n\r\nx", "needle"),
        )
        .unwrap();
    let shown = store
        .insert_message(
            inbox,
            &message(2, "Shown", b"Subject: Shown\r\n\r\ny", "needle"),
        )
        .unwrap();
    store.set_hidden(id, true).unwrap();
    assert_eq!(store.listed_place(id).unwrap(), None, "gone for a reader");
    assert!(store.listed_place(shown).unwrap().is_some());
    assert_eq!(store.list_messages(inbox, 0, 10).unwrap().len(), 1);
    assert_eq!(store.search("needle", 10).unwrap(), [shown]);
    let account = AccountId::new("private").unwrap();
    assert_eq!(store.mailboxes(&account).unwrap()[0].message_count, 1);
    // The sync still sees it, so it is not downloaded again.
    assert_eq!(store.message_flags(inbox).unwrap().len(), 2);

    store.set_hidden(id, false).unwrap();
    let mut found = store.search("needle", 10).unwrap();
    found.sort_unstable_by_key(|id| id.0);
    assert_eq!(found, [id, shown]);
}

#[test]
fn pending_move_lists_the_message_in_the_target_only() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let account = AccountId::new("private").unwrap();
    let archive = store
        .upsert_mailbox(&account, "Archive", Some('/'))
        .unwrap();
    let id = store
        .insert_message(
            inbox,
            &message(3, "Moving", b"Subject: Moving\r\n\r\nx", "x"),
        )
        .unwrap();

    assert_eq!(
        store.listed_place(id).unwrap().map(|(at, _)| at),
        Some(inbox)
    );
    store.set_pending_mailbox(id, Some(archive)).unwrap();
    assert_eq!(
        store.listed_place(id).unwrap().map(|(at, _)| at),
        Some(archive)
    );

    assert_eq!(store.list_messages(inbox, 0, 10).unwrap(), []);
    assert_eq!(store.list_messages(archive, 0, 10).unwrap()[0].id, id);
    let counts: Vec<u64> = store
        .mailboxes(&account)
        .unwrap()
        .iter()
        .map(|mailbox| mailbox.message_count)
        .collect();
    assert_eq!(counts, [1, 0]);
    // The sync of the source still sees it under its old UID.
    assert_eq!(store.message_id_of(inbox, Uid(3)).unwrap(), Some(id));
    assert_eq!(
        store.message_state(id).unwrap().pending_mailbox,
        Some(archive)
    );

    store.relocate_message(id, archive, Uid(7)).unwrap();
    assert_eq!(store.message_state(id).unwrap().pending_mailbox, None);
    assert_eq!(store.list_messages(archive, 0, 10).unwrap()[0].uid, Uid(7));

    store.set_pending_mailbox(id, Some(inbox)).unwrap();
    store.set_pending_mailbox(id, None).unwrap();
    assert_eq!(store.list_messages(archive, 0, 10).unwrap()[0].id, id);
}

#[test]
fn relocated_message_keeps_its_row_in_the_target() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let account = AccountId::new("private").unwrap();
    let trash = store.upsert_mailbox(&account, "Trash", Some('/')).unwrap();
    store.set_special_use(trash, Some("\\Trash")).unwrap();
    let id = store
        .insert_message(inbox, &message(4, "Moved", b"Subject: Moved\r\n\r\nx", "x"))
        .unwrap();
    store.set_hidden(id, true).unwrap();

    store.relocate_message(id, trash, Uid(9)).unwrap();

    assert_eq!(store.list_messages(inbox, 0, 10).unwrap(), []);
    assert_eq!(store.list_messages(trash, 0, 10).unwrap()[0].id, id);
    assert_eq!(store.message_id_of(trash, Uid(9)).unwrap(), Some(id));
    let mailboxes = store.mailboxes(&account).unwrap();
    assert_eq!(mailboxes[1].special_use.as_deref(), Some("\\Trash"));
}

#[test]
fn message_state_knows_the_larger_modseq() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let id = store
        .insert_message(inbox, &message(2, "State", b"Subject: State\r\n\r\nx", "x"))
        .unwrap();
    assert_eq!(store.message_state(id).unwrap().known_modseq, None);
    let state = SyncState {
        uid_validity: Some(UidValidity(7)),
        highest_modseq: Some(ModSeq(50)),
        ..SyncState::default()
    };
    store.record_sync_state(inbox, &state).unwrap();
    assert_eq!(
        store.message_state(id).unwrap().known_modseq,
        Some(ModSeq(50))
    );

    let seen: Flags = ["\\Seen"].into_iter().collect();
    store
        .record_stored_flags(inbox, Uid(2), &seen, Some(ModSeq(80)))
        .unwrap();
    let message_state = store.message_state(id).unwrap();
    assert_eq!(message_state.known_modseq, Some(ModSeq(80)));
    assert_eq!(message_state.flags, seen);
    assert_eq!(message_state.uid_validity, Some(UidValidity(7)));
    assert_eq!(message_state.location.uid, Uid(2));
}

#[test]
fn attachment_marker_is_listed() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let mut with_attachment = message(1, "report", b"raw one", "");
    with_attachment.has_attachments = true;
    store
        .insert_messages(
            inbox,
            &[with_attachment, message(2, "chat", b"raw two", "")],
        )
        .unwrap();

    let listed = store.list_messages(inbox, 0, 10).unwrap();

    let marked: Vec<(u32, bool)> = listed
        .iter()
        .map(|summary| (summary.uid.0, summary.has_attachments))
        .collect();
    assert_eq!(marked, [(2, false), (1, true)]);
    assert!(store.message_summary(listed[1].id).unwrap().has_attachments);
}

#[test]
fn ids_are_never_reused() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let first = store
        .insert_message(inbox, &message(1, "first", b"raw one", ""))
        .unwrap();
    store.remove_message(first).unwrap();
    let second = store
        .insert_message(inbox, &message(2, "second", b"raw two", ""))
        .unwrap();
    assert!(second.0 > first.0);

    let account = AccountId::new("private").unwrap();
    let flags = hermod_store::NewOperation {
        kind: "flags",
        target: None,
        payload: "{}",
        not_before: 0,
    };
    let batch = store.new_batch().unwrap();
    let queued = store.enqueue_operation(&account, batch, &flags).unwrap();
    store.remove_operation(queued).unwrap();
    assert!(store.enqueue_operation(&account, batch, &flags).unwrap() > queued);
    assert!(store.new_batch().unwrap() > batch);
}

#[test]
fn a_second_process_cannot_open_the_store() {
    let data_dir = TempDir::new().expect("temp dir");
    let store = Store::open(data_dir.path()).expect("open");

    // flock is per open file, so a second open in this process stands in for another process.
    assert!(matches!(
        Store::open(data_dir.path()),
        Err(hermod_store::Error::InUse(path)) if path == data_dir.path()
    ));

    drop(store);
    assert!(Store::open(data_dir.path()).is_ok());
}

/// A child process forked while the store was open shares its lock until it runs its program:
/// reopening right after closing must not take that for another Hermod.
#[cfg(unix)]
#[test]
fn a_store_reopens_while_other_threads_start_processes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = Arc::new(AtomicBool::new(false));
    let spawner = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = std::process::Command::new("true").status();
            }
        })
    };
    let data_dir = TempDir::new().expect("temp dir");
    let reopened = (0..100).all(|_| Store::open(data_dir.path()).is_ok());
    stop.store(true, Ordering::Relaxed);
    spawner.join().expect("spawner");
    assert!(reopened);
}

#[test]
fn routine_blob_collection_checks_candidates_and_the_sweep_everything() {
    let (data_dir, mut store, inbox) = open_with_inbox();
    store
        .insert_messages(
            inbox,
            &[
                message(1, "kept", b"raw kept", "kept"),
                message(2, "gone", b"raw gone", "gone"),
            ],
        )
        .unwrap();
    // A blob a crash left without its row: no deletion made it a candidate.
    let shard = data_dir.path().join("blobs/00");
    std::fs::create_dir_all(&shard).unwrap();
    std::fs::write(shard.join("orphan"), b"orphan").unwrap();
    assert_eq!(store.remove_messages(inbox, &[Uid(2)]).unwrap(), 1);

    assert_eq!(store.gc_blobs().unwrap(), 1, "the deleted message's blob");
    assert_eq!(store.gc_blobs().unwrap(), 0, "candidates are checked once");
    assert_eq!(blob_count(data_dir.path()), 2);
    assert_eq!(store.sweep_blobs().unwrap(), 1, "the orphan");
    assert_eq!(blob_count(data_dir.path()), 1);
    let kept = store.list_messages(inbox, 0, 10).unwrap()[0].id;
    assert_eq!(store.raw_message(kept).unwrap(), b"raw kept");
}

#[test]
fn unread_counts_follow_the_seen_flag() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    store
        .insert_messages(
            inbox,
            &[
                message(1, "one", b"raw one", "one"),
                message(2, "two", b"raw two", "two"),
            ],
        )
        .unwrap();
    let account = AccountId::new("private").unwrap();
    let counts = |store: &Store| {
        let mailbox = &store.mailboxes(&account).unwrap()[0];
        (mailbox.message_count, mailbox.unread_count)
    };
    assert_eq!(counts(&store), (2, 2));
    let seen: Flags = ["\\seen".to_owned()].into_iter().collect();
    store.update_flags(inbox, Uid(1), &seen).unwrap();
    assert_eq!(counts(&store), (2, 1), "matched case-insensitively");
}

/// Queued changes name mailboxes by id: one deleted on the server must not hand its id to a
/// mailbox created later, where a queued move to it would then land.
#[test]
fn a_deleted_mailbox_id_is_never_reused() {
    let (_data_dir, mut store, _inbox) = open_with_inbox();
    let account = AccountId::new("private").expect("account id");
    let archive = store
        .upsert_mailbox(&account, "Archive", Some('/'))
        .expect("upsert mailbox");
    store
        .remove_mailboxes_except(&account, &["INBOX".to_owned()])
        .expect("remove mailbox");
    let other = store
        .upsert_mailbox(&account, "Other", Some('/'))
        .expect("upsert mailbox");
    assert_ne!(other, archive);
}

/// The store's directories and files are the user's alone, also those of a store made with
/// looser permissions.
#[cfg(unix)]
#[test]
fn the_store_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| {
        std::fs::metadata(path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
            .permissions()
            .mode()
            & 0o777
    };
    let set_mode = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    let parent = TempDir::new().expect("temp dir");
    let data_dir = parent.path().join("store");
    let shard = |data_dir: &Path| {
        std::fs::read_dir(data_dir.join("blobs"))
            .expect("blob dir")
            .next()
            .expect("a shard")
            .expect("shard entry")
            .path()
    };
    let check = |data_dir: &Path| {
        for directory in [data_dir.to_owned(), data_dir.join("blobs"), shard(data_dir)] {
            assert_eq!(mode(&directory), 0o700, "{}", directory.display());
        }
        for file in ["index.sqlite", "index.sqlite-wal", "hermod.lock"] {
            assert_eq!(mode(&data_dir.join(file)), 0o600, "{file}");
        }
    };
    let account = AccountId::new("private").expect("account id");
    let store_one = |uid: u32| {
        let mut store = Store::open(&data_dir).expect("open store");
        store.upsert_account(&account).expect("upsert account");
        let inbox = store
            .upsert_mailbox(&account, "INBOX", Some('/'))
            .expect("upsert mailbox");
        let raw = format!("Subject: {uid}\r\n\r\nHi");
        store
            .insert_message(inbox, &message(uid, "Hi", raw.as_bytes(), "Hi"))
            .expect("insert");
        store
    };

    let store = store_one(1);
    check(&data_dir);
    drop(store);

    // A store from before: everything readable by others.
    for directory in [data_dir.clone(), data_dir.join("blobs"), shard(&data_dir)] {
        set_mode(&directory, 0o755);
    }
    for entry in std::fs::read_dir(&data_dir).expect("data dir") {
        let path = entry.expect("entry").path();
        if path.is_file() {
            set_mode(&path, 0o644);
        }
    }
    let store = store_one(2);
    check(&data_dir);
    drop(store);
}

/// The words of a removed message stay in the segments of the contentless search index until
/// they are merged; purging the index takes them out of the database file.
#[test]
fn purging_the_search_index_takes_removed_words_off_disk() {
    let (data_dir, mut store, inbox) = open_with_inbox();
    let database = data_dir.path().join("index.sqlite");
    let in_file = |word: &str| {
        let bytes = std::fs::read(&database).expect("database");
        bytes
            .windows(word.len())
            .any(|window| window == word.as_bytes())
    };
    store
        .insert_message(inbox, &message(1, "kept", b"x", "ordinary words stay"))
        .expect("insert");
    let removed = store
        .insert_message(inbox, &message(2, "gone", b"y", "qqxjvzkplaintext"))
        .expect("insert");
    store.remove_message(removed).expect("remove");
    store.scrub_wal().expect("scrub");
    assert!(in_file("qqxjvzkplaintext"), "the case this guards against");

    store.purge_search_index().expect("purge");
    store.scrub_wal().expect("scrub");

    assert!(!in_file("qqxjvzkplaintext"));
    assert!(in_file("ordinary"));
}

/// Five messages to sort, by uid: (arrival, sender, subject, flags).
fn sortable() -> Vec<NewMessage<'static>> {
    let messages: [(i64, &str, Option<&str>, &[&str]); 5] = [
        (100, "Émile <emile@example.org>", Some("Re: beta"), &[]),
        (
            200,
            "anna <anna@example.org>",
            Some("Alpha"),
            &["\\Seen", "\\Flagged"],
        ),
        (
            300,
            "\"Zed, Zoe\" <zoe@example.org>",
            Some("AW: alpha"),
            &["\\Seen"],
        ),
        (300, "<bob@example.org>", Some("Gamma"), &["\\Flagged"]),
        (50, "Anna <other@example.org>", None, &["\\Seen"]),
    ];
    messages
        .into_iter()
        .zip(1..)
        .map(|((date, from, subject, flags), uid)| {
            let mut new = message(uid, "", b"raw", "");
            new.internal_date = date;
            new.envelope.from = Some(from.to_owned());
            new.envelope.subject = subject.map(str::to_owned);
            new.flags = flags.iter().copied().collect();
            new
        })
        .collect()
}

/// Every key either way; equal keys newest first, then by id (the later of two at 300 first).
#[test]
fn the_list_order_follows_every_sort_key_and_breaks_ties_by_date_then_id() {
    use hermod_protocol::{MessageFilter, MessageSort, SortKey};
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let ids = store.insert_messages(inbox, &sortable()).unwrap();
    let order = |key, descending| {
        let listed = store
            .listed_message_ids(
                inbox,
                MessageSort { key, descending },
                &MessageFilter::default(),
                &[],
            )
            .unwrap();
        listed
            .iter()
            .map(|id| ids.iter().position(|known| known == id).unwrap() + 1)
            .collect::<Vec<_>>()
    };
    assert_eq!(order(SortKey::Date, true), [4, 3, 2, 1, 5]);
    assert_eq!(order(SortKey::Date, false), [5, 1, 2, 3, 4]);
    // Names before addresses' local parts, without case or accents; Anna twice, newest first.
    assert_eq!(order(SortKey::From, false), [2, 5, 4, 1, 3]);
    assert_eq!(order(SortKey::From, true), [3, 1, 4, 2, 5]);
    // Without `Re:` and `AW:`; no subject first from A to Z.
    assert_eq!(order(SortKey::Subject, false), [5, 3, 2, 1, 4]);
    assert_eq!(order(SortKey::Subject, true), [4, 1, 3, 2, 5]);
    // The default is the list's order of old: newest first, as the pages list it.
    let pages: Vec<_> = store
        .list_messages(inbox, 0, 10)
        .unwrap()
        .iter()
        .map(|summary| summary.id)
        .collect();
    assert_eq!(
        store
            .listed_message_ids(
                inbox,
                MessageSort::default(),
                &MessageFilter::default(),
                &[]
            )
            .unwrap(),
        pages
    );

    store.set_hidden(ids[0], true).unwrap();
    for key in SortKey::ALL {
        let listed = store
            .listed_message_ids(
                inbox,
                MessageSort {
                    key,
                    descending: false,
                },
                &MessageFilter::default(),
                &[],
            )
            .unwrap();
        assert_eq!(listed.len(), 4, "{key:?}");
        assert!(!listed.contains(&ids[0]), "{key:?}");
    }
}

/// [`sortable`] with recipients and attachments: (recipients, has attachments) by uid.
fn sortable_with_recipients() -> Vec<NewMessage<'static>> {
    let more: [(Option<&str>, bool); 5] = [
        (Some("Xavier <x@example.org>, Ann <a@example.org>"), true),
        (Some("\"Berg, Ida\" <ida@example.org>"), true),
        (Some("<carl@example.org>"), false),
        (None, true),
        (Some("Émma <emma@example.org>"), false),
    ];
    sortable()
        .into_iter()
        .zip(more)
        .map(|(mut new, (to, has_attachments))| {
            new.envelope.to = to.map(str::to_owned);
            new.has_attachments = has_attachments;
            new
        })
        .collect()
}

/// The positions (from 1) in `ids` of what the inbox lists by `sort` and `filter`, keeping
/// `keep`.
fn listed_positions(
    store: &Store,
    inbox: MailboxId,
    ids: &[MessageId],
    (sort, filter): (
        hermod_protocol::MessageSort,
        &hermod_protocol::MessageFilter,
    ),
    keep: &[MessageId],
) -> Vec<usize> {
    store
        .listed_message_ids(inbox, sort, filter, keep)
        .expect("listed ids")
        .iter()
        .map(|id| {
            ids.iter()
                .position(|known| known == id)
                .expect("a known id")
                + 1
        })
        .collect()
}

/// By the first recipient's name, else address; no recipient first from A to Z.
#[test]
fn the_list_sorts_by_recipient() {
    use hermod_protocol::{MessageFilter, MessageSort, SortKey};
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let ids = store
        .insert_messages(inbox, &sortable_with_recipients())
        .unwrap();
    let by_to = |descending| {
        let sort = MessageSort {
            key: SortKey::To,
            descending,
        };
        listed_positions(&store, inbox, &ids, (sort, &MessageFilter::default()), &[])
    };
    assert_eq!(by_to(false), [4, 2, 3, 5, 1]);
    assert_eq!(by_to(true), [1, 5, 3, 2, 4]);
}

/// Each filter alone and together (all must hold), in any order; kept messages stay whatever
/// the filter, but only where they are listed.
#[test]
fn filters_list_only_the_unread_flagged_or_with_attachments() {
    use hermod_protocol::{MessageFilter, MessageSort, SortKey};
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let ids = store
        .insert_messages(inbox, &sortable_with_recipients())
        .unwrap();
    let newest = MessageSort::default();
    let filter = |unread, flagged, attachments| MessageFilter {
        unread,
        flagged,
        attachments,
        ..MessageFilter::default()
    };
    let listed = |sort, filter, keep: &[MessageId]| {
        listed_positions(&store, inbox, &ids, (sort, &filter), keep)
    };
    assert_eq!(
        listed(newest, filter(false, false, false), &[]),
        [4, 3, 2, 1, 5]
    );
    assert_eq!(listed(newest, filter(true, false, false), &[]), [4, 1]);
    assert_eq!(listed(newest, filter(false, true, false), &[]), [4, 2]);
    assert_eq!(listed(newest, filter(false, false, true), &[]), [4, 2, 1]);
    assert_eq!(listed(newest, filter(true, true, false), &[]), [4]);
    assert_eq!(listed(newest, filter(true, false, true), &[]), [4, 1]);
    assert_eq!(listed(newest, filter(false, true, true), &[]), [4, 2]);
    assert_eq!(listed(newest, filter(true, true, true), &[]), [4]);
    let by_subject = newest.choose(SortKey::Subject);
    assert_eq!(listed(by_subject, filter(true, false, false), &[]), [1, 4]);
    let by_to = newest.choose(SortKey::To);
    assert_eq!(listed(by_to, filter(false, true, false), &[]), [4, 2]);
    assert_eq!(
        listed(
            newest.choose(SortKey::Date),
            filter(false, false, true),
            &[]
        ),
        [1, 2, 4]
    );

    // A read message kept in the list of the unread, in its place.
    let unread = filter(true, false, false);
    assert_eq!(listed(newest, unread.clone(), &[ids[2]]), [4, 3, 1]);
    assert_eq!(
        listed(by_subject, unread.clone(), &[ids[2], ids[0]]),
        [3, 1, 4]
    );
    // Kept, but deleted or listed elsewhere: gone all the same.
    store.set_hidden(ids[2], true).unwrap();
    assert_eq!(listed(newest, unread, &[ids[2], MessageId(9_999)]), [4, 1]);
}

/// Two accounts' mail: 1 to 5 in the first one's INBOX (1 and 4 unread), 6 and 7 in the other's
/// (6 unread), 8 (unread) in the other's Junk, which no list asks for.
struct TwoInboxes {
    _data_dir: TempDir,
    store: Store,
    inboxes: [MailboxId; 2],
    junk: MailboxId,
    ids: Vec<MessageId>,
}

impl TwoInboxes {
    fn new() -> Self {
        let (data_dir, mut store, inbox) = open_with_inbox();
        let other = AccountId::new("other").expect("account id");
        store.upsert_account(&other).expect("upsert account");
        let elsewhere = store
            .upsert_mailbox(&other, "INBOX", Some('/'))
            .expect("upsert mailbox");
        let junk = store
            .upsert_mailbox(&other, "Junk", Some('/'))
            .expect("upsert mailbox");
        let more = |uid, date, subject: &str, flags: &[&str]| {
            let mut new = message(uid, subject, b"raw", "");
            new.internal_date = date;
            new.envelope.from = Some("Carla <carla@example.org>".to_owned());
            new.flags = flags.iter().copied().collect();
            new
        };
        let mut ids = Vec::new();
        for (mailbox, messages) in [
            (inbox, sortable_with_recipients()),
            (
                elsewhere,
                vec![
                    more(1, 200, "Beta blockers", &[]),
                    more(2, 400, "Delta", &["\\Seen"]),
                ],
            ),
            (junk, vec![more(1, 500, "Spam", &[])]),
        ] {
            ids.extend(store.insert_messages(mailbox, &messages).expect("insert"));
        }
        Self {
            _data_dir: data_dir,
            store,
            inboxes: [inbox, elsewhere],
            junk,
            ids,
        }
    }

    /// The numbers of the unread listed in the INBOXes, and of the read ones of `keep`, the
    /// first of which is the selected one.
    fn listed(
        &self,
        sort: hermod_protocol::MessageSort,
        filter: &hermod_protocol::MessageFilter,
        keep: &[MessageId],
    ) -> Vec<usize> {
        let keep = KeptMessages {
            listed: keep,
            selected: &keep[..keep.len().min(1)],
        };
        self.store
            .unread_ids_across(&self.inboxes, sort, filter, keep)
            .expect("list the unread")
            .iter()
            .map(|id| {
                self.ids
                    .iter()
                    .position(|known| known == id)
                    .expect("a listed id")
                    + 1
            })
            .collect()
    }

    /// Read ones to keep, unread ones too, one of Junk and one that is gone.
    fn keep(&self) -> [MessageId; 5] {
        let ids = &self.ids;
        [ids[6], ids[1], ids[3], ids[7], MessageId(9_999)]
    }
}

/// The unread of two accounts as one list, in every order.
#[test]
fn the_unread_of_several_mailboxes_are_one_list() {
    use hermod_protocol::{MessageFilter, MessageSort, SortKey};
    let mail = TwoInboxes::new();
    let newest = MessageSort::default();
    let listed = |sort| mail.listed(sort, &MessageFilter::default(), &[]);
    assert_eq!(listed(newest), [4, 6, 1]);
    assert_eq!(listed(newest.choose(SortKey::Date)), [1, 6, 4]);
    // Émile, bob@, Carla by name; beta, Beta blockers, Gamma by subject.
    assert_eq!(listed(newest.choose(SortKey::From)), [4, 6, 1]);
    assert_eq!(listed(newest.choose(SortKey::Subject)), [1, 6, 4]);
    let none = mail.store.unread_ids_across(
        &[],
        newest,
        &MessageFilter::default(),
        KeptMessages::default(),
    );
    assert_eq!(none.unwrap(), []);
}

/// Read by now but kept, each is in its place and once; what is gone from the mailboxes is not.
#[test]
fn a_list_of_the_unread_keeps_the_read_ones_it_is_given() {
    use hermod_protocol::{MessageFilter, MessageSort};
    let mail = TwoInboxes::new();
    let (newest, all, keep) = (
        MessageSort::default(),
        MessageFilter::default(),
        mail.keep(),
    );
    assert_eq!(mail.listed(newest, &all, &keep), [7, 4, 6, 2, 1]);
    // The other marks and the text narrow it; a kept one still needs the text.
    let flagged = MessageFilter {
        flagged: true,
        ..MessageFilter::default()
    };
    assert_eq!(mail.listed(newest, &flagged, &[]), [4]);
    // Of the kept ones 2 is flagged; 7 is not, but selected.
    assert_eq!(mail.listed(newest, &flagged, &keep), [7, 4, 2]);
    assert_eq!(mail.listed(newest, &quick_filter("beta"), &keep), [6, 1]);
    // Deleted here, or moved to a mailbox not asked for: gone, kept or not.
    mail.store.set_hidden(mail.ids[3], true).unwrap();
    mail.store
        .set_pending_mailbox(mail.ids[6], Some(mail.junk))
        .unwrap();
    assert_eq!(mail.listed(newest, &all, &keep), [6, 2, 1]);
}

/// The messages of [`sortable_with_recipients`] in an inbox, for the quick filter's tests.
struct QuickFilterInbox {
    _data_dir: TempDir,
    store: Store,
    inbox: MailboxId,
    ids: Vec<MessageId>,
}

impl QuickFilterInbox {
    fn new() -> Self {
        let (data_dir, mut store, inbox) = open_with_inbox();
        let ids = store
            .insert_messages(inbox, &sortable_with_recipients())
            .expect("insert the messages");
        Self {
            _data_dir: data_dir,
            store,
            inbox,
            ids,
        }
    }

    /// The positions (from 1) of what the inbox lists by `sort` and `filter`, keeping `keep`.
    fn listed(
        &self,
        sort: hermod_protocol::MessageSort,
        filter: &hermod_protocol::MessageFilter,
        keep: &[MessageId],
    ) -> Vec<usize> {
        listed_positions(&self.store, self.inbox, &self.ids, (sort, filter), keep)
    }

    /// The positions of what the quick filter's `text` alone lists, newest first.
    fn matching(&self, text: &str) -> Vec<usize> {
        self.listed(
            hermod_protocol::MessageSort::default(),
            &quick_filter(text),
            &[],
        )
    }
}

/// A filter with the quick filter's `text` only.
fn quick_filter(text: &str) -> hermod_protocol::MessageFilter {
    hermod_protocol::MessageFilter {
        text: text.to_owned(),
        ..hermod_protocol::MessageFilter::default()
    }
}

/// Every word starts a word of the subject, the sender or the recipients, without case or
/// accents.
#[test]
fn the_quick_filter_matches_prefixes_in_subject_sender_and_recipients() {
    let listed = QuickFilterInbox::new();
    // In the subject, as a prefix, without case.
    assert_eq!(listed.matching("alpha"), [3, 2]);
    assert_eq!(listed.matching("ALP"), [3, 2]);
    // In the sender (anna, Anna) and the recipients (Ann).
    assert_eq!(listed.matching("ann"), [2, 1, 5]);
    // Without accents either way.
    assert_eq!(listed.matching("emile"), [1]);
    assert_eq!(listed.matching("ÉMMA"), [5]);
}

/// Every word must match, anywhere among the three; without a letter or digit the text lists
/// the whole folder.
#[test]
fn the_quick_filter_needs_every_word_and_ignores_blank_text() {
    let listed = QuickFilterInbox::new();
    assert_eq!(listed.matching("ann alpha"), [2]);
    assert_eq!(listed.matching("  ann   beta "), [1]);
    for blank in ["", "   ", "\"", "*", " - ^ "] {
        assert_eq!(listed.matching(blank), [4, 3, 2, 1, 5], "{blank:?}");
    }
}

/// With the marks both must hold; a kept message still needs the text.
#[test]
fn the_quick_filter_combines_with_the_marks_and_the_kept_messages() {
    let listed = QuickFilterInbox::new();
    let newest = hermod_protocol::MessageSort::default();
    let unread_ann = hermod_protocol::MessageFilter {
        unread: true,
        ..quick_filter("ann")
    };
    assert_eq!(listed.listed(newest, &unread_ann, &[]), [1]);
    assert_eq!(listed.listed(newest, &unread_ann, &[listed.ids[1]]), [2, 1]);
    assert_eq!(listed.listed(newest, &unread_ann, &[listed.ids[2]]), [1]);
}

/// The filtered list keeps any order: by subject (no subject first) or by sender.
#[test]
fn the_quick_filter_keeps_the_order() {
    use hermod_protocol::{MessageSort, SortKey};
    let listed = QuickFilterInbox::new();
    let ann = quick_filter("ann");
    let by_subject = MessageSort::default().choose(SortKey::Subject);
    assert_eq!(listed.listed(by_subject, &ann, &[]), [5, 2, 1]);
    let by_sender = MessageSort {
        key: SortKey::From,
        descending: false,
    };
    assert_eq!(listed.listed(by_sender, &ann, &[]), [2, 5, 1]);
}

/// What is typed is taken literally: no operators, column names or wildcards of FTS5.
#[test]
fn the_quick_filter_takes_what_is_typed_literally() {
    let listed = QuickFilterInbox::new();
    assert_eq!(listed.matching("alpha OR gamma"), Vec::<usize>::new());
    assert_eq!(listed.matching("subject:gamma"), Vec::<usize>::new());
    assert_eq!(listed.matching("al*"), [3, 2]);
    assert_eq!(listed.matching("\"gamma"), [4]);
    assert_eq!(listed.matching("(gamma) bob"), [4]);
}

/// The text of a message is not looked into: that is what the search is for.
#[test]
fn the_quick_filter_does_not_match_the_text_of_a_message() {
    let QuickFilterInbox {
        _data_dir,
        mut store,
        inbox,
        ..
    } = QuickFilterInbox::new();
    store
        .insert_message(inbox, &message(9, "", b"raw", "zebracrossing"))
        .unwrap();
    assert_eq!(
        store
            .listed_message_ids(
                inbox,
                hermod_protocol::MessageSort::default(),
                &quick_filter("zebracrossing"),
                &[]
            )
            .unwrap(),
        Vec::<MessageId>::new()
    );
}

#[test]
fn summaries_are_loaded_by_their_ids() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let ids = store.insert_messages(inbox, &sortable()).unwrap();
    let wanted = [ids[3], ids[1], hermod_core::MessageId(9_999)];
    let mut loaded: Vec<i64> = store
        .message_summaries(&wanted)
        .unwrap()
        .iter()
        .map(|summary| summary.id.0)
        .collect();
    loaded.sort_unstable();
    assert_eq!(loaded, [ids[1].0, ids[3].0]);
    assert_eq!(store.message_summaries(&[]).unwrap(), []);
}

#[test]
fn compacting_shrinks_the_files_after_mass_deletion_and_keeps_search_working() {
    let (_data_dir, mut store, inbox) = open_with_inbox();
    let bodies: Vec<String> = (0..300)
        .map(|n| {
            (0..150)
                .map(|word| format!("w{n}x{word}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let messages: Vec<NewMessage<'_>> = bodies
        .iter()
        .enumerate()
        .map(|(n, body)| message(u32::try_from(n).unwrap() + 1, "bulk", b"raw", body))
        .collect();
    let ids = store.insert_messages(inbox, &messages).expect("insert");
    let removed: Vec<Uid> = (2..=300).map(Uid).collect();
    store.remove_messages(inbox, &removed).expect("remove");
    store.scrub_wal().expect("scrub");
    let grown = store.file_bytes().expect("size");

    let done = store.compact().expect("compact");

    assert!(done.before_bytes >= grown / 2, "measured before it ran");
    assert!(
        done.after_bytes < grown / 2,
        "shrunk from {grown} to {}",
        done.after_bytes
    );
    assert_eq!(done.after_bytes, store.file_bytes().expect("size"));
    assert_eq!(store.search("w0x7", 10).expect("search"), [ids[0]]);
    assert_eq!(store.search("w5x7", 10).expect("search"), Vec::new());
    let reopened = store.reader().expect("reader");
    assert_eq!(reopened.search("w0x149", 10).expect("search"), [ids[0]]);
}
