//! The schema guards: stores of every older version migrate to exactly the fresh schema, and
//! a store whose schema differs, one of a newer version and a foreign database are refused.
//!
//! `fixtures/v<n>/index.sqlite` is a store as version `n` made it, written once per version by
//! `cargo test -p hermod-store --test migrations -- --ignored` when that version is added, and
//! never rewritten (the schema is frozen since v1: see `src/migrations.rs`).

use hermod_core::AccountId;
use hermod_store::{Error, Store};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// The schema version this code builds (the number of `M::up` steps).
const CURRENT_VERSION: u32 = 8;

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
    assert!(message.contains("left unchanged"), "{message}");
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

/// The `user_version` and `journal_mode` of the store in `data_dir`.
fn version_and_journal(data_dir: &Path) -> (i64, String) {
    let index = rusqlite::Connection::open(data_dir.join("index.sqlite")).expect("index");
    let version = index
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    let journal = index
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("journal_mode");
    (version, journal)
}

#[test]
fn a_store_of_a_newer_version_is_refused_not_downgraded() {
    let data_dir = TempDir::new().expect("temp dir");
    drop(Store::open(data_dir.path()).expect("fresh store"));
    let index = rusqlite::Connection::open(data_dir.path().join("index.sqlite")).unwrap();
    index.pragma_update(None, "user_version", 99).unwrap();
    drop(index);

    let refused = Store::open(data_dir.path()).err();
    assert!(
        matches!(
            &refused,
            Some(Error::NewerSchema { path, found: 99, supported })
                if path == data_dir.path() && *supported == CURRENT_VERSION as usize
        ),
        "{refused:?}"
    );
    let message = refused.map(|error| error.to_string()).unwrap();
    assert!(message.contains("newer version of Hermod"), "{message}");
    assert_eq!(version_and_journal(data_dir.path()).0, 99, "left as it was");
}

#[test]
fn a_database_of_another_application_is_refused_untouched() {
    for application_id in [0, 0x4d50_4246] {
        let data_dir = TempDir::new().expect("temp dir");
        let index = rusqlite::Connection::open(data_dir.path().join("index.sqlite")).unwrap();
        index
            .pragma_update(None, "application_id", application_id)
            .unwrap();
        index.execute("CREATE TABLE notes (text TEXT)", []).unwrap();
        drop(index);

        let refused = Store::open(data_dir.path()).err();
        assert!(
            matches!(&refused, Some(Error::ForeignDatabase(path)) if path == data_dir.path()),
            "{application_id}: {refused:?}"
        );
        // Not switched to WAL, not migrated.
        assert_eq!(
            version_and_journal(data_dir.path()),
            (0, "delete".to_owned())
        );
    }
}

/// A store of a development build from before the freeze: Hermod's tables at schema version
/// 1, but no `application_id`.
#[test]
fn a_store_from_before_the_freeze_is_refused_with_what_to_do() {
    let data_dir = TempDir::new().expect("temp dir");
    let index = rusqlite::Connection::open(data_dir.path().join("index.sqlite")).unwrap();
    index
        .execute_batch(
            "CREATE TABLE accounts (id TEXT PRIMARY KEY NOT NULL) STRICT;
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT) STRICT;
             PRAGMA user_version = 1;",
        )
        .unwrap();
    drop(index);
    let before = std::fs::read(data_dir.path().join("index.sqlite")).unwrap();

    let refused = Store::open(data_dir.path()).err();
    assert!(
        matches!(&refused, Some(Error::PreFreezeStore(path)) if path == data_dir.path()),
        "{refused:?}"
    );
    let message = refused.map(|error| error.to_string()).unwrap();
    for told in [
        "development build",
        "move that directory away",
        "start Hermod again",
    ] {
        assert!(message.contains(told), "{message}");
    }
    let after = std::fs::read(data_dir.path().join("index.sqlite")).unwrap();
    assert!(before == after, "left unchanged");
}

#[test]
fn a_file_that_is_no_database_is_refused_untouched() {
    let data_dir = TempDir::new().expect("temp dir");
    let text = "not a database, but some notes kept here by mistake\n".repeat(20);
    std::fs::write(data_dir.path().join("index.sqlite"), &text).unwrap();

    let refused = Store::open(data_dir.path()).err();
    assert!(
        matches!(&refused, Some(Error::ForeignDatabase(path)) if path == data_dir.path()),
        "{refused:?}"
    );
    let after = std::fs::read_to_string(data_dir.path().join("index.sqlite")).unwrap();
    assert_eq!(after, text);
}

