//! The queries that run per message, per change or per mailbox list use indexes: none of them
//! scans a table (or a whole index) that grows with the mail.

use crate::Store;

/// The query plan of `sql` as SQLite reports it, one detail line per step.
fn plan(store: &Store, sql: &str) -> Vec<String> {
    let mut statement = store
        .connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    statement
        .query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn assert_searches(store: &Store, sql: &str, indexes: &[&str]) {
    let steps = plan(store, sql);
    // The candidates are the blob collection's work list: read whole by design.
    for step in steps.iter().filter(|step| *step != "SCAN blob_candidates") {
        assert!(!step.starts_with("SCAN"), "{sql}\n{steps:#?}");
    }
    for index in indexes {
        assert!(
            steps
                .iter()
                .any(|step| step.starts_with("SEARCH") && step.contains(index)),
            "{index} in {sql}\n{steps:#?}"
        );
    }
}

#[test]
fn hot_queries_search_indexes() {
    let directory = tempfile::TempDir::new().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let mailboxes = crate::MAILBOXES.replace("?1", "'work'");
    assert_searches(&store, &mailboxes, &["messages_by_date", "messages_unread"]);
    let cases: [(&str, &[&str]); 7] = [
        (
            "SELECT id FROM messages WHERE coalesce(pending_mailbox_id, mailbox_id) = 3
             AND hidden = 0 ORDER BY internal_date DESC, id DESC LIMIT 50",
            &["messages_by_date"],
        ),
        (
            "SELECT id FROM operations WHERE account_id = 'work' ORDER BY id LIMIT 1",
            &["operations_next"],
        ),
        (
            "SELECT id FROM operations WHERE target = 'message:1' AND kind = 'flags'
             ORDER BY id DESC LIMIT 1",
            &["operations_by_target"],
        ),
        (
            "SELECT id FROM operations WHERE batch = 1 AND kind = 'move' ORDER BY id LIMIT 500",
            &["operations_by_batch"],
        ),
        (
            "SELECT id FROM outbox WHERE account_id = 'work' AND state = 'queued'
             AND not_before <= 5",
            &["outbox_by_state"],
        ),
        (
            "SELECT hash FROM blob_candidates
             WHERE NOT EXISTS (SELECT 1 FROM messages WHERE blob_hash = hash)",
            &["messages_by_blob"],
        ),
        // What ON DELETE SET NULL runs for every deleted mailbox.
        (
            "UPDATE messages SET pending_mailbox_id = NULL WHERE pending_mailbox_id = 4",
            &["messages_by_pending"],
        ),
    ];
    for (sql, indexes) in cases {
        assert_searches(&store, sql, indexes);
    }
}
