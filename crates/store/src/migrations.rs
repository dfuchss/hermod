//! Schema migrations, tracked in SQLite's `user_version` by `rusqlite_migration`, and the guards
//! that refuse a database that is not a Hermod store, one made by a newer Hermod, and one whose
//! schema is not exactly what the migrations build.
//!
//! # Schema changes after the v1 freeze are append-only migrations
//!
//! `schema_v1.sql` (step 1) was frozen on 2026-12-11, before Hermod's first real use. Since then:
//!
//! - A committed step in [`STEPS`] is never edited, reordered or removed, and neither is the SQL
//!   file it includes. Every schema change is a new step appended at the end:
//!   `M::up(include_str!("schema_v2.sql")).foreign_key_check()` brings version 1 to 2.
//! - Every version `n` has two fixtures, each written once and never again (the writers refuse
//!   to overwrite): `tests/fixtures/v<n>/schema.sql`, its canonical dump ([`dump`];
//!   `cargo test -p hermod-store --lib -- --ignored write_frozen_dump`), and
//!   `tests/fixtures/v<n>/index.sqlite`, a store as version `n` made it
//!   (`cargo test -p hermod-store --test migrations -- --ignored`). The tests check that the
//!   steps up to `n` still build exactly that dump, and that every fixture store migrates to
//!   the fresh schema with its data.
//! - The pending steps run in one transaction with foreign keys off, so a step may rebuild a
//!   table as <https://sqlite.org/lang_altertable.html#otheralter> describes (create the new
//!   table, copy, drop the old one, rename) without cascading deletes; `foreign_key_check`
//!   makes the step fail if it left a dangling reference.
//! - A step that needs more than SQL (re-indexing mail from its blobs, say) is an
//!   `M::up_with_hook`. Changing the FTS5 configuration means such a re-index: the indexes are
//!   contentless. Step 4 is one: it reads the blobs of stand-ins ([`crate::legacy`]).
//! - A store from a newer version is refused, never downgraded: there are no down steps.

use crate::Error;
use rusqlite::{Connection, Transaction};
use rusqlite_migration::{M, MigrationDefinitionError, Migrations};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Step `n` (1-based) brings the schema from version `n - 1` to `n`. Append only (see the
/// module docs). `blobs` is the blob directory of the store migrated, for the hooks that read
/// mail; None for a schema built in memory (it has no mail).
fn steps(blobs: Option<PathBuf>) -> Vec<M<'static>> {
    vec![
        M::up(include_str!("schema_v1.sql")).foreign_key_check(),
        M::up(include_str!("schema_v2.sql")).foreign_key_check(),
        M::up(include_str!("schema_v3.sql")).foreign_key_check(),
        M::up_with_hook(
            include_str!("schema_v4.sql"),
            move |transaction: &Transaction<'_>| {
                crate::legacy::convert_stand_ins(transaction, blobs.as_deref())
            },
        )
        .foreign_key_check(),
        M::up(include_str!("schema_v5.sql")).foreign_key_check(),
        M::up(include_str!("schema_v6.sql")).foreign_key_check(),
        M::up(include_str!("schema_v7.sql")).foreign_key_check(),
        M::up(include_str!("schema_v8.sql")).foreign_key_check(),
    ]
}

/// The schema version this code builds: the number of [`steps`].
pub(crate) const LATEST_VERSION: usize = 8;

/// `PRAGMA application_id` of every Hermod store ('Hrmd'), set by step 1.
pub(crate) const APPLICATION_ID: i32 = 0x4872_6d64;

/// The migrations of a schema without mail (built in memory, or checked).
pub(crate) fn migrations() -> Migrations<'static> {
    Migrations::new(steps(None))
}

/// The migrations of the store in `data_dir`, whose hooks read its blobs.
fn migrations_of(data_dir: &Path) -> Migrations<'static> {
    Migrations::new(steps(Some(data_dir.join("blobs"))))
}

/// `PRAGMA auto_vacuum` of every store: incremental, set when it is created.
const AUTO_VACUUM_INCREMENTAL: i64 = 2;

