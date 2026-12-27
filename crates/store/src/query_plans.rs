//! The queries that run per message, per change or per list use indexes: none of them scans a
//! table that grows with the mail, the contacts or the events.
//!
//! [`traced_queries_search_indexes`] runs the hot paths through the API, records every statement
//! SQLite runs for them (its trace hook) and checks each statement's `EXPLAIN QUERY PLAN`, so a
//! later schema or query change cannot silently turn one into a full scan. The plans are those
//! of a store without `ANALYZE` statistics, as Hermod never gathers any.

use crate::{
    AgendaRange, AutocryptKey, BodyCriteria, ContactChanges, ContactFields, Envelope, EventChanges,
    HtmlScope, NewBody, NewContact, NewEvent, NewMessage, NewOperation, NewOutgoing, Occurrence,
    OutboxState, PopOrigin, RemoteImageSender, SearchCriteria, SearchCursor, SearchOrder,
    SearchScope, ServerCopy, Store, SyncState,
};
use hermod_core::{AccountId, Flags, MailboxId, MessageId, ModSeq, Uid, UidValidity};
use hermod_protocol::ProtectionScheme;
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// Tables that grow with the mail, contacts or events: a statement that scans one is a bug,
/// unless [`WHOLE_STORE`] lists it.
const GROWING: &[&str] = &[
    "accounts",
    "mailboxes",
    "messages",
    "headers_only",
    "operations",
    "pop_messages",
    "address_books",
    "contacts",
    "contact_emails",
    "calendars",
    "events",
    "occurrences",
    "autocrypt_peers",
    "message_authentication",
    "recipient_keys",
];

/// Statements that read a whole table by design, by a fragment of their SQL.
const WHOLE_STORE: &[&str] = &[
    // The full blob sweep at startup.
    "SELECT blob_hash FROM messages UNION SELECT blob_hash FROM outbox",
    // The settings page lists every pinned key.
    "FROM recipient_keys ORDER BY address, scheme",
];