#[test]
fn an_empty_database_becomes_a_store() {
    let data_dir = TempDir::new().expect("temp dir");
    drop(rusqlite::Connection::open(data_dir.path().join("index.sqlite")).unwrap());
    let store = Store::open(data_dir.path()).expect("an empty file is a new store");
    assert_eq!(store.schema_fingerprint().unwrap(), fresh_fingerprint());
}

/// Contacts stored by version 4 get the photo mark from a PHOTO property anywhere in their
/// vCard; the mark is exact from the next time they are stored.
#[test]
fn contacts_of_version_4_get_a_photo_mark() {
    let data_dir = TempDir::new().expect("temp dir");
    let path = data_dir.path().join("index.sqlite");
    std::fs::copy(fixture(4), &path).expect("copy fixture");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute(
        "INSERT INTO address_books (account_id, remote_id) VALUES ('fixture', 'book')",
        [],
    )
    .unwrap();
    for (remote_id, vcard) in [
        (
            "a.vcf",
            "BEGIN:VCARD\r\nFN:A\r\nPHOTO:data:image/png;base64,iVBORw0KGgo=\r\nEND:VCARD\r\n",
        ),
        (
            "b.vcf",
            "BEGIN:VCARD\r\nFN:B\r\nitem1.photo;ENCODING=b:iVBORw0KGgo=\r\nEND:VCARD\r\n",
        ),
        ("c.vcf", "BEGIN:VCARD\r\nFN:C\r\nEND:VCARD\r\n"),
    ] {
        old.execute(
            "INSERT INTO contacts (address_book_id, remote_id, version, vcard, display_name)
             VALUES (1, ?1, '1', ?2, upper(substr(?1, 1, 1)))",
            rusqlite::params![remote_id, vcard],
        )
        .unwrap();
    }
    drop(old);
    let store = Store::open(data_dir.path()).expect("migrated");
    let account = AccountId::new("fixture").unwrap();
    let book = store.address_books(&account).unwrap()[0].id;
    let marks: Vec<_> = store
        .contact_entries(book)
        .unwrap()
        .into_iter()
        .map(|entry| (entry.display_name.unwrap(), entry.has_photo))
        .collect();
    assert_eq!(
        marks,
        [
            ("A".to_owned(), true),
            ("B".to_owned(), true),
            ("C".to_owned(), false)
        ]
    );
}

/// Writes the fixture of the current version, once: when a new schema version is added.
#[test]
#[ignore = "writes tests/fixtures; run once when a new schema version is added"]
fn write_current_fixture() {
    let target = fixture(CURRENT_VERSION);
    assert!(!target.exists(), "{} is frozen", target.display());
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
    let scheduling = hermod_core::calendar::Scheduling {
        server: true,
        addresses: vec!["fixture@example.invalid".to_owned()],
    };
    store.set_scheduling(&account, &scheduling).unwrap();
    drop(store);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    // Closing checkpointed the WAL into the main file.
    std::fs::copy(data_dir.path().join("index.sqlite"), target).unwrap();
}

/// A closed store is told by its header alone; another app's database, a text file and an
/// empty directory are not stores.
#[test]
fn a_store_is_told_by_its_header() {
    let store_dir = TempDir::new().expect("temp dir");
    drop(Store::open(store_dir.path()).unwrap());
    assert!(hermod_store::holds_store(store_dir.path()));

    let foreign = TempDir::new().expect("temp dir");
    let index = rusqlite::Connection::open(foreign.path().join("index.sqlite")).unwrap();
    index.pragma_update(None, "application_id", 7).unwrap();
    index.execute("CREATE TABLE notes (text TEXT)", []).unwrap();
    drop(index);
    assert!(!hermod_store::holds_store(foreign.path()));

    let text = TempDir::new().expect("temp dir");
    std::fs::write(text.path().join("index.sqlite"), "notes").unwrap();
    assert!(!hermod_store::holds_store(text.path()));
    assert!(!hermod_store::holds_store(TempDir::new().unwrap().path()));
}
