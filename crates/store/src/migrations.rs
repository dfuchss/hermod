//! Schema migrations, tracked in SQLite's `user_version` by `rusqlite_migration`.

use rusqlite_migration::{M, Migrations};

/// Step `n` brings the schema from version `n` to `n + 1`. Only ever append.
pub(crate) fn migrations() -> Migrations<'static> {
    Migrations::new(vec![M::up(include_str!("schema_v1.sql"))])
}

#[cfg(test)]
mod tests {
    #[test]
    fn migrations_are_valid() {
        super::migrations().validate().unwrap();
    }
}