/// The hot paths and the index each one searches, by a fragment of their SQL: the message list
/// and the mailbox counts, keyset search pages, the op queue (mail and DAV changes), the outbox,
/// Autocrypt peers, the remote-image list, the agenda and blob collection.
const HOT: &[(&str, &str)] = &[
    (
        "FROM mailboxes WHERE account_id = ?1 ORDER BY name",
        "messages_unread",
    ),
    (
        "AND hidden = 0 ORDER BY internal_date DESC, id DESC LIMIT ?2 OFFSET",
        "messages_by_date",
    ),
    // The order of the message list, by date either way and by any other key.
    (
        "SELECT id FROM messages WHERE coalesce(pending_mailbox_id, mailbox_id) = ?1 AND hidden = 0 ORDER BY internal_date DESC",
        "messages_by_date",
    ),
    (
        "AND hidden = 0 ORDER BY internal_date ASC, id ASC",
        "messages_by_date",
    ),
    // By another key or filtered: still only the mailbox's mail (by its index, or by that of
    // its unread mail).
    (
        "SELECT id, internal_date, subject FROM messages",
        "(<expr>=?)",
    ),
    (
        "SELECT id, internal_date, to_header FROM messages",
        "(<expr>=?)",
    ),
    (
        "AND hidden = 0 AND ((seen = 0 AND flagged = 1 AND has_attachments = 1) OR id IN",
        "(<expr>=?)",
    ),
    (
        "AND hidden = 0 AND ((flagged = 1) OR id IN (SELECT value FROM json_each(?2))) ORDER BY",
        "(<expr>=?)",
    ),
    // The unread of several mailboxes: by the index of the unread mail, not the read mail of
    // every folder; the kept ones by their id.
    (
        "AND hidden = 0 AND seen = 0 AND 1 UNION SELECT",
        "messages_unread (<expr>=?)",
    ),
    (
        "AND hidden = 0 AND seen = 0 AND 1 UNION SELECT",
        "INTEGER PRIMARY KEY",
    ),
    (
        "AND flagged = 1 AND has_attachments = 1 AND +id IN (SELECT rowid FROM message_search WHERE message_search MATCH ?4) UNION",
        "messages_unread (<expr>=?)",
    ),
    (
        "WHERE id IN (SELECT value FROM json_each(?1))",
        "INTEGER PRIMARY KEY",
    ),
    (
        "= ? AND seen = 0 AND (internal_date, id) < (?, ?)",
        "messages_unread",
    ),
    (
        "WHERE hidden = 0 AND seen = 0 AND (internal_date, id) < (?, ?)",
        "messages_unread_by_arrival",
    ),
    (
        "WHERE hidden = 0 AND flagged = 1 AND internal_date >= ?",
        "messages_flagged",
    ),
    // A message's copy in Sent, per message read: within a range of dates, not the mailbox.
    (
        "AND internal_date BETWEEN ?2 AND ?3 AND message_id_header = ?4",
        "messages_by_date (<expr>=? AND internal_date>? AND internal_date<?)",
    ),
    (
        "FROM operations WHERE account_id = ?1 ORDER BY id LIMIT 1",
        "operations_next",
    ),
    (
        "FROM operations WHERE account_id = ?1 AND kind IN",
        "operations_next",
    ),
    (
        "FROM operations WHERE batch = ?1 AND kind = ?2",
        "operations_by_batch",
    ),
    (
        "FROM operations WHERE target = ?1 AND kind = ?2",
        "operations_by_target",
    ),
    (
        "FROM outbox WHERE account_id = ?1 AND state = 'queued'",
        "outbox_by_state",
    ),
    (
        "FROM autocrypt_peers WHERE address = ?1",
        "sqlite_autoindex_autocrypt_peers_1",
    ),
    ("FROM remote_image_senders WHERE sender IN", "PRIMARY KEY"),
    ("FROM occurrences JOIN events", "occurrences_by_end"),
    ("FROM events WHERE window_end < ?1", "events_by_window_end"),
    (
        "FROM occurrences WHERE (floating = 0 AND end >= ?1",
        "occurrences_by_end",
    ),
    (
        "WHERE NOT EXISTS (SELECT 1 FROM messages WHERE blob_hash = hash)",
        "messages_by_blob",
    ),
    // An import's duplicate check, per message: by the blob, not the account's mail.
    (
        "FROM messages INDEXED BY messages_by_blob",
        "messages_by_blob",
    ),
    (
        "WHERE mailbox_id = ?1 AND internal_date >= ?2 AND size <= ?3",
        "sqlite_autoindex_messages_1",
    ),
    (
        "WHERE mailbox_id = ?1 AND hidden = 0 AND pending_mailbox_id IS NULL AND size > ?4",
        "sqlite_autoindex_messages_1",
    ),
    (
        "WHERE target = 'message:' || messages.id",
        "operations_by_target",
    ),
    (
        "WHERE mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ?1) GROUP BY",
        "sqlite_autoindex_messages_1",
    ),
];

