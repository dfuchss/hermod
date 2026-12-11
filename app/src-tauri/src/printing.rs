//! Printing the open message. The main window's page lays it out in its print view (the only
//! part its print stylesheet shows: the headers and the body as shown, never loading anything);
//! this asks the webview to print itself. Tauri's `WebviewWindow::print`: on macOS `WKWebView`'s
//! print operation (there `window.print()` does nothing, and Tauri's replacement needs the
//! webview plugin's permission, which no window gets), on Windows `window.print()` in `WebView2`,
//! on Linux a `WebKitGTK` print operation.

/// Opens the system's print dialog for the window's page.
pub(crate) fn print(window: &tauri::WebviewWindow) -> Result<(), String> {
    if cfg!(feature = "ui-bridge") {
        // The UI tests' windows are hidden and blank, and a print dialog would come up on the
        // test machine: the tests check the call and what the page would print instead.
        return Ok(());
    }
    window
        .print()
        .map_err(|error| format!("could not print: {error}"))
}
