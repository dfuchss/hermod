//! The view that was open when Hermod was closed, for the next start.
//!
//! Like the memories of the rules and the reminders this is a JSON file in the data directory,
//! written atomically. There it belongs to the store whose message it names (another data
//! directory has its own), moves along with it, and the settings export leaves it out. A
//! message is named by its id: the store never gives an id twice, and mail listed again after
//! its mailbox's UIDVALIDITY changed gets new ones, so an old id finds nothing rather than
//! another message. Its date is kept to tell a store that was made anew beside an old file.

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::MessageId;
use hermod_protocol::LastView;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// The file's name in the data directory.
pub(crate) const LAST_VIEW_FILE: &str = "last-view.json";

/// How long the view stays as it is before it is written: a walk through the list with the
/// arrow keys is one write.
const SAVE_PAUSE: Duration = Duration::from_millis(400);

/// The file's contents.
#[derive(Debug, Serialize, Deserialize)]
struct File {
    view: LastView,
    /// The date of the selected message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_date: Option<i64>,
}

/// The view that is not written yet, and how many there were.
#[derive(Debug, Default)]
struct Waiting {
    view: Option<LastView>,
    count: u64,
}

/// The file, what waits to be written to it, and that one write follows the other.
#[derive(Debug)]
pub(crate) struct LastViewFile {
    path: PathBuf,
    waiting: Mutex<Waiting>,
    saving: tokio::sync::Mutex<()>,
}

impl LastViewFile {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(LAST_VIEW_FILE),
            waiting: Mutex::default(),
            saving: tokio::sync::Mutex::default(),
        }
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The contents of the file at `path`; None if it is missing or not readable as one.
fn read(path: &Path) -> Option<File> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

impl<C: Connector> Engine<C> {
    /// The view saved last; None without one (or with an unreadable file). Its message is left
    /// out if it is no longer stored.
    pub async fn last_view(&self) -> Option<LastView> {
        // The main window can open again right after it was closed.
        let _ = self.flush_last_view().await;
        let path = self.last_view.path.clone();
        let File {
            mut view,
            message_date,
        } = tokio::task::spawn_blocking(move || read(&path))
            .await
            .ok()
            .flatten()?;
        if let Some(message) = view.message
            && self.date_of(message).await != message_date
        {
            view.message = None;
        }
        Some(view)
    }

    /// Keeps `view` for the next start: written once no other followed for [`SAVE_PAUSE`], or
    /// when the engine shuts down. Returns when it is written or another one took its place.
    pub async fn save_last_view(&self, view: LastView) -> Result<(), Error> {
        let mine = {
            let mut waiting = self.last_view.waiting();
            waiting.view = Some(view);
            waiting.count += 1;
            waiting.count
        };
        tokio::time::sleep(SAVE_PAUSE).await;
        if self.last_view.waiting().count != mine {
            return Ok(());
        }
        self.flush_last_view().await
    }

    /// Writes the view that waits, if one does. If that fails it goes on waiting, unless there
    /// is a newer one. Nothing is written while the data directory moves.
    pub(crate) async fn flush_last_view(&self) -> Result<(), Error> {
        let _saving = self.last_view.saving.lock().await;
        if self.is_relocating() {
            return Ok(());
        }
        let Some(view) = self.last_view.waiting().view.take() else {
            return Ok(());
        };
        let written = self.write_last_view(view.clone()).await;
        if written.is_err() {
            self.last_view.waiting().view.get_or_insert(view);
        }
        written
    }

    async fn write_last_view(&self, mut view: LastView) -> Result<(), Error> {
        let message_date = match view.message {
            Some(message) => self.date_of(message).await,
            None => None,
        };
        // Deleted meanwhile.
        view.message = view.message.filter(|_| message_date.is_some());
        let file = File { view, message_date };
        let bytes = serde_json::to_vec(&file).map_err(|error| Error::Config {
            path: self.last_view.path.clone(),
            reason: error.to_string(),
        })?;
        let (path, paused) = (self.last_view.path.clone(), self.relocating.clone());
        tokio::task::spawn_blocking(move || {
            paused
                .unless_paused(|| crate::config::write_atomically(&path, &bytes))
                .unwrap_or(Ok(()))
        })
        .await
        .map_err(|error| Error::StoreTask(error.to_string()))?
    }

    /// The date of the message `id` (its header's, else when it arrived); None if it is not
    /// stored.
    async fn date_of(&self, id: i64) -> Option<i64> {
        let found = self.message_summaries(vec![MessageId(id)]).await.ok()?;
        found.first().map(|summary| summary.date)
    }
}
