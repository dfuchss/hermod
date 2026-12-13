//! Which rule already ran on which mail, so no rule runs twice on the same message: on new
//! mail and on demand alike. A message is known by the hash of its bytes, which every copy of
//! it shares (moved, copied, or downloaded again after a server renumbered its folder), so the
//! store's schema needs no column for it. The memory is a JSON file in the data directory,
//! written atomically; it keeps the newest [`LIMIT`] entries.

use crate::error::Error;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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
    /// Set while the data directory is being moved: the memory stays in memory.
    paused: Arc<AtomicBool>,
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

    /// Writes nothing while `paused` is set.
    pub(crate) fn pausing(mut self, paused: Arc<AtomicBool>) -> Self {
        self.paused = paused;
        self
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

    /// The messages with the hashes `renamed` (old, new) got other bytes: a body downloaded
    /// for a message stored by its header, or dropped again to free space. What a rule did
    /// to one under its old hash counts for its new hash too. True if anything was added.
    pub(crate) fn carry_over(&mut self, renamed: &[(String, String)]) -> bool {
        self.load();
        if renamed.is_empty() {
            return false;
        }
        let renamed: std::collections::HashMap<&str, &str> = renamed
            .iter()
            .map(|(old, new)| (old.as_str(), new.as_str()))
            .collect();
        let added: Vec<String> = self
            .order
            .iter()
            .filter_map(|entry| {
                let (rule, hash) = entry.rsplit_once(' ')?;
                Some(self::entry(rule, renamed.get(hash)?))
            })
            .collect();
        let mut changed = false;
        for entry in added {
            if let Some((rule, hash)) = entry.rsplit_once(' ') {
                changed |= !self.contains(rule, hash);
                self.insert(rule, hash);
            }
        }
        changed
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
        if self.paused.load(Ordering::SeqCst) {
            return Ok(());
        }
        let file = File {
            applied: self.order.iter().cloned().collect(),
        };
        crate::config::write_atomically(path, &serde_json::to_vec(&file)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While the data directory moves, the memory is not written (the copy would differ).
    #[test]
    fn nothing_is_written_while_paused() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("rules-applied.json");
        let paused = Arc::new(AtomicBool::new(true));
        let mut applied = Applied::new(Some(path.clone())).pausing(Arc::clone(&paused));
        applied.insert("r1", "aa");
        applied.save().unwrap();
        assert!(!path.exists());
        paused.store(false, Ordering::SeqCst);
        applied.save().unwrap();
        assert!(path.exists());
    }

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
    fn what_a_rule_did_counts_for_the_message_with_its_new_bytes() {
        let mut applied = Applied::new(None);
        applied.insert("r1", "header");
        applied.insert("r2", "other");
        let renamed = [("header".to_owned(), "full".to_owned())];
        assert!(applied.carry_over(&renamed));
        assert!(applied.contains("r1", "full") && applied.contains("r1", "header"));
        assert!(!applied.contains("r2", "full"));
        assert!(!applied.carry_over(&renamed), "once");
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
