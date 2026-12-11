//! The queries that run per message, per change or per list use indexes: none of them scans a
//! table that grows with the mail, the contacts or the events.
//!
//! [`traced_queries_search_indexes`] runs the hot paths through the API, records every statement
//! SQLite runs for them (its trace hook) and checks each statement's `EXPLAIN QUERY PLAN`, so a
//! later schema or query change cannot silently turn one into a full scan. The plans are those
//! of a store without `ANALYZE` statistics, as Hermod never gathers any.

use crate::{
    AgendaRange, AutocryptKey, Envelope, NewMessage, NewOperation, NewOutgoing, OutboxState,
    SearchCriteria, SearchCursor, SearchOrder, SearchScope, Store,
};
use hermod_core::{AccountId, Flags, MailboxId, MessageId, Uid};
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// Tables that grow with the mail, contacts or events: a statement that scans one is a bug,
/// unless [`WHOLE_STORE`] lists it.
const GROWING: &[&str] = &[
    "accounts",
    "mailboxes",
    "messages",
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
    (
        "= ? AND seen = 0 AND (internal_date, id) < (?, ?)",
        "messages_unread",
    ),
    (
        "WHERE hidden = 0 AND seen = 0 AND (internal_date, id) < (?, ?)",
        "messages_by_arrival",
    ),
    (
        "WHERE hidden = 0 AND flagged = 1 AND internal_date >= ?",
        "messages_by_arrival",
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
    (
        "WHERE NOT EXISTS (SELECT 1 FROM messages WHERE blob_hash = hash)",
        "messages_by_blob",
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

/// Whether `step` walks an index in the order `sql` asks for, so that it stops after one page:
/// the first page of a keyset search (the next ones search from the cursor).
fn walks_one_page(sql: &str, steps: &[String], step: &str) -> bool {
    step.contains(" USING INDEX ")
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
    store.message_summary(ids[0]).unwrap();
    store.message_state(ids[0]).unwrap();
    store.message_id_of(inbox, Uid(1)).unwrap();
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
        for criteria in [unread, filtered, text, ranked] {
            store.search_messages(&criteria, None, 50).unwrap();
            store.search_messages(&criteria, Some(&cursor), 50).unwrap();
        }
    }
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
    store.remove_operation_if_unchanged(id, "[]").unwrap();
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
    store
        .durably(|store| store.add_outgoing(&account, &mail))
        .unwrap();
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
    let draft = store
        .durably(|store| store.put_draft(&account, None, &blob, "{}"))
        .unwrap();
    store.drafts(&account).unwrap();
    store.remove_draft(draft.id).unwrap();
    store.gc_blobs().unwrap();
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
    store.remote_images_allowed("ada@example.org").unwrap();
    store.remote_image_senders().unwrap();
    store.search_contacts("ada", 10).unwrap();
    let range = AgendaRange {
        utc: (1_700_000_000, 1_700_086_400),
        local: (1_700_003_600, 1_700_090_000),
    };
    store.agenda(range, 100).unwrap();
    store.events_by_uid("uid@example.org").unwrap();
    store.pop_records(&account()).unwrap();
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
        search(store, inbox);
        queue(store, message);
        outbox(store);
        lookups(store, message);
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
