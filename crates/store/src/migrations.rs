//! Schema migrations, tracked in SQLite's `user_version` by `rusqlite_migration`, and the guard
//! that refuses a store whose schema is not what the migrations build.

use crate::Error;
use rusqlite::Connection;
use rusqlite_migration::{M, MigrationDefinitionError, Migrations, SchemaVersion};
use std::collections::HashSet;
use std::path::Path;

/// Step `n` brings the schema from version `n` to `n + 1`. Only ever append (see the crate docs).
pub(crate) fn migrations() -> Migrations<'static> {
    Migrations::new(vec![M::up(include_str!("schema_v1.sql"))])
}

/// `PRAGMA auto_vacuum` of every store: incremental, set when it is created.
const AUTO_VACUUM_INCREMENTAL: i64 = 2;

/// Migrates the store's schema to the latest version, then checks that it is exactly the schema
/// the migrations build: a store made from an edited migration (a development version) is
/// refused, not used with a schema the code does not expect.
pub(crate) fn migrate(connection: &mut Connection, data_dir: &Path) -> Result<(), Error> {
    let mismatch = || Error::SchemaMismatch(data_dir.to_owned());
    let migrations = migrations();
    match migrations.to_latest(connection) {
        Err(rusqlite_migration::Error::MigrationDefinition(
            MigrationDefinitionError::DatabaseTooFarAhead,
        )) => return Err(mismatch()),
        result => result?,
    }
    let auto_vacuum: i64 = connection.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
    if auto_vacuum != AUTO_VACUUM_INCREMENTAL || fingerprint(connection)? != expected(&migrations)?
    {
        return Err(mismatch());
    }
    Ok(())
}

/// The fingerprint of a store freshly built by the migrations at their latest version.
fn expected(migrations: &Migrations<'_>) -> Result<String, Error> {
    let mut fresh = Connection::open_in_memory()?;
    migrations.to_latest(&mut fresh)?;
    fingerprint(&fresh)
}

/// A hash of the schema (every table, index, trigger and view with its SQL, see
/// [`schema_entries`]) and its version.
pub(crate) fn fingerprint(connection: &Connection) -> Result<String, Error> {
    let mut hasher = blake3::Hasher::new();
    let version = match migrations().current_version(connection)? {
        SchemaVersion::NoneSet => 0,
        SchemaVersion::Inside(version) | SchemaVersion::Outside(version) => version.get(),
    };
    hasher.update(&version.to_le_bytes());
    for entry in schema_entries(connection)? {
        for text in entry {
            hasher.update(text.as_bytes());
            hasher.update(&[0]);
        }
    }
    Ok(hasher.finalize().to_hex().to_string())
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
    use super::normalize_sql;

    #[test]
    fn migrations_are_valid() {
        super::migrations().validate().unwrap();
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
