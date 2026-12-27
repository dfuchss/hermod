//! The sync of one collection (address book or calendar), shared by contacts and calendars.
//!
//! A sync asks the backend for the changes since the stored token (or for everything); a
//! token the server no longer accepts starts over once without one. Changed items whose stored
//! version differs are fetched in batches, each batch stored in one transaction; the token is
//! stored last, so an interrupted sync repeats its work instead of missing changes.

use crate::error::Error;
use crate::store_handle::StoreHandle;
use hermod_core::collections::{BackendError, Changes, CollectionBackend, ItemVersion, RemoteItem};
use hermod_protocol::ItemCounts;
use hermod_store::Store;
use std::collections::{HashMap, HashSet};

/// Items fetched and stored per step.
const FETCH_BATCH: usize = 100;

/// Where the items of one collection are stored.
pub(crate) trait Collection: Clone + Send + 'static {
    /// The stored sync token and the stored version of each item by remote id.
    fn sync_state(&self, store: &Store) -> Result<SyncState, Error>;

    /// The remote ids of items with waiting changes (left alone: neither fetched, stored nor
    /// removed).
    fn dirty(&self, store: &Store) -> Result<HashSet<String>, Error>;

    /// Stores the fetched items and drops the removed ones (remote ids) in one transaction;
    /// returns how many items were unreadable (stored all the same, so they are not fetched
    /// again and again).
    fn store_changes(
        &self,
        store: &mut Store,
        items: Vec<RemoteItem>,
        removals: Vec<String>,
    ) -> Result<u32, hermod_store::Error>;

    /// Where the next sync continues (None: list everything again).
    fn set_sync_token(&self, store: &Store, token: Option<&str>)
    -> Result<(), hermod_store::Error>;
}

/// What a sync starts from.
pub(crate) struct SyncState {
    pub(crate) token: Option<String>,
    pub(crate) stored: HashMap<String, String>,
}

/// Brings one collection up to date; returns what changed.
pub(crate) async fn sync_collection<B: CollectionBackend, K: Collection>(
    backend: &mut B,
    store: &StoreHandle,
    collection: K,
    remote: &str,
) -> Result<ItemCounts, Error> {
    let target = collection.clone();
    let (SyncState { token, stored }, dirty) = store
        .try_run(move |store| Ok((target.sync_state(store)?, target.dirty(store)?)))
        .await?;
    let (set, reset) = match backend.changes(remote, token.as_deref()).await {
        Err(BackendError::InvalidSyncToken) if token.is_some() => {
            (backend.changes(remote, None).await?, true)
        }
        other => (other?, false),
    };
    let mut plan = plan(set.changes, &stored);
    // The user's waiting change wins until the replay settles it (see `dav_queue.rs`).
    plan.fetch.retain(|id| !dirty.contains(id));
    plan.removals.retain(|id| !dirty.contains(id));
    let mut counts = ItemCounts {
        reset,
        ..ItemCounts::default()
    };
    let mut removals = plan.removals;
    for batch in plan.fetch.chunks(FETCH_BATCH) {
        let mut items = backend.fetch(remote, batch).await?;
        // Only what was asked for: a backend must not slip other items in.
        items.retain(|item| batch.contains(&item.id));
        // Gone between the listing and the fetch.
        let returned: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
        removals.extend(
            batch
                .iter()
                .filter(|id| !returned.contains(id.as_str()) && stored.contains_key(*id))
                .cloned(),
        );
        count(&mut counts.changed, items.len());
        count(&mut counts.removed, removals.len());
        let removed = std::mem::take(&mut removals);
        let target = collection.clone();
        let skipped = store
            .try_run(move |store| store_unless_dirty(&target, store, items, removed))
            .await?;
        counts.skipped = counts.skipped.saturating_add(skipped);
    }
    count(&mut counts.removed, removals.len());
    let token = set.token;
    store
        .try_run(move |store| {
            store_unless_dirty(&collection, store, Vec::new(), removals)?;
            Ok(collection.set_sync_token(store, token.as_deref())?)
        })
        .await?;
    Ok(counts)
}

