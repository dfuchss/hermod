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

/// The file's name in the data directory.
pub(crate) const LAST_VIEW_FILE: &str = "last-view.json";

/// The file's contents.
#[derive(Debug, Serialize, Deserialize)]
struct File {
    view: LastView,
    /// The date of the selected message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_date: Option<i64>,
}

/// The file, and that one save follows the other.
#[derive(Debug)]
pub(crate) struct LastViewFile {
    path: PathBuf,
    saving: tokio::sync::Mutex<()>,
}

impl LastViewFile {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(LAST_VIEW_FILE),
            saving: tokio::sync::Mutex::default(),
        }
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

    /// Keeps `view` for the next start. Nothing is written while the data directory moves.
    pub async fn save_last_view(&self, mut view: LastView) -> Result<(), Error> {
        let _saving = self.last_view.saving.lock().await;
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
