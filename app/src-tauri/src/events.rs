//! Every event the backend sends to the UI goes through here. The event names are constants in
//! `hermod-protocol`, shared with the UI.
//!
//! A UI that misses an event only shows stale data; the backend never depends on delivery, so
//! emit errors are ignored.

use hermod_protocol::event;
use tauri::{AppHandle, Emitter};

/// `app-ready`: the backend finished starting up.
pub(crate) fn app_ready(app: &AppHandle) {
    let _ = app.emit(event::APP_READY, ());
}