/// The query plan of `sql` as SQLite reports it, one detail line per step.
fn plan(store: &Store, sql: &str) -> Vec<String> {
    let mut statement = store
        .connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    let unbound = vec![rusqlite::types::Null; statement.parameter_count()];
    statement
        .query_map(rusqlite::params_from_iter(unbound), |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The table a plan step scans, if it is a full scan (an FTS5 query is not one).
fn scanned_table(step: &str) -> Option<&str> {
    let table = step.strip_prefix("SCAN ")?.split(' ').next()?;
    (!step.contains("VIRTUAL TABLE")).then_some(table)
}

/// Partial indexes that hold only the rows of a filter, newest first: a walk of one in the
/// order a keyset search asks for stops after one page (one beyond the filter, such as an
/// account scope, passes over at most the other unread or flagged mail). A walk of any other
/// index may pass over every row the filter rejects, so it counts as a scan.
const ONE_PAGE_WALKS: &[&str] = &["messages_unread_by_arrival", "messages_flagged"];

/// Whether `step` walks one of [`ONE_PAGE_WALKS`] in the order `sql` asks for, so that it
/// stops after one page: the first page of a keyset search (the next ones search from the
/// cursor).
fn walks_one_page(sql: &str, steps: &[String], step: &str) -> bool {
    ONE_PAGE_WALKS
        .iter()
        .any(|index| step.contains(&format!(" USING INDEX {index}")))
        && sql.contains(" ORDER BY ")
        && sql.contains(" LIMIT ")
        && !steps.iter().any(|step| step.contains("TEMP B-TREE"))
}

/// Runs `workload` on `store` and returns every statement it ran (whitespace collapsed), without
/// the trigger markers and the statements of SQLite's own modules (FTS5's shadow tables).
fn traced(store: &mut Store, workload: impl FnOnce(&mut Store)) -> BTreeSet<String> {
    let statements = Arc::new(Mutex::new(BTreeSet::new()));
    let sink = Arc::clone(&statements);
    let record = move |event: TraceEvent<'_>| {
        if let TraceEvent::Stmt(_, sql) = event {
            let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
            if !sql.starts_with("--") && !sql.contains("'main'.") {
                sink.lock().unwrap().insert(sql);
            }
        }
    };
    store
        .connection
        .trace_v2(TraceEventCodes::SQLITE_TRACE_STMT, Some(record))
        .unwrap();
    workload(store);
    store
        .connection
        .trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
        .unwrap();
    statements.lock().unwrap().clone()
}

fn store() -> (tempfile::TempDir, Store) {
    let directory = tempfile::TempDir::new().unwrap();
    let store = Store::open(directory.path()).unwrap();
    (directory, store)
}

fn account() -> AccountId {
    AccountId::new("work").unwrap()
}

fn message(uid: u32, subject: &str) -> NewMessage<'static> {
    NewMessage {
        uid: Uid(uid),
        flags: Flags::default(),
        internal_date: 1_700_000_000 + i64::from(uid),
        envelope: Envelope {
            subject: Some(subject.to_owned()),
            from: Some("Ada <ada@example.org>".to_owned()),
            ..Envelope::default()
        },
        raw: b"Subject: plan\r\n\r\nplan\r\n",
        body_text: "the plan",
        has_attachments: false,
    }
}

/// Syncing a mailbox, listing it and changing messages locally.
fn mail(store: &mut Store) -> (MailboxId, MessageId) {
    let account = account();
    store.upsert_account(&account).unwrap();
    let inbox = store.upsert_mailbox(&account, "INBOX", Some('/')).unwrap();
    let archive = store
        .upsert_mailbox(&account, "Archive", Some('/'))
        .unwrap();
    let ids = store
        .insert_messages(inbox, &[message(1, "plan"), message(2, "other")])
        .unwrap();
    store.mailboxes(&account).unwrap();
    store.list_messages(inbox, 0, 50).unwrap();
    list_orders(store, inbox, &ids);
    store.message_summaries(&ids).unwrap();
    store.message_summary(ids[0]).unwrap();
    store.message_state(ids[0]).unwrap();
    store.message_id_of(inbox, Uid(1)).unwrap();
    store
        .messages_with_message_id(inbox, "plan@example.org", 1_699_000_000..=1_701_000_000, 4)
        .unwrap();
    store.message_flags(inbox).unwrap();
    store
        .update_flags(inbox, Uid(1), &Flags::default())
        .unwrap();
    store.raw_message(ids[0]).unwrap();
    store.set_pending_mailbox(ids[1], Some(archive)).unwrap();
    store.set_hidden(ids[1], true).unwrap();
    store.remove_messages(inbox, &[Uid(2)]).unwrap();
    store.remove_mailbox(archive).unwrap();
    (inbox, ids[0])
}

/// The list's order by every key either way, with and without every filter, with and
/// without a quick filter's text.
fn list_orders(store: &Store, inbox: MailboxId, keep: &[MessageId]) {
    use hermod_protocol::{MessageFilter, MessageSort, SortKey};
    let filters = (0..16).map(|bits: u8| MessageFilter {
        unread: bits & 1 != 0,
        flagged: bits & 2 != 0,
        attachments: bits & 4 != 0,
        text: if bits & 8 == 0 {
            String::new()
        } else {
            "plan".to_owned()
        },
    });
    for filter in filters {
        for key in SortKey::ALL {
            for descending in [true, false] {
                let sort = MessageSort { key, descending };
                store
                    .listed_message_ids(inbox, sort, &filter, keep)
                    .unwrap();
                store
                    .unread_ids_across(
                        &[inbox],
                        sort,
                        &filter,
                        crate::KeptMessages {
                            listed: keep,
                            selected: keep,
                        },
                    )
                    .unwrap();
            }
        }
    }
}