/// Refuses, before anything is written to it, a database that is not a Hermod store (another
/// `application_id`, or none and not empty; no SQLite file at all), a store of a development
/// build from before the freeze (no `application_id`, but a schema version and Hermod's
/// `messages` table), and one made by a newer Hermod (a later schema version: this code must
/// not touch a schema it does not know, and it has no way back).
pub(crate) fn check_identity(connection: &Connection, data_dir: &Path) -> Result<(), Error> {
    let foreign = || Error::ForeignDatabase(data_dir.to_owned());
    let application_id: i32 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(|error| match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::NotADatabase) => foreign(),
            _ => error.into(),
        })?;
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let version = usize::try_from(version).map_err(|_| foreign())?;
    let (empty, has_messages): (bool, bool) = connection.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema),
                EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'messages')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if application_id == 0 && version > 0 && has_messages {
        return Err(Error::PreFreezeStore(data_dir.to_owned()));
    }
    let new_store = application_id == 0 && version == 0 && empty;
    if application_id != APPLICATION_ID && !new_store {
        return Err(foreign());
    }
    if version > LATEST_VERSION {
        return Err(Error::NewerSchema {
            path: data_dir.to_owned(),
            found: version,
            supported: LATEST_VERSION,
        });
    }
    Ok(())
}

/// Migrates the store's schema to the latest version (with foreign keys off while the steps
/// run, on afterwards), then checks that it is exactly the schema the migrations build: a store
/// whose schema was changed by other means is refused, not used with a schema the code does not
/// expect. Call [`check_identity`] first.
pub(crate) fn migrate(connection: &mut Connection, data_dir: &Path) -> Result<(), Error> {
    let mismatch = || Error::SchemaMismatch(data_dir.to_owned());
    connection.pragma_update(None, "foreign_keys", false)?;
    let migrated = migrations_of(data_dir).to_latest(connection);
    connection.pragma_update(None, "foreign_keys", true)?;
    match migrated {
        // check_identity refuses these first, with the versions.
        Err(rusqlite_migration::Error::MigrationDefinition(
            MigrationDefinitionError::DatabaseTooFarAhead,
        )) => return Err(mismatch()),
        result => result?,
    }
    let auto_vacuum: i64 = connection.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
    let encoding: String = connection.pragma_query_value(None, "encoding", |row| row.get(0))?;
    if auto_vacuum != AUTO_VACUUM_INCREMENTAL
        || encoding != "UTF-8"
        || dump(connection)? != built(LATEST_VERSION)?
    {
        return Err(mismatch());
    }
    Ok(())
}

/// The dump of a database freshly built by the steps up to `version`.
fn built(version: usize) -> Result<String, Error> {
    let mut fresh = Connection::open_in_memory()?;
    fresh.pragma_update(None, "foreign_keys", false)?;
    migrations().to_version(&mut fresh, version)?;
    dump(&fresh)
}

/// A hash of the schema's [`dump`].
pub(crate) fn fingerprint(connection: &Connection) -> Result<String, Error> {
    Ok(blake3::hash(dump(connection)?.as_bytes())
        .to_hex()
        .to_string())
}

/// The canonical dump of the schema: `application_id` and `user_version`, then every table,
/// index, trigger and view ([`schema_entries`]) with its normalized SQL, one per line (an index
/// SQLite made itself for a UNIQUE or PRIMARY KEY constraint, which has no SQL, as a comment).
pub(crate) fn dump(connection: &Connection) -> Result<String, Error> {
    let application_id: i64 =
        connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let mut lines = vec![
        format!("PRAGMA application_id = {application_id};"),
        format!("PRAGMA user_version = {version};"),
    ];
    lines.extend(
        schema_entries(connection)?
            .into_iter()
            .map(|[kind, name, table, sql]| {
                if sql.is_empty() {
                    format!("-- {kind} {name} ON {table}, made by SQLite")
                } else {
                    format!("{sql};")
                }
            }),
    );
    Ok(lines.join("\n") + "\n")
}

