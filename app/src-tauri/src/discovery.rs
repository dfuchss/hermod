//! The add-account dialog's search for server settings (`hermod_engine::Discoverer`): one
//! search at a time, cancellable, its steps sent to the UI as `discovery` events. Nothing is
//! saved or logged in to here; the dialog shows what was found and the user confirms it.
//!
//! The demo answers from made-up settings instead and never touches the network.

use crate::mail::CommandResult;
use crate::state::AppState;
use hermod_protocol::{Discovery, DiscoveryProgress, DiscoveryStep, event};
use std::sync::{Mutex, PoisonError};
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::oneshot;

/// The search running now, by its request number.
#[derive(Default)]
pub(crate) struct Discoveries {
    running: Mutex<Option<(u64, JoinHandle<()>)>>,
}

impl Discoveries {
    /// Keeps `task` as the running search, stopping the one before.
    fn start(&self, request: u64, task: JoinHandle<()>) {
        let previous = self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace((request, task));
        if let Some((_, previous)) = previous {
            previous.abort();
        }
    }

    /// Stops the search `request` if it is still running.
    fn cancel(&self, request: u64) {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if running.as_ref().is_some_and(|(id, _)| *id == request)
            && let Some((_, task)) = running.take()
        {
            task.abort();
        }
    }

    fn finished(&self, request: u64) {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if running.as_ref().is_some_and(|(id, _)| *id == request) {
            *running = None;
        }
    }
}

/// Searches settings for `address`; `request` names the search for its progress events and
/// for [`cancel_discovery`]. A cancelled or replaced search ends with an error.
#[tauri::command]
pub(crate) async fn discover_settings(
    app: AppHandle,
    request: u64,
    address: String,
) -> CommandResult<Discovery> {
    let provider_database = app
        .state::<AppState>()
        .engine
        .preferences()
        .discovery
        .provider_database;
    let (sender, receiver) = oneshot::channel();
    let emitter = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        let progress = move |step: &DiscoveryStep| {
            let _ = emitter.emit(
                event::DISCOVERY,
                DiscoveryProgress {
                    request,
                    step: step.clone(),
                },
            );
        };
        let found = search(&address, provider_database, &progress).await;
        let _ = sender.send(found);
    });
    let discoveries = &app.state::<AppState>().discoveries;
    discoveries.start(request, task);
    let result = receiver
        .await
        .unwrap_or_else(|_| Err("the search was cancelled".to_owned()));
    discoveries.finished(request);
    result
}

/// Stops the search `request`; it ends with an error.
#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects `State` by value; commands cannot take references"
)]
pub(crate) fn cancel_discovery(state: tauri::State<'_, AppState>, request: u64) {
    state.discoveries.cancel(request);
}

#[cfg(not(feature = "demo"))]
async fn search(
    address: &str,
    provider_database: bool,
    progress: &(dyn Fn(&DiscoveryStep) + Send + Sync),
) -> CommandResult<Discovery> {
    let discoverer = hermod_engine::Discoverer::system().map_err(|error| error.to_string())?;
    discoverer
        .discover(address, provider_database, progress)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(feature = "demo")]
async fn search(
    address: &str,
    provider_database: bool,
    progress: &(dyn Fn(&DiscoveryStep) + Send + Sync),
) -> CommandResult<Discovery> {
    crate::demo_discovery::discover(address, provider_database, progress).await
}