/// Mail stored by its header only: stored so, its body downloaded later, the bodies to
/// download, the storage view and dropping bodies to free space.
fn partial(store: &mut Store, inbox: MailboxId) {
    let ids = store
        .insert_headers_only(
            inbox,
            &[message(20, "header"), message(21, "other")],
            &[9_000, 9_001],
            false,
        )
        .unwrap();
    store.headers_only(ids[0]).unwrap();
    store.partial_state(ids[0]).unwrap();
    store.mark_manual(ids[1]).unwrap();
    let mut file = store.download_file(1024).unwrap();
    std::io::Write::write_all(&mut file, b"Subject: other\r\n\r\nthe body\r\n").unwrap();
    let body = crate::FileBody {
        envelope: Some(Envelope::default()),
        ..crate::FileBody::default()
    };
    store
        .fill_body_from_file(ids[1], file, &body, None)
        .unwrap();
    store.missing_bodies(inbox, 0, 10_000, 100).unwrap();
    let body = NewBody {
        raw: b"Subject: header\r\n\r\nthe body\r\n",
        body_text: "the body",
        has_attachments: false,
    };
    store.fill_body(ids[0], &body).unwrap();
    store.storage_use(&account()).unwrap();
    store.database_bytes().unwrap();
    let criteria = BodyCriteria {
        arrived_before: Some(1_800_000_000),
        larger_than: Some(1),
        at_least: 0,
    };
    for droppable in store.droppable_bodies(inbox, &criteria).unwrap() {
        store
            .drop_body(
                droppable.id,
                &droppable.blob_hash,
                b"Subject: header\r\n\r\n",
            )
            .unwrap();
    }
}

/// Searching: by date page after page (keyset) in every scope, and by rank.
fn search(store: &Store, inbox: MailboxId) {
    store.search("plan", 10).unwrap();
    store.correspondent_headers("ada", 10).unwrap();
    let cursor = SearchCursor {
        date: 1_800_000_000,
        id: 99,
    };
    let scopes = [
        SearchScope::Mailbox(inbox),
        SearchScope::Account(account()),
        SearchScope::All,
    ];
    for scope in scopes {
        let unread = SearchCriteria {
            unread: true,
            scope: scope.clone(),
            ..SearchCriteria::default()
        };
        let filtered = SearchCriteria {
            flagged: true,
            after: Some(1_600_000_000),
            scope: scope.clone(),
            ..SearchCriteria::default()
        };
        let text = SearchCriteria {
            terms: vec!["plan".to_owned()],
            from: vec!["ada".to_owned()],
            scope: scope.clone(),
            ..SearchCriteria::default()
        };
        let ranked = SearchCriteria {
            order: SearchOrder::Relevance,
            ..text.clone()
        };
        let more = operators(&scope, inbox);
        for criteria in [unread, filtered, text, ranked].into_iter().chain(more) {
            store.search_messages(&criteria, None, 50).unwrap();
            store.search_messages(&criteria, Some(&cursor), 50).unwrap();
        }
    }
}

/// A search with text and every other operator (OR, spellings, negation, sizes, answered,
/// accounts, Trash and Junk left out), by date and by rank: the text leads to the hits. And
/// one in two folders (`in:`), which their index finds.
fn operators(scope: &SearchScope, inbox: MailboxId) -> [SearchCriteria; 3] {
    let words =
        |list: &[&str]| -> Vec<String> { list.iter().map(|word| (*word).to_owned()).collect() };
    let by_date = SearchCriteria {
        terms: words(&["straße"]),
        any_of: vec![words(&["plan", "other"])],
        cc: words(&["ada"]),
        body: words(&["plan"]),
        read: true,
        answered: true,
        larger: Some(1),
        smaller: Some(1_000_000),
        accounts: vec![account()],
        skipped: vec![MailboxId(98), inbox],
        not: vec![
            SearchCriteria {
                terms: words(&["spam"]),
                ..SearchCriteria::default()
            },
            SearchCriteria {
                flagged: true,
                ..SearchCriteria::default()
            },
        ],
        scope: scope.clone(),
        ..SearchCriteria::default()
    };
    let ranked = SearchCriteria {
        order: SearchOrder::Relevance,
        ..by_date.clone()
    };
    let in_folders = SearchCriteria {
        mailboxes: Some(vec![inbox, MailboxId(99)]),
        skipped: vec![MailboxId(98)],
        scope: scope.clone(),
        ..SearchCriteria::default()
    };
    [by_date, ranked, in_folders]
}

