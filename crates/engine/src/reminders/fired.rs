//! Which alarms were shown, so none is shown twice, also across restarts; until when the
//! alarms were looked at (per calendar where alarms of it are waiting to be announced), so
//! those missed while Hermod was not running can be told from those that were already past
//! when they were synced; and when reminders were last announced, so a
//! restart does not undo their rate limit.
//!
//! Like the rules' memory (`rules/applied.rs`), this is a JSON file in the data directory,
//! written atomically, rather than a table of the store: it is small and pruned (an entry
//! goes once its alarm can no longer come due), and the store's schema stays as it is.

use crate::error::Error;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

/// One alarm of one occurrence: the event's UID, the instance of a series (RECURRENCE-ID as
/// wall-clock seconds; None for a single event), when the occurrence starts and when the alarm
/// was due (UTC seconds; a moved event or alarm is due at another time and is shown again).
/// The start tells apart events of feeds that reuse a UID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct FiredKey {
    pub(crate) uid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recurrence: Option<i64>,
    /// 0 in a file written before the start was kept.
    #[serde(default)]
    pub(crate) start: i64,
    pub(crate) due: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    key: FiredKey,
    /// After this (UTC seconds) the alarm cannot come due again.
    expires: i64,
}

/// The file's contents.
#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    checked_until: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    held_back: BTreeMap<i64, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    announced: Option<i64>,
    #[serde(default)]
    fired: Vec<Entry>,
}

#[derive(Debug, Default)]
pub(crate) struct Fired {
    /// None: kept in memory only.
    path: Option<PathBuf>,
    checked_until: Option<i64>,
    /// Calendars (by id) looked at until an earlier time than the others: alarms of theirs
    /// were left for the next announcement.
    held_back: BTreeMap<i64, i64>,
    announced: Option<i64>,
    /// Each shown alarm with when it expires.
    entries: HashMap<FiredKey, i64>,
    changed: bool,
    /// Read from the file (or tried to): not [`Self::unloaded`].
    loaded: bool,
}

impl Fired {
    /// An empty memory of the file `path`, to be [`Self::load`]ed.
    pub(crate) fn unloaded(path: Option<PathBuf>) -> Self {
        Self {
            path,
            ..Self::default()
        }
    }

    /// Reads the file, off the async runtime; a missing or unreadable one is an empty memory
    /// (the worst then is an alarm of the last [`super::GRACE`] shown again).
    pub(crate) async fn load(path: Option<PathBuf>) -> Self {
        let fallback = path.clone();
        tokio::task::spawn_blocking(move || Self::read(path))
            .await
            .unwrap_or_else(|_| Self {
                loaded: true,
                ..Self::unloaded(fallback)
            })
    }

    pub(crate) fn loaded(&self) -> bool {
        self.loaded
    }

    fn read(path: Option<PathBuf>) -> Self {
        let file = path
            .as_deref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            checked_until: file.checked_until,
            held_back: file.held_back,
            announced: file.announced,
            entries: file
                .fired
                .into_iter()
                .map(|entry| (entry.key, entry.expires))
                .collect(),
            changed: false,
            loaded: true,
        }
    }

    pub(crate) fn contains(&self, key: &FiredKey) -> bool {
        self.entries.contains_key(key)
    }

    pub(crate) fn insert(&mut self, key: FiredKey, expires: i64) {
        self.entries.insert(key, expires);
        self.changed = true;
    }

    /// Until when (UTC seconds) the alarms of the calendar `calendar` (its id) were looked at;
    /// None before the first time.
    pub(crate) fn checked_until_in(&self, calendar: i64) -> Option<i64> {
        self.held_back
            .get(&calendar)
            .copied()
            .or(self.checked_until)
    }

    /// The alarms were looked at until `now`, those of the calendars of `held_back` until the
    /// times given there.
    pub(crate) fn set_checked_until(&mut self, now: i64, held_back: BTreeMap<i64, i64>) {
        self.checked_until = Some(now);
        self.held_back = held_back;
    }

    /// When reminders were last announced (UTC seconds); None: never.
    pub(crate) fn announced(&self) -> Option<i64> {
        self.announced
    }

    pub(crate) fn set_announced(&mut self, now: i64) {
        self.announced = Some(now);
        self.changed = true;
    }

    /// Forgets the alarms that expired before `before`.
    pub(crate) fn prune(&mut self, before: i64) {
        let count = self.entries.len();
        self.entries.retain(|_, expires| *expires >= before);
        self.changed |= self.entries.len() != count;
    }

    /// Whether entries changed since the memory was last saved ([`Self::saved`]).
    pub(crate) fn changed(&self) -> bool {
        self.changed
    }

    /// The contents of [`Self::contents`] were written.
    pub(crate) fn saved(&mut self) {
        self.changed = false;
    }

    /// The file and what to write to it (None: kept in memory only).
    pub(crate) fn contents(&self) -> Option<(PathBuf, Vec<u8>)> {
        let path = self.path.clone()?;
        let mut fired: Vec<Entry> = self
            .entries
            .iter()
            .map(|(key, expires)| Entry {
                key: key.clone(),
                expires: *expires,
            })
            .collect();
        fired.sort_by_key(|entry| (entry.key.due, entry.expires));
        let file = File {
            checked_until: self.checked_until,
            held_back: self.held_back.clone(),
            announced: self.announced,
            fired,
        };
        Some((path, serde_json::to_vec(&file).ok()?))
    }
}

