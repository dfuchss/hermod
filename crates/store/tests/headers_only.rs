//! Mail stored by its header only (download options, free space): stored, counted, filled with
//! its body, and dropped back to its header, with the search index and the blobs in step.

use hermod_core::{AccountId, Flags, MailboxId, MessageId, Uid};
use hermod_store::{BodyCriteria, Envelope, NewBody, NewMessage, NewOperation, Store};
use tempfile::TempDir;

fn open_with_inbox() -> (TempDir, Store, MailboxId) {
    let data_dir = TempDir::new().expect("temp dir");
    let store = Store::open(data_dir.path()).expect("open store");
    let account = account();
    store.upsert_account(&account).expect("upsert account");
    let inbox = store
        .upsert_mailbox(&account, "INBOX", Some('/'))
        .expect("upsert mailbox");
    (data_dir, store, inbox)
}

fn account() -> AccountId {
    AccountId::new("work").expect("account id")
}

fn message<'a>(uid: u32, raw: &'a [u8], body_text: &'a str) -> NewMessage<'a> {
    NewMessage {
        uid: Uid(uid),
        flags: Flags::default(),
        internal_date: 1_700_000_000 + i64::from(uid) * 86_400,
        envelope: Envelope {
            subject: Some(format!("Report {uid}")),
            from: Some("Ann <ann@example.org>".to_owned()),
            ..Envelope::default()
        },
        raw,
        body_text,
        has_attachments: false,
    }
}

/// The ids `store` finds for `query`.
fn found(store: &Store, query: &str) -> Vec<i64> {
    store
        .search(query, 10)
        .expect("search")
        .into_iter()
        .map(|id| id.0)
        .collect()
}

const STAND_IN: &[u8] = b"Subject: Report 1\r\nX-Hermod-Headers-Only: 50000\r\n\r\nnot here\r\n";
const FULL: &[u8] = b"Subject: Report 1\r\n\r\nquarterly figures inside\r\n";
const NOTHING: [i64; 0] = [];

/// A store with message 1 stored by its header only (50 000 bytes on the server).
fn with_header_only() -> (TempDir, Store, MailboxId, MessageId) {
    let (data_dir, mut store, inbox) = open_with_inbox();
    let ids = store
        .insert_headers_only(inbox, &[message(1, STAND_IN, "")], &[50_000], false)
        .expect("stored");
    (data_dir, store, inbox, ids[0])
}

#[test]
fn a_headers_only_message_is_counted_and_found_by_its_header() {
    let (_data_dir, mut store, inbox, id) = with_header_only();
    assert_eq!(store.headers_only(id).unwrap(), Some(50_000));
    assert_eq!(
        store.message_summary(id).unwrap().size,
        50_000,
        "server size"
    );
    assert_eq!(found(&store, "report"), [id.0], "subject is searchable");
    assert_eq!(found(&store, "quarterly"), NOTHING);
    let used = store.storage_use(&account()).unwrap();
    assert_eq!((used.messages, used.headers_only), (1, 1));
    assert_eq!(used.blob_bytes, STAND_IN.len() as u64);
    // Stored again (a sync that broke off): the row stays as it is.
    let again = store
        .insert_headers_only(inbox, &[message(1, STAND_IN, "")], &[50_000], false)
        .unwrap();
    assert_eq!(again, [id]);
}

#[test]
fn missing_bodies_are_those_young_and_small_enough() {
    let (_data_dir, mut store, inbox, id) = with_header_only();
    let newer = store
        .insert_headers_only(inbox, &[message(2, STAND_IN, "")], &[40_000], false)
        .unwrap()[0];
    let missing = store.missing_bodies(inbox, 0, 60_000, 10).unwrap();
    let order: Vec<(MessageId, Uid)> = missing.iter().map(|body| (body.id, body.uid)).collect();
    assert_eq!(order, [(newer, Uid(2)), (id, Uid(1))], "newest first");
    assert_eq!(
        store.missing_bodies(inbox, 0, 60_000, 1).unwrap().len(),
        1,
        "a limit"
    );
    let too_large = store.missing_bodies(inbox, 0, 10_000, 10).unwrap();
    assert_eq!(too_large.len(), 0, "too large");
    let too_old = store
        .missing_bodies(inbox, 1_900_000_000, 60_000, 10)
        .unwrap();
    assert_eq!(too_old.len(), 0, "too old");
}