/// The op queue (mail and DAV changes): queueing, replaying, merging and undoing.
fn queue(store: &Store, message: MessageId) {
    let account = account();
    let batch = store.new_batch().unwrap();
    let target = format!("message:{}", message.0);
    let operation = NewOperation {
        kind: "flags",
        target: Some(&target),
        payload: "{}",
        not_before: 5,
    };
    let id = store
        .enqueue_operation(&account, batch, &operation)
        .unwrap();
    store.next_operation(&account).unwrap();
    // (Another batch: this one is not taken back.)
    let undone = store.new_batch().unwrap();
    store.take_held_operations(undone, 0).unwrap();
    store.start_next_operation(&account, 10).unwrap();
    store.batch_operations(batch, "flags", 500).unwrap();
    store.latest_operation_of(&target, "flags").unwrap();
    store.replace_operation(id, "flags", "[]").unwrap();
    store.account_operations(&account).unwrap();
    store
        .operations_of_kinds(&account, &["save-contact"])
        .unwrap();
    store.count_operations(&account).unwrap();
    store.remove_operations_after(&target, id).unwrap();
    store.operation(id).unwrap();
    store.remove_operation_if_unchanged(id, "[]").unwrap();
    store.remove_operation(id).unwrap();
}

/// Sending (the outbox, with its undo) and saving drafts.
fn outbox(store: &Store) {
    let account = account();
    let blob = store
        .write_durable_blob(b"Subject: out\r\n\r\nout\r\n")
        .unwrap();
    let batch = store.new_batch().unwrap();
    let mail = NewOutgoing {
        batch,
        blob: &blob,
        envelope: "{}",
        not_before: 5,
    };
    let outgoing = store
        .durably(|store| store.add_outgoing(&account, &mail))
        .unwrap();
    store.outgoing(outgoing).unwrap();
    store.outgoing_raw(outgoing).unwrap();
    store.outbox_wakeup(&account, 0).unwrap();
    let undone = store.new_batch().unwrap();
    store.take_held_outgoing(undone, 0).unwrap();
    store.due_outgoing(&account, 10).unwrap();
    store.claim_due_outgoing(&account, 10).unwrap();
    store
        .park_interrupted_sends(&account, "interrupted")
        .unwrap();
    store
        .outgoing_in_state(Some(&account), OutboxState::Failed)
        .unwrap();
    store
        .set_outgoing_state(outgoing, OutboxState::Failed, OutboxState::Sent, None)
        .unwrap();
    store.remove_outgoing(outgoing, OutboxState::Sent).unwrap();
    drafts(store, &blob);
    store.gc_blobs().unwrap();
}

/// Saving a draft, copying it to the server and discarding it.
fn drafts(store: &Store, blob: &crate::DurableBlob) {
    let account = account();
    let draft = store
        .durably(|store| store.put_draft(&account, None, blob, "{}"))
        .unwrap();
    store.draft(draft.id).unwrap();
    store.draft_raw(draft.id).unwrap();
    store.drafts(&account).unwrap();
    let inbox = store.upsert_mailbox(&account, "INBOX", Some('/')).unwrap();
    let copy = ServerCopy {
        mailbox: inbox,
        uid: Uid(1),
        uid_validity: Some(UidValidity(1)),
    };
    store
        .record_draft_copy(draft.id, draft.revision, Some(copy))
        .unwrap();
    store.remove_draft(draft.id).unwrap();
}

