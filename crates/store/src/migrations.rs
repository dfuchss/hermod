//! Schema migrations, tracked in SQLite's `user_version` by `rusqlite_migration`, and the guard
//! that refuses a store whose schema is not what the migrations build.

use crate::Error;
use rusqlite::Connection;
use rusqlite_migration::{M, MigrationDefinitionError, Migrations, SchemaVersion};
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

/// A hash of the schema (every table, index, trigger and view with its SQL) and its version.
pub(crate) fn fingerprint(connection: &Connection) -> Result<String, Error> {
    let mut hasher = blake3::Hasher::new();
    let version = match migrations().current_version(connection)? {
        SchemaVersion::NoneSet => 0,
        SchemaVersion::Inside(version) | SchemaVersion::Outside(version) => version.get(),
    };
    hasher.update(&version.to_le_bytes());
    let mut statement = connection.prepare(
        "SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_schema
         WHERE name NOT LIKE 'sqlite_stat%' ORDER BY type, name",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        for column in 0..4 {
            let text: String = row.get(column)?;
            hasher.update(text.as_bytes());
            hasher.update(&[0]);
        }
    }
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn migrations_are_valid() {
        super::migrations().validate().unwrap();
    }
}