#[test]
fn a_filled_body_is_searchable_and_the_stand_in_is_collected() {
    let (_data_dir, mut store, _inbox, id) = with_header_only();
    let body = NewBody {
        raw: FULL,
        body_text: "quarterly figures inside",
        has_attachments: true,
    };
    let (old, new) = store.fill_body(id, &body).unwrap().expect("filled");
    assert_ne!(old, new);
    assert_eq!(store.raw_message(id).unwrap(), FULL);
    assert_eq!(store.headers_only(id).unwrap(), None);
    assert_eq!(found(&store, "quarterly"), [id.0]);
    assert_eq!(found(&store, "report"), [id.0]);
    assert!(store.message_summary(id).unwrap().has_attachments);
    assert_eq!(store.fill_body(id, &body).unwrap(), None, "filled once");
    assert_eq!(store.gc_blobs().unwrap(), 1, "the stand-in is collected");
    let used = store.storage_use(&account()).unwrap();
    assert_eq!((used.messages, used.headers_only), (1, 0));
    assert_eq!(used.blob_bytes, FULL.len() as u64);
}

/// A store with an old message, an old one with a queued change and a recent one.
fn with_three() -> (TempDir, Store, MailboxId, Vec<MessageId>) {
    let (data_dir, mut store, inbox) = open_with_inbox();
    let old = message(1, FULL, "quarterly figures inside");
    let mut queued = message(
        2,
        b"Subject: Report 2\r\n\r\nqueued body\r\n",
        "queued body",
    );
    queued.internal_date = old.internal_date;
    let recent = message(
        300,
        b"Subject: Report 300\r\n\r\nrecent body\r\n",
        "recent body",
    );
    let ids = store
        .insert_messages(inbox, &[old, queued, recent])
        .expect("stored");
    let batch = store.new_batch().expect("batch");
    let target = format!("message:{}", ids[1].0);
    let operation = NewOperation {
        kind: "flags",
        target: Some(&target),
        payload: "{}",
        not_before: 0,
    };
    store
        .enqueue_operation(&account(), batch, &operation)
        .expect("queued");
    (data_dir, store, inbox, ids)
}

/// Before about 100 days after the first message.
const OLD: BodyCriteria = BodyCriteria {
    arrived_before: Some(1_700_000_000 + 100 * 86_400),
    larger_than: None,
    at_least: 0,
};

#[test]
fn free_space_drops_old_or_large_bodies_but_never_those_with_queued_changes() {
    let (_data_dir, store, inbox, ids) = with_three();
    let dropped = |criteria: &BodyCriteria| -> Vec<MessageId> {
        let droppable = store.droppable_bodies(inbox, criteria).unwrap();
        droppable.into_iter().map(|body| body.id).collect()
    };
    assert_eq!(
        dropped(&OLD),
        [ids[0]],
        "not recent, not with a queued change"
    );
    assert_eq!(
        dropped(&BodyCriteria::default()),
        Vec::new(),
        "no criteria, nothing"
    );
    let large = BodyCriteria {
        larger_than: Some(10),
        ..BodyCriteria::default()
    };
    assert_eq!(dropped(&large), [ids[0], ids[2]]);
    let small_kept = BodyCriteria {
        at_least: 1_000,
        ..large
    };
    assert_eq!(
        dropped(&small_kept),
        Vec::new(),
        "small mail keeps its body"
    );
}

#[test]
fn a_dropped_body_leaves_the_index_and_its_blob_is_collected() {
    let (_data_dir, mut store, inbox, ids) = with_three();
    let body = store.droppable_bodies(inbox, &OLD).unwrap().remove(0);
    let stale = "0".repeat(64);
    assert_eq!(store.drop_body(body.id, &stale, STAND_IN).unwrap(), None);
    store
        .drop_body(body.id, &body.blob_hash, STAND_IN)
        .unwrap()
        .expect("dropped");
    assert_eq!(store.raw_message(ids[0]).unwrap(), STAND_IN);
    assert_eq!(store.headers_only(ids[0]).unwrap(), Some(FULL.len() as u64));
    assert_eq!(found(&store, "quarterly"), NOTHING, "body left the index");
    assert_eq!(found(&store, "report").len(), 3);
    assert_eq!(store.gc_blobs().unwrap(), 1, "the body's blob is collected");
    assert_eq!(store.droppable_bodies(inbox, &OLD).unwrap(), Vec::new());
    assert_eq!(
        store.missing_bodies(inbox, i64::MIN, u64::MAX, 10).unwrap(),
        Vec::new(),
        "a dropped body is not filled in again"
    );
    // Removing the message takes its mark along.
    store.remove_message(ids[0]).unwrap();
    assert_eq!(store.storage_use(&account()).unwrap().headers_only, 0);
}