/// Lookups per message read or written: Autocrypt, remote images, contacts, the agenda, POP3.
fn lookups(store: &Store, message: MessageId) {
    let key = AutocryptKey {
        keydata: b"key",
        prefer_encrypt_mutual: true,
    };
    store
        .observe_autocrypt("Ada@example.org", 1_700_000_000, Some(key))
        .unwrap();
    store
        .observe_autocrypt("ada@example.org", 1_700_000_001, None)
        .unwrap();
    store.autocrypt_peer("ada@example.org").unwrap();
    store.message_authentication(message).unwrap();
    store.message_hash(message).unwrap();
    store.remote_images_allowed("ada@example.org").unwrap();
    store.remote_image_senders().unwrap();
    store.search_contacts("ada", 10).unwrap();
    store.contacts_with_email("ada@example.org").unwrap();
    let range = AgendaRange {
        utc: (1_700_000_000, 1_700_086_400),
        local: (1_700_003_600, 1_700_090_000),
    };
    store.agenda(range, 100).unwrap();
    store.events_by_uid("uid@example.org").unwrap();
    store.pop_records(&account()).unwrap();
    settings(store, message);
}

/// Per message read: what was checked and decided about it and its sender before.
fn settings(store: &Store, message: MessageId) {
    store
        .observe_gossip("ada@example.org", 1_700_000_002, b"key")
        .unwrap();
    store.set_message_authentication(message, "{}").unwrap();
    store.message_authentication(message).unwrap();
    let scheme = ProtectionScheme::OpenPgp;
    store.pin_key(scheme, "ada@example.org", "F1").unwrap();
    store.pinned_key(scheme, "Ada@example.org").unwrap();
    store.pinned_keys().unwrap();
    store.forget_pin(scheme, "ada@example.org").unwrap();
    let sender = HtmlScope::Sender("ada@example.org".to_owned());
    store.set_html_preference(&sender, Some(true)).unwrap();
    store.html_preference(&sender).unwrap();
    let domain = RemoteImageSender::Domain("example.org".to_owned());
    store.set_remote_image_sender(&domain, true).unwrap();
    store.set_remote_images_over_http(false).unwrap();
}

/// A sync of a mailbox beyond the messages: its state, flags stored on the server, moves done
/// there, folder changes and a UIDVALIDITY reset.
fn sync(store: &mut Store, inbox: MailboxId, message: MessageId) {
    let account = account();
    store.mailbox(inbox).unwrap();
    store.sync_state(inbox).unwrap();
    let state = SyncState {
        uid_validity: Some(UidValidity(1)),
        highest_modseq: Some(ModSeq(2)),
        uid_next: Some(Uid(3)),
        last_synced_at: Some(1_700_000_000),
    };
    store.record_sync_state(inbox, &state).unwrap();
    store.messages_from_uid(inbox, Uid(3)).unwrap();
    store
        .record_stored_flags(inbox, Uid(1), &Flags::default(), Some(ModSeq(3)))
        .unwrap();
    store.message_location(message).unwrap();
    store.set_special_use(inbox, Some("\\Inbox")).unwrap();
    let projects = store
        .create_mailbox(&account, "Projects", Some('/'))
        .unwrap();
    store
        .rename_mailboxes(&account, "Projects", "Plans", Some('/'))
        .unwrap();
    store.relocate_message(message, projects, Uid(7)).unwrap();
    store.relocate_message(message, inbox, Uid(1)).unwrap();
    store.reset_mailbox(projects, UidValidity(2)).unwrap();
    store
        .remove_mailboxes_except(&account, &["INBOX".to_owned()])
        .unwrap();
}

