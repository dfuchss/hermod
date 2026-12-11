//! Which rule already ran on which mail, so no rule runs twice on the same message: on new
//! mail and on demand alike. A message is known by the hash of its bytes, which every copy of
//! it shares (moved, copied, or downloaded again after a server renumbered its folder), so the
//! store's schema needs no column for it. The memory is a JSON file in the data directory,
//! written atomically; it keeps the newest [`LIMIT`] entries.

use crate::error::Error;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;

/// Entries kept; the oldest go first (mail that old has long been sorted).
const LIMIT: usize = 50_000;

/// The file's contents.
#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    /// `<rule id> <message hash>`, oldest first.
    applied: Vec<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Applied {
    /// None: kept in memory only (an engine without a data directory of its own).
    path: Option<PathBuf>,
    loaded: bool,
    order: VecDeque<String>,
    known: HashSet<String>,
}

fn entry(rule: &str, hash: &str) -> String {
    format!("{rule} {hash}")
}

impl Applied {
    pub(crate) fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            ..Self::default()
        }
    }

    /// Reads the file once; a missing or unreadable file is an empty memory (the worst then
    /// is a rule running again on mail it handled).
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let Some(path) = &self.path else {
            return;
        };
        let file = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
            .unwrap_or_default();
        self.order = file.applied.into();
        self.known = self.order.iter().cloned().collect();
    }

    /// Whether `rule` ran on the message with the hash `hash`.
    pub(crate) fn contains(&mut self, rule: &str, hash: &str) -> bool {
        self.load();
        self.known.contains(&entry(rule, hash))
    }

    pub(crate) fn insert(&mut self, rule: &str, hash: &str) {
        self.load();
        let entry = entry(rule, hash);
        if self.known.insert(entry.clone()) {
            self.order.push_back(entry);
        }
        while self.order.len() > LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                self.known.remove(&oldest);
            }
        }
    }

    /// Forgets that `rule` ran on the message (its changes were undone).
    pub(crate) fn remove(&mut self, rule: &str, hash: &str) {
        self.load();
        let entry = entry(rule, hash);
        if self.known.remove(&entry) {
            self.order.retain(|known| *known != entry);
        }
    }

    /// Forgets the entries of rules other than `kept` (deleted rules).
    pub(crate) fn keep_rules(&mut self, kept: &HashSet<&str>) {
        self.load();
        self.order.retain(|entry| {
            entry
                .rsplit_once(' ')
                .is_some_and(|(rule, _)| kept.contains(rule))
        });
        self.known = self.order.iter().cloned().collect();
    }

    /// Writes the memory to its file (atomically, readable by the user alone).
    pub(crate) fn save(&self) -> Result<(), Error> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = File {
            applied: self.order.iter().cloned().collect(),
        };
        crate::config::write_atomically(path, &serde_json::to_vec(&file)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_survive_a_restart_and_deleted_rules_are_forgotten() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("rules-applied.json");
        let mut applied = Applied::new(Some(path.clone()));
        assert!(!applied.contains("r1", "aa"));
        applied.insert("r1", "aa");
        applied.insert("r2", "aa");
        applied.save().unwrap();

        let mut again = Applied::new(Some(path.clone()));
        assert!(again.contains("r1", "aa"));
        assert!(again.contains("r2", "aa"));
        assert!(!again.contains("r1", "bb"));
        again.keep_rules(&HashSet::from(["r2"]));
        assert!(!again.contains("r1", "aa"));
        assert!(again.contains("r2", "aa"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn a_broken_file_is_an_empty_memory() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("rules-applied.json");
        std::fs::write(&path, "not json").unwrap();
        let mut applied = Applied::new(Some(path));
        assert!(!applied.contains("r1", "aa"));
    }
}
