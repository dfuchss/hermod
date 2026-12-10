//! Read-only connections beside the writer: they read while a write transaction is open.

use hermod_core::{AccountId, Flags, Uid};
use hermod_store::{Envelope, NewMessage, Store};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn message(uid: u32, raw: &[u8]) -> NewMessage<'_> {
    NewMessage {
        uid: Uid(uid),
        flags: Flags::default(),
        internal_date: 1_700_000_000 + i64::from(uid),
        envelope: Envelope {
            subject: Some(format!("Message {uid}")),
            ..Envelope::default()
        },
        raw,
        body_text: "body",
        has_attachments: false,
    }
}

#[test]
fn a_reader_does_not_wait_for_an_open_write_transaction() {
    let data_dir = TempDir::new().unwrap();
    let mut store = Store::open(data_dir.path()).unwrap();
    let account = AccountId::new("private").unwrap();
    store.upsert_account(&account).unwrap();
    let inbox = store.upsert_mailbox(&account, "INBOX", None).unwrap();
    let id = store
        .insert_message(inbox, &message(1, b"Subject: one\r\n\r\none"))
        .unwrap();
    let reader = store.reader().unwrap();

    // Another connection holds a write transaction, as a long sync batch would.
    let mut writer = rusqlite::Connection::open(data_dir.path().join("index.sqlite")).unwrap();
    let transaction = writer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    transaction
        .execute("DELETE FROM messages WHERE id = ?1", [id.0])
        .unwrap();

    let started = Instant::now();
    let listed = reader.list_messages(inbox, 0, 10).unwrap();
    let raw = reader.raw_message(id).unwrap();
    let counts = reader.mailboxes(&account).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the reads waited {:?}",
        started.elapsed()
    );
    // The uncommitted delete is not seen.
    assert_eq!(listed.len(), 1);
    assert_eq!(raw, b"Subject: one\r\n\r\none");
    assert_eq!(counts[0].message_count, 1);
    transaction.commit().unwrap();
    // Committed, it is.
    assert_eq!(reader.list_messages(inbox, 0, 10).unwrap().len(), 0);
}

#[test]
fn a_reader_cannot_write() {
    let data_dir = TempDir::new().unwrap();
    let store = Store::open(data_dir.path()).unwrap();
    let reader = store.reader().unwrap();
    let account = AccountId::new("private").unwrap();
    assert!(reader.upsert_account(&account).is_err());
    store.upsert_account(&account).unwrap();
    assert_eq!(reader.mailboxes(&account).unwrap().len(), 0);
}

#[test]
fn readers_keep_the_store_locked_for_other_processes() {
    let data_dir = TempDir::new().unwrap();
    let store = Store::open(data_dir.path()).unwrap();
    let reader = store.reader().unwrap();
    drop(store);
    assert!(Store::open(data_dir.path()).is_err(), "still in use");
    drop(reader);
    assert!(Store::open(data_dir.path()).is_ok());
}

#[test]
fn collecting_blobs_never_takes_one_an_existing_message_reads() {
    let data_dir = TempDir::new().unwrap();
    let mut store = Store::open(data_dir.path()).unwrap();
    let account = AccountId::new("private").unwrap();
    store.upsert_account(&account).unwrap();
    let inbox = store.upsert_mailbox(&account, "INBOX", None).unwrap();
    let archive = store.upsert_mailbox(&account, "Archive", None).unwrap();
    let raw: &[u8] = b"Subject: same\r\n\r\nsame bytes";
    let kept = store.insert_message(archive, &message(1, raw)).unwrap();
    let reader = store.reader().unwrap();

    // The same bytes come and go in INBOX again and again; every collection runs while the
    // reader reads the Archive copy, which still exists.
    for uid in 1..=20 {
        store.insert_message(inbox, &message(uid, raw)).unwrap();
        assert_eq!(store.remove_messages(inbox, &[Uid(uid)]).unwrap(), 1);
        store.gc_blobs().unwrap();
        assert_eq!(reader.raw_message(kept).unwrap(), raw);
    }
    store.sweep_blobs().unwrap();
    assert_eq!(reader.raw_message(kept).unwrap(), raw);
    // Once its last message is gone, the blob goes too.
    assert_eq!(store.remove_messages(archive, &[Uid(1)]).unwrap(), 1);
    store.gc_blobs().unwrap();
    assert!(reader.raw_message(kept).is_err());
}