/// Stores a step of the sync, but leaves alone what the user changed since the sync began: the
/// replay of that change finds the server's newer version and lets the user choose.
fn store_unless_dirty<K: Collection>(
    collection: &K,
    store: &mut Store,
    mut items: Vec<RemoteItem>,
    mut removals: Vec<String>,
) -> Result<u32, Error> {
    let dirty = collection.dirty(store)?;
    items.retain(|item| !dirty.contains(&item.id));
    removals.retain(|id| !dirty.contains(id));
    Ok(collection.store_changes(store, items, removals)?)
}

/// What to fetch and what to remove to catch up with `changes`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    fetch: Vec<String>,
    removals: Vec<String>,
}

fn plan(changes: Changes, stored: &HashMap<String, String>) -> Plan {
    let outdated = |item: &ItemVersion| stored.get(&item.id) != Some(&item.version);
    match changes {
        Changes::Delta { changed, deleted } => Plan {
            fetch: changed
                .iter()
                .filter(|item| outdated(item))
                .map(|item| item.id.clone())
                .collect(),
            removals: deleted
                .into_iter()
                .filter(|id| stored.contains_key(id))
                .collect(),
        },
        Changes::Complete(items) => {
            let listed: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
            Plan {
                fetch: items
                    .iter()
                    .filter(|item| outdated(item))
                    .map(|item| item.id.clone())
                    .collect(),
                removals: stored
                    .keys()
                    .filter(|id| !listed.contains(id.as_str()))
                    .cloned()
                    .collect(),
            }
        }
    }
}

fn count(counter: &mut u32, more: usize) {
    *counter = counter.saturating_add(u32::try_from(more).unwrap_or(u32::MAX));
}

/// Whether a failure in one collection ends the whole sync: the server refused the login or
/// the connection, or the store failed; every other collection would fail the same way.
pub(crate) fn ends_the_sync(error: &Error) -> bool {
    match error {
        Error::Backend(error) => matches!(
            error,
            BackendError::Unauthorized
                | BackendError::Tls(_)
                | BackendError::Configuration(_)
                | BackendError::Redirected { .. }
        ),
        Error::CollectionsFailed { .. } => false,
        _ => true,
    }
}

/// Collections that failed to sync while the others went on.
#[derive(Default)]
pub(crate) struct Failures {
    names: Vec<String>,
    first: Option<String>,
}

impl Failures {
    pub(crate) fn add(&mut self, name: String, error: &Error) {
        self.names.push(name);
        self.first.get_or_insert_with(|| error.to_string());
    }

    /// Fails (naming the collections) if any failed.
    pub(crate) fn into_result(self) -> Result<(), Error> {
        match self.first {
            None => Ok(()),
            Some(first) => Err(Error::CollectionsFailed {
                names: self.names.join(", "),
                first,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(id: &str, version: &str) -> ItemVersion {
        ItemVersion {
            id: id.to_owned(),
            version: version.to_owned(),
        }
    }

    fn stored() -> HashMap<String, String> {
        [("a", "1"), ("b", "1"), ("c", "1")]
            .into_iter()
            .map(|(id, version)| (id.to_owned(), version.to_owned()))
            .collect()
    }

    #[test]
    fn a_delta_fetches_only_newer_versions_and_removes_only_stored_items() {
        let changes = Changes::Delta {
            changed: vec![version("a", "1"), version("b", "2"), version("d", "1")],
            deleted: vec!["c".to_owned(), "never-seen".to_owned()],
        };
        assert_eq!(
            plan(changes, &stored()),
            Plan {
                fetch: vec!["b".to_owned(), "d".to_owned()],
                removals: vec!["c".to_owned()],
            }
        );
    }

    #[test]
    fn a_complete_listing_removes_whatever_it_does_not_list() {
        let changes = Changes::Complete(vec![version("a", "1"), version("b", "2")]);
        assert_eq!(
            plan(changes, &stored()),
            Plan {
                fetch: vec!["b".to_owned()],
                removals: vec!["c".to_owned()],
            }
        );
    }

    #[test]
    fn only_login_connection_and_store_failures_end_the_sync() {
        assert!(ends_the_sync(&Error::Backend(BackendError::Unauthorized)));
        assert!(!ends_the_sync(&Error::Backend(BackendError::Unavailable(
            "503".to_owned()
        ))));
        assert!(!ends_the_sync(&Error::Backend(BackendError::Server(
            "400".to_owned()
        ))));
        assert!(ends_the_sync(&Error::StoreTask("panicked".to_owned())));
    }
}