/// The schema as the guard compares it: type, name, table and normalized SQL
/// ([`normalize_sql`]) of every entry, ordered by type and name. Left out is what SQLite writes
/// itself and may write differently in another version: its statistics tables and the shadow
/// tables of virtual tables (FTS5 creates those with SQL of its own).
fn schema_entries(connection: &Connection) -> Result<Vec<[String; 4]>, Error> {
    let shadow_tables = connection
        .prepare("SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'shadow'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<HashSet<_>, _>>()?;
    let mut statement = connection.prepare(
        "SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_schema
         WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name",
    )?;
    let entries = statement
        .query_map([], |row| {
            Ok([
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, String>(3)?,
            ])
        })?
        .filter(|entry| {
            entry
                .as_ref()
                .map_or(true, |[_, _, table, _]| !shadow_tables.contains(table))
        })
        .map(|entry| entry.map(|[kind, name, table, sql]| [kind, name, table, normalize_sql(&sql)]))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(entries)
}

/// `sql` without comments, and with each run of whitespace outside quotes made one space (or
/// none next to parentheses, commas and semicolons): SQLite keeps a CREATE statement as it was
/// written, and ALTER TABLE edits that text in place, so its layout must not count.
pub(crate) fn normalize_sql(sql: &str) -> String {
    let mut normalized = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut space = false;
    while let Some(next) = chars.next() {
        match next {
            '-' if chars.peek() == Some(&'-') => {
                chars.find(|&skipped| skipped == '\n');
                space = true;
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = ' ';
                chars.find(|&skipped| {
                    let end = previous == '*' && skipped == '/';
                    previous = skipped;
                    end
                });
                space = true;
            }
            whitespace if whitespace.is_whitespace() => space = true,
            token => {
                let tight = |text: char| matches!(text, '(' | ')' | ',' | ';');
                if space
                    && normalized.chars().last().is_some_and(|last| !tight(last))
                    && !tight(token)
                {
                    normalized.push(' ');
                }
                space = false;
                normalized.push(token);
                if let Some(close) = closing_quote(token) {
                    copy_quoted(&mut chars, close, &mut normalized);
                }
            }
        }
    }
    normalized
}

/// The character that ends a quoted string or identifier opened by `open`.
fn closing_quote(open: char) -> Option<char> {
    match open {
        '\'' | '"' | '`' => Some(open),
        '[' => Some(']'),
        _ => None,
    }
}

/// Copies a quoted part verbatim up to its closing quote (a doubled quote is part of it).
fn copy_quoted(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    close: char,
    normalized: &mut String,
) {
    while let Some(next) = chars.next() {
        normalized.push(next);
        if next == close {
            if close != ']' && chars.peek() == Some(&close) {
                normalized.extend(chars.next());
            } else {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LATEST_VERSION, built, dump, normalize_sql};
    use std::path::PathBuf;

    /// What a frozen dump file starts with, above the dump itself.
    const FROZEN_HEADER: &str = "\
-- FROZEN. NEVER EDIT OR REWRITE THIS FILE.
--
-- The canonical dump of Hermod's store schema at this version, as the migration steps up to it
-- build it (crates/store/src/migrations.rs). Stores in use have exactly this schema. If a test
-- reports that the steps no longer build it, a frozen step was edited: undo that edit and
-- append a new step instead.

";

    fn frozen_dump_path(version: usize) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/fixtures/v{version}/schema.sql"))
    }

    /// The dump in the frozen file of `version`, without its header.
    fn frozen_dump(version: usize) -> String {
        let path = frozen_dump_path(version);
        let file = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let dump = file.strip_prefix(FROZEN_HEADER);
        dump.unwrap_or_else(|| panic!("{} lost its header", path.display()))
            .to_owned()
    }

    #[test]
    fn migrations_are_valid() {
        super::migrations().validate().unwrap();
        assert_eq!(super::steps(None).len(), LATEST_VERSION);
    }

    /// The guard of the freeze: a frozen step that was edited builds another schema.
    #[test]
    fn every_version_still_builds_its_frozen_dump() {
        for version in 1..=LATEST_VERSION {
            assert_eq!(built(version).unwrap(), frozen_dump(version), "v{version}");
        }
    }

    /// The fixture stores are what their version made.
    #[test]
    fn every_fixture_store_has_its_frozen_dump() {
        for version in 1..=LATEST_VERSION {
            let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/fixtures/v{version}/index.sqlite"));
            let copy = tempfile::NamedTempFile::new().unwrap();
            std::fs::copy(&fixture, copy.path()).unwrap();
            let store = rusqlite::Connection::open(copy.path()).unwrap();
            assert_eq!(dump(&store).unwrap(), frozen_dump(version), "v{version}");
        }
    }

    /// Writes the frozen dump of the latest version, once: when a new step is appended.
    #[test]
    #[ignore = "writes tests/fixtures; run once when a new schema version is added"]
    fn write_frozen_dump() {
        let path = frozen_dump_path(LATEST_VERSION);
        assert!(!path.exists(), "{} is frozen", path.display());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let dump = built(LATEST_VERSION).unwrap();
        std::fs::write(path, format!("{FROZEN_HEADER}{dump}")).unwrap();
    }

    /// Step 6 lists the address books and calendars stored before it: they were all synced.
    #[test]
    fn step_six_lists_the_collections_stored_before() {
        let mut store = rusqlite::Connection::open_in_memory().unwrap();
        super::migrations().to_version(&mut store, 5).unwrap();
        store
            .execute_batch(
                "INSERT INTO accounts (id) VALUES ('cloud');
                 INSERT INTO address_books (account_id, remote_id, display_name, read_only)
                     VALUES ('cloud', '/books/work/', 'Work', 1);
                 INSERT INTO calendars (account_id, remote_id, display_name, color)
                     VALUES ('cloud', '/calendars/home/', 'Home', '#00ff00');",
            )
            .unwrap();
        super::migrations().to_latest(&mut store).unwrap();
        let mut listed = store
            .prepare(
                "SELECT kind, remote_id, display_name, color, read_only FROM dav_collections
                 ORDER BY kind",
            )
            .unwrap();
        let rows: Vec<(String, String, String, Option<String>, bool)> = listed
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (
                    "address-book".to_owned(),
                    "/books/work/".to_owned(),
                    "Work".to_owned(),
                    None,
                    true
                ),
                (
                    "calendar".to_owned(),
                    "/calendars/home/".to_owned(),
                    "Home".to_owned(),
                    Some("#00ff00".to_owned()),
                    false
                ),
            ]
        );
    }

    /// Step 7 makes the Local address book, which stays: removing it or its account is
    /// refused, its contacts come and go.
    #[test]
    fn step_seven_makes_the_local_address_book_that_stays() {
        let mut store = rusqlite::Connection::open_in_memory().unwrap();
        store.pragma_update(None, "foreign_keys", true).unwrap();
        super::migrations().to_version(&mut store, 6).unwrap();
        store
            .execute_batch(
                "INSERT INTO accounts (id) VALUES ('cloud');
                 INSERT INTO address_books (account_id, remote_id) VALUES ('cloud', '/books/');",
            )
            .unwrap();
        super::migrations().to_latest(&mut store).unwrap();
        let (account, remote_id, name): (String, String, String) = store
            .query_row(
                "SELECT account_id, remote_id, display_name FROM address_books
                 WHERE account_id != 'cloud'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (account.as_str(), remote_id.as_str(), name.as_str()),
            (
                hermod_protocol::LOCAL_ACCOUNT,
                hermod_protocol::LOCAL_ADDRESS_BOOK,
                "Local"
            )
        );
        for refused in [
            "DELETE FROM accounts WHERE id = 'hermod:local'",
            "DELETE FROM address_books WHERE account_id = 'hermod:local'",
        ] {
            assert!(store.execute(refused, []).is_err(), "{refused}");
        }
        store
            .execute(
                "INSERT INTO contacts (address_book_id, remote_id, version, vcard)
                 SELECT id, 'local:1', '1', 'BEGIN:VCARD' FROM address_books
                 WHERE account_id = 'hermod:local'",
                [],
            )
            .unwrap();
        assert_eq!(
            store
                .execute("DELETE FROM contacts WHERE remote_id = 'local:1'", [])
                .unwrap(),
            1
        );
        store
            .execute("DELETE FROM accounts WHERE id = 'cloud'", [])
            .unwrap();
    }

    /// SQLite 3.55 refuses FTS5's `secure-delete` on a `contentless_delete` table (3.54, the
    /// bundled one, accepts it): a step that sets it would stop building once SQLite is updated.
    #[test]
    fn no_full_text_index_turns_secure_delete_on() {
        let mut fresh = rusqlite::Connection::open_in_memory().unwrap();
        super::migrations().to_latest(&mut fresh).unwrap();
        let mut tables = fresh
            .prepare("SELECT name FROM sqlite_schema WHERE sql LIKE 'CREATE VIRTUAL TABLE % USING fts5%'")
            .unwrap();
        let tables: Vec<String> = tables
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(tables.len() >= 2, "{tables:?}");
        for table in tables {
            let set: bool = fresh
                .query_row(
                    &format!(
                        "SELECT EXISTS (SELECT 1 FROM {table}_config WHERE k = 'secure-delete')"
                    ),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(!set, "{table}");
        }
    }

    #[test]
    fn the_layout_of_sql_does_not_count_but_quoted_text_does() {
        let written =
            "CREATE TABLE t (\n    a INTEGER, -- a note\n    b TEXT /* x */ DEFAULT ' a  b'\n)";
        let edited = "CREATE TABLE t(a INTEGER,b TEXT DEFAULT ' a  b')";
        assert_eq!(normalize_sql(written), normalize_sql(edited));
        assert_eq!(normalize_sql(edited), edited);
        assert_ne!(
            normalize_sql("CHECK (x = ' a')"),
            normalize_sql("CHECK (x = 'a')")
        );
        assert_eq!(
            normalize_sql("SELECT 'it''s  --'  ,\"a  b\"  , [c  d]"),
            "SELECT 'it''s  --',\"a  b\",[c  d]"
        );
        assert_eq!(normalize_sql("a /* unterminated"), "a");
    }
}
