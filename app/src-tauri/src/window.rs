//! Bringing the main window forward.

use tauri::{AppHandle, Manager};

/// Shows, un-minimizes and focuses the main window (a second launch, a `mailto:` link).
pub(crate) fn focus_main(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    // A window that cannot be shown or focused is not worth an error: the mail is not lost.
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}