/// Local mail: POP3 downloads, local moves, Sent copies and purging.
fn local(store: &mut Store) {
    let account = account();
    let local = store.upsert_mailbox(&account, "Local", Some('/')).unwrap();
    let sent = store.upsert_mailbox(&account, "Sent", Some('/')).unwrap();
    let origin = PopOrigin {
        uidl: "uidl-1",
        downloaded_at: 1_700_000_000,
    };
    let popped = store
        .insert_pop_message(&account, local, origin, &message(10, "popped"))
        .unwrap()
        .unwrap();
    store.newest_message_id().unwrap();
    store.pop_downloads_after(local, MessageId(0)).unwrap();
    store.record_pop_skipped(&account, "uidl-2").unwrap();
    let listed = store
        .insert_pop_stand_in(
            &account,
            local,
            crate::PopSkip {
                uidl: "uidl-2",
                server_size: 1 << 30,
            },
            &message(12, "large"),
        )
        .unwrap()
        .unwrap();
    store.pop_record_of(listed).unwrap();
    let mut file = store.download_file(1024).unwrap();
    std::io::Write::write_all(&mut file, b"Subject: large\r\n\r\nlarge\r\n").unwrap();
    store
        .fill_body_from_file(listed, file, &crate::FileBody::default(), Some(5))
        .unwrap();
    store.purge_message(listed).unwrap();
    store.move_local_message(popped, sent).unwrap();
    store
        .forget_pop_records(&account, &["uidl-1".to_owned()])
        .unwrap();
    let blob = store
        .write_durable_blob(b"Subject: sent\r\n\r\nsent\r\n")
        .unwrap();
    let mail = NewOutgoing {
        batch: store.new_batch().unwrap(),
        blob: &blob,
        envelope: "{}",
        not_before: 5,
    };
    let outgoing = store
        .durably(|store| store.add_outgoing(&account, &mail))
        .unwrap();
    store
        .set_outgoing_state(outgoing, OutboxState::Queued, OutboxState::Sent, None)
        .unwrap();
    let copy = store
        .insert_local_message_for_outgoing(sent, &message(11, "sent"), outgoing)
        .unwrap()
        .unwrap();
    store.remove_message(copy).unwrap();
    store.purge_message(popped).unwrap();
}

/// An import into a local mailbox, which looks for the mail in the account first.
fn import(store: &mut Store) {
    let local = store
        .upsert_mailbox(&account(), "Imported", Some('/'))
        .unwrap();
    let known_as = [crate::blob_hash(b"imported")];
    let imported = crate::NewLocalMail {
        mailbox: local,
        message: message(13, "imported"),
        known_as: &known_as,
    };
    store
        .insert_new_local_mail(&account(), &[imported])
        .unwrap();
}

/// A DAV sync of an address book and editing its contacts.
fn address_books(store: &mut Store) {
    let account = account();
    let book = store
        .upsert_address_book(&account, "book", Some("Book"))
        .unwrap();
    store.set_address_book_read_only(book, false).unwrap();
    store.set_sync_token(book, Some("token")).unwrap();
    store.address_books(&account).unwrap();
    store.address_book(book).unwrap();
    let ada = NewContact {
        remote_id: "ada.vcf".to_owned(),
        version: "1".to_owned(),
        vcard: "BEGIN:VCARD\r\nEND:VCARD\r\n".to_owned(),
        fields: ContactFields {
            display_name: Some("Ada".to_owned()),
            emails: vec!["ada@example.org".to_owned()],
            has_photo: false,
        },
    };
    let contact = store.insert_contact(book, &ada).unwrap();
    store.update_contact(contact, &ada).unwrap();
    store.contact(contact).unwrap();
    store.contact_versions(book).unwrap();
    store.contact_entries(book).unwrap();
    let changes = ContactChanges {
        upserts: vec![NewContact {
            remote_id: "bob.vcf".to_owned(),
            ..ada
        }],
        removals: vec!["ada.vcf".to_owned()],
    };
    let synced = store.apply_contact_changes(book, &changes).unwrap();
    store.remove_contact(synced[0]).unwrap();
    store.remove_address_books_except(&account, &[]).unwrap();
}