/// Writes `contents` atomically to its file, unless the data directory moves (`paused`; the
/// pause is checked as the write starts and waits for it). False if the pause skipped the
/// write: the memory is still to be written.
pub(crate) async fn save(
    contents: Option<(PathBuf, Vec<u8>)>,
    paused: crate::relocation::Pause,
) -> Result<bool, Error> {
    let Some((path, bytes)) = contents else {
        return Ok(true);
    };
    tokio::task::spawn_blocking(move || {
        paused
            .unless_paused(|| crate::config::write_atomically(&path, &bytes))
            .map_or(Ok(false), |written| written.map(|()| true))
    })
    .await
    .map_err(|error| Error::StoreTask(error.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(uid: &str, due: i64) -> FiredKey {
        FiredKey {
            uid: uid.to_owned(),
            recurrence: (uid == "series").then_some(7),
            start: due + 900,
            due,
        }
    }

    /// A write the data move holds back says so, and writes nothing.
    #[tokio::test]
    async fn a_write_held_back_by_the_move_is_not_taken_for_saved() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("reminders-fired.json");
        let mut fired = Fired::load(Some(path.clone())).await;
        fired.set_announced(250);
        let paused = crate::relocation::Pause::default();
        paused.set(true);
        assert!(!save(fired.contents(), paused.clone()).await.unwrap());
        assert!(!path.exists());
        paused.set(false);
        assert!(save(fired.contents(), paused).await.unwrap());
        assert!(path.exists());
    }

    #[tokio::test]
    async fn the_memory_survives_a_restart_and_forgets_what_expired() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("reminders-fired.json");
        let mut fired = Fired::load(Some(path.clone())).await;
        assert_eq!(fired.checked_until_in(0), None);
        fired.insert(key("single", 100), 1_000);
        fired.insert(key("series", 200), 5_000);
        fired.set_checked_until(300, BTreeMap::from([(7, 280)]));
        fired.set_announced(250);
        assert!(fired.changed());
        assert!(
            save(fired.contents(), crate::relocation::Pause::default())
                .await
                .unwrap()
        );
        fired.saved();
        assert!(!fired.changed());

        let mut again = Fired::load(Some(path.clone())).await;
        assert!(again.contains(&key("single", 100)));
        assert!(again.contains(&key("series", 200)));
        assert!(!again.contains(&key("series", 100)));
        assert_eq!(again.checked_until_in(0), Some(300));
        assert_eq!(again.checked_until_in(7), Some(280));
        assert_eq!(again.checked_until_in(8), Some(300));
        assert_eq!(again.announced(), Some(250));
        again.prune(2_000);
        assert!(again.changed());
        assert!(!again.contains(&key("single", 100)));
        assert!(again.contains(&key("series", 200)));
    }

    #[tokio::test]
    async fn a_file_without_the_starts_still_loads() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("reminders-fired.json");
        std::fs::write(
            &path,
            r#"{"checked_until":300,"fired":[{"uid":"single","due":100,"expires":1000}]}"#,
        )
        .unwrap();
        let fired = Fired::load(Some(path)).await;
        assert!(fired.contains(&FiredKey {
            start: 0,
            ..key("single", 100)
        }));
    }

    #[tokio::test]
    async fn a_broken_file_is_an_empty_memory() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("reminders-fired.json");
        std::fs::write(&path, "not json").unwrap();
        let fired = Fired::load(Some(path)).await;
        assert!(!fired.contains(&key("single", 100)));
        assert_eq!(fired.checked_until_in(0), None);
    }
}