/// A store of version 1 with mail (the frozen fixture) migrates, and its mail can lose its
/// body and get it back like mail stored since.
#[test]
fn mail_of_a_version_1_store_drops_and_fills_its_body() {
    let data_dir = TempDir::new().expect("temp dir");
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1/index.sqlite");
    std::fs::copy(fixture, data_dir.path().join("index.sqlite")).expect("copy fixture");
    let mut store = Store::open(data_dir.path()).expect("migrated");
    let account = AccountId::new("fixture").expect("account id");
    let inbox = store.mailboxes(&account).expect("mailboxes")[0].id;
    let everything = BodyCriteria {
        arrived_before: Some(i64::MAX),
        larger_than: None,
        at_least: 0,
    };
    let body = store
        .droppable_bodies(inbox, &everything)
        .unwrap()
        .remove(0);
    store
        .drop_body(body.id, &body.blob_hash, STAND_IN)
        .unwrap()
        .expect("dropped");
    assert_eq!(store.storage_use(&account).unwrap().headers_only, 1);
    assert_eq!(
        store.missing_bodies(inbox, i64::MIN, u64::MAX, 10).unwrap(),
        Vec::new()
    );
    let full = NewBody {
        raw: FULL,
        body_text: "quarterly figures inside",
        has_attachments: false,
    };
    store.fill_body(body.id, &full).unwrap().expect("filled");
    assert_eq!(store.raw_message(body.id).unwrap(), FULL);
    assert_eq!(store.storage_use(&account).unwrap().headers_only, 0);
}

/// Mail too large to download by itself is never a missing body for the fill-in; its body
/// comes from a file, whose envelope may replace the stand-in's.
#[test]
fn mail_to_download_by_hand_is_filled_from_a_file_only() {
    let (_data_dir, mut store, inbox, id) = with_header_only();
    let manual = store
        .insert_headers_only(inbox, &[message(2, STAND_IN, "")], &[40_000], true)
        .unwrap()[0];
    let missing = store.missing_bodies(inbox, 0, u64::MAX, 10).unwrap();
    assert_eq!(missing.iter().map(|body| body.id).collect::<Vec<_>>(), [id]);
    assert!(store.mark_manual(id).unwrap());
    assert_eq!(
        store.missing_bodies(inbox, 0, u64::MAX, 10).unwrap().len(),
        0
    );
    assert_eq!(
        store.partial_state(manual).unwrap(),
        Some(hermod_store::PartialState {
            server_size: 40_000,
            manual: true
        })
    );

    let mut file = store.download_file(FULL.len() as u64).unwrap();
    std::io::Write::write_all(&mut file, FULL).unwrap();
    let body = hermod_store::FileBody {
        body_text: "quarterly figures inside".to_owned(),
        has_attachments: true,
        envelope: Some(hermod_store::Envelope {
            subject: Some("Real subject".to_owned()),
            ..hermod_store::Envelope::default()
        }),
    };
    let (old, new) = store
        .fill_body_from_file(manual, file, &body, None)
        .unwrap()
        .expect("filled");
    assert_ne!(old, new);
    assert_eq!(store.raw_message(manual).unwrap(), FULL);
    assert_eq!(store.partial_state(manual).unwrap(), None);
    let summary = store.message_summary(manual).unwrap();
    assert_eq!(summary.size, FULL.len() as u64);
    assert_eq!(summary.envelope.subject.as_deref(), Some("Real subject"));
    assert!(summary.has_attachments);
    assert_eq!(found(&store, "quarterly"), [manual.0]);
    // Filled once: a second file changes nothing.
    let file = store.download_file(FULL.len() as u64).unwrap();
    assert_eq!(
        store
            .fill_body_from_file(manual, file, &body, None)
            .unwrap(),
        None
    );
}

/// A download file is refused when the disk has no room for the message and the margin.
#[test]
fn a_download_file_needs_room_for_the_message() {
    let (_dir, store, _) = open_with_inbox();
    let result = store.download_file(u64::MAX / 2);
    assert!(
        matches!(result, Err(hermod_store::Error::NotEnoughSpace { .. })),
        "{result:?}"
    );
    let message = result.unwrap_err().to_string();
    assert!(message.contains("free disk space"), "{message}");
    assert!(store.download_file(1024).is_ok());
}

/// A download file is private to the user, and one a crash left behind is removed by the
/// sweep at startup.
#[test]
fn a_download_left_behind_is_swept() {
    let (_dir, store, _) = open_with_inbox();
    let (_, path) = store.download_file(1024).unwrap().keep().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    store.sweep_blobs().unwrap();
    assert!(!path.exists());
}