/// A DAV sync of a calendar, expanding its events and editing them.
fn calendars(store: &mut Store) {
    let account = account();
    let calendar = store
        .upsert_calendar(&account, "calendar", Some("Calendar"), None)
        .unwrap();
    store.set_calendar_read_only(calendar, false).unwrap();
    store
        .set_calendar_sync_token(calendar, Some("token"))
        .unwrap();
    store.calendars(&account).unwrap();
    store.calendar(calendar).unwrap();
    let occurrence = Occurrence {
        start: 1_700_000_000,
        end: 1_700_003_600,
        floating: false,
        all_day: false,
        summary: Some("Plan".to_owned()),
        location: None,
        status: None,
    };
    let plan = NewEvent {
        remote_id: "plan.ics".to_owned(),
        version: "1".to_owned(),
        ical: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_owned(),
        uid: Some("uid@example.org".to_owned()),
        window: (1_600_000_000, 1_800_000_000),
        occurrences: vec![occurrence.clone()],
    };
    let event = store.insert_event(calendar, &plan).unwrap();
    store.update_event(event, &plan).unwrap();
    store.event(event).unwrap();
    store.event_versions(calendar).unwrap();
    store.events_expanded_before(1_900_000_000).unwrap();
    store
        .events_with_alarms(AgendaRange {
            utc: (1_699_000_000, 1_701_000_000),
            local: (1_699_000_000, 1_701_000_000),
        })
        .unwrap();
    store
        .replace_occurrences(event, (1_600_000_000, 1_900_000_000), &[occurrence])
        .unwrap();
    let changes = EventChanges {
        upserts: vec![NewEvent {
            remote_id: "review.ics".to_owned(),
            ..plan
        }],
        removals: vec!["plan.ics".to_owned()],
    };
    let synced = store.apply_event_changes(calendar, &changes).unwrap();
    store.remove_event(synced[0]).unwrap();
    store.remove_calendars_except(&account, &[]).unwrap();
}

/// Each traced statement that contains `fragment` searches `index`, and there is one.
fn assert_uses(plans: &[(String, Vec<String>)], fragment: &str, index: &str) {
    let mut matching = plans
        .iter()
        .filter(|(sql, _)| sql.contains(fragment))
        .peekable();
    assert!(
        matching.peek().is_some(),
        "no statement ran with {fragment}"
    );
    for (sql, steps) in matching {
        assert!(
            steps.iter().any(|step| step.contains(index)),
            "{index} in {sql}\n{steps:#?}"
        );
    }
}

/// Every statement the hot paths run, with its plan.
fn hot_path_plans(store: &mut Store) -> Vec<(String, Vec<String>)> {
    let statements = traced(store, |store| {
        let (inbox, message) = mail(store);
        partial(store, inbox);
        search(store, inbox);
        queue(store, message);
        outbox(store);
        lookups(store, message);
        sync(store, inbox, message);
        local(store);
        import(store);
        address_books(store);
        calendars(store);
        // Last: they delete everything.
        store.forget_server_state(&account(), "save-draft").unwrap();
        store.remove_account(&account()).unwrap();
    });
    statements
        .into_iter()
        .map(|sql| {
            let steps = plan(store, &sql);
            (sql, steps)
        })
        .collect()
}

#[test]
fn traced_queries_search_indexes() {
    let (_directory, mut store) = store();
    let plans = hot_path_plans(&mut store);
    let scanning: Vec<_> = plans
        .iter()
        .filter(|(sql, steps)| {
            !WHOLE_STORE.iter().any(|fragment| sql.contains(fragment))
                && steps
                    .iter()
                    .filter(|step| !walks_one_page(sql, steps, step))
                    .filter_map(|step| scanned_table(step))
                    .any(|table| GROWING.contains(&table))
        })
        .collect();
    assert!(scanning.is_empty(), "full scans: {scanning:#?}");
    for (fragment, index) in HOT {
        assert_uses(&plans, fragment, index);
    }
}

/// What a foreign key's ON DELETE action (or check) runs per deleted parent row finds the
/// children by an index: deleting a mailbox, message, contact or event never scans a table.
#[test]
fn every_foreign_key_has_an_index() {
    let (_directory, store) = store();
    let mut keys = store
        .connection
        .prepare(
            "SELECT m.name, k.\"from\" FROM sqlite_schema AS m
             JOIN pragma_foreign_key_list(m.name) AS k WHERE m.type = 'table'",
        )
        .unwrap();
    let keys: Vec<(String, String)> = keys
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(keys.len() > 10, "{keys:?}");
    for (table, column) in keys {
        let sql = format!("SELECT 1 FROM {table} WHERE {column} = ?1");
        let steps = plan(&store, &sql);
        assert!(
            steps.iter().all(|step| scanned_table(step).is_none()),
            "{sql}\n{steps:#?}"
        );
    }
}
