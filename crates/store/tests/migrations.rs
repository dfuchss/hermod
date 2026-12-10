//! The schema guard: stores of an older version migrate to exactly the fresh schema, and a
//! store whose schema differs is refused.
//!
//! `fixtures/v<n>/index.sqlite` is a store as version `n` made it, written by
//! `cargo test -p hermod-store --test migrations -- --ignored`. Until the baseline is frozen,
//! the v1 fixture is rewritten with it; after that, a fixture is written once per version and
//! never rewritten.

use hermod_core::AccountId;
use hermod_store::{Error, Store};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// The schema version this code builds (the number of `M::up` steps).
const CURRENT_VERSION: u32 = 1;

fn fixture(version: u32) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/v{version}/index.sqlite"))
}

fn fresh_fingerprint() -> String {
    let data_dir = TempDir::new().expect("temp dir");
    Store::open(data_dir.path())
        .expect("fresh store")
        .schema_fingerprint()
        .expect("fingerprint")
}

#[test]
fn every_fixture_migrates_to_the_fresh_schema() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut checked = 0;
    for version in 1.. {
        let path = fixture(version);
        if !path.exists() {
            break;
        }
        let data_dir = TempDir::new().expect("temp dir");
        std::fs::copy(&path, data_dir.path().join("index.sqlite")).expect("copy fixture");
        let store = Store::open(data_dir.path()).expect("migrated fixture opens");
        assert_eq!(
            store.schema_fingerprint().unwrap(),
            fresh_fingerprint(),
            "v{version}"
        );
        // Its data came along.
        let account = AccountId::new("fixture").unwrap();
        assert_eq!(store.mailboxes(&account).unwrap()[0].message_count, 1);
        checked += 1;
    }
    assert!(checked > 0, "no fixture in {}", fixtures.display());
}

#[test]
fn a_store_with_another_schema_is_refused() {
    let data_dir = TempDir::new().expect("temp dir");
    drop(Store::open(data_dir.path()).expect("fresh store"));
    let index = rusqlite::Connection::open(data_dir.path().join("index.sqlite")).unwrap();
    index
        .execute("CREATE INDEX stray ON messages (subject)", [])
        .unwrap();
    drop(index);

    let refused = Store::open(data_dir.path());
    assert!(
        matches!(&refused, Err(Error::SchemaMismatch(path)) if path == data_dir.path()),
        "{:?}",
        refused.err()
    );
    let message = refused.err().map(|error| error.to_string()).unwrap();
    assert!(message.contains("delete that directory"), "{message}");
}

#[test]
fn the_layout_of_the_schema_and_shadow_tables_written_by_sqlite_do_not_count() {
    let data_dir = TempDir::new().expect("temp dir");
    drop(Store::open(data_dir.path()).expect("fresh store"));
    let index = rusqlite::Connection::open(data_dir.path().join("index.sqlite")).unwrap();
    // As another SQLite version (or an ALTER TABLE) may have written them: the CREATE TABLE
    // laid out differently, and FTS5's own shadow table with other (equivalent) SQL.
    index.pragma_update(None, "writable_schema", true).unwrap();
    let rewritten = index
        .execute(
            "UPDATE sqlite_schema SET sql = replace(replace(sql, '(', ' (  '), ',', ' ,')
             WHERE name = 'accounts'",
            [],
        )
        .unwrap();
    let shadow = index
        .execute(
            "UPDATE sqlite_schema SET sql = sql || ' ' WHERE name = 'message_search_config'",
            [],
        )
        .unwrap();
    assert_eq!((rewritten, shadow), (1, 1));
    index.pragma_update(None, "writable_schema", false).unwrap();
    drop(index);

    let store = Store::open(data_dir.path()).expect("still the same schema");
    assert_eq!(store.schema_fingerprint().unwrap(), fresh_fingerprint());
}

#[test]
fn a_store_of_a_newer_version_is_refused() {
    let data_dir = TempDir::new().expect("temp dir");
    drop(Store::open(data_dir.path()).expect("fresh store"));
    let index = rusqlite::Connection::open(data_dir.path().join("index.sqlite")).unwrap();
    index.pragma_update(None, "user_version", 99).unwrap();
    drop(index);

    assert!(matches!(
        Store::open(data_dir.path()),
        Err(Error::SchemaMismatch(_))
    ));
}

/// Writes the fixture of the current version (once, when it is frozen).
#[test]
#[ignore = "writes tests/fixtures; run once when a schema version is frozen"]
fn write_current_fixture() {
    let data_dir = TempDir::new().expect("temp dir");
    let mut store = Store::open(data_dir.path()).expect("fresh store");
    let account = AccountId::new("fixture").unwrap();
    store.upsert_account(&account).unwrap();
    let inbox = store.upsert_mailbox(&account, "INBOX", Some('/')).unwrap();
    let message = hermod_store::NewMessage {
        uid: hermod_core::Uid(1),
        flags: hermod_core::Flags::default(),
        internal_date: 1_700_000_000,
        raw: b"Subject: fixture\r\n\r\nfixture\r\n",
        envelope: hermod_store::Envelope {
            subject: Some("fixture".to_owned()),
            ..hermod_store::Envelope::default()
        },
        body_text: "fixture",
        has_attachments: false,
    };
    store.insert_messages(inbox, &[message]).unwrap();
    drop(store);
    let target = fixture(CURRENT_VERSION);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    // Closing checkpointed the WAL into the main file.
    std::fs::copy(data_dir.path().join("index.sqlite"), target).unwrap();
}
