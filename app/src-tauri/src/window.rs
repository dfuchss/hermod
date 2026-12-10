//! Bringing the main window forward.

use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Url, WebviewWindowBuilder};

/// Creates the main window from the configuration (`create: false` there) with the navigation
/// guard: it may only show the app's own pages, and never opens another window.
pub(crate) fn create_main(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .ok_or("tauri.conf.json has no main window")?;
    let dev_url = if cfg!(debug_assertions) {
        app.config().build.dev_url.clone()
    } else {
        None
    };
    WebviewWindowBuilder::from_config(app, config)?
        .on_navigation(move |url| navigation_allowed(url, dev_url.as_ref()))
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .build()?;
    Ok(())
}

/// Whether the main window may navigate to `url`: the app's own origin (`tauri://localhost`,
/// `http(s)://tauri.localhost`), the dev server in debug builds, and the empty documents the
/// mail iframe (`srcdoc`) is made of. Everything else is denied.
fn navigation_allowed(url: &Url, dev_url: Option<&Url>) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => {
            url.host_str() == Some("tauri.localhost")
                || dev_url.is_some_and(|dev| url.origin() == dev.origin())
        }
        "about" => matches!(url.as_str(), "about:blank" | "about:srcdoc"),
        _ => false,
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(url: &str, dev: Option<&str>) -> bool {
        let dev = dev.map(|dev| Url::parse(dev).unwrap());
        navigation_allowed(&Url::parse(url).unwrap(), dev.as_ref())
    }

    #[test]
    fn only_the_apps_own_origin_is_shown() {
        for own in [
            "tauri://localhost/",
            "tauri://localhost/index.html",
            "http://tauri.localhost/",
            "https://tauri.localhost/x",
            "about:blank",
            "about:srcdoc",
        ] {
            assert!(allowed(own, None), "{own}");
        }
        for foreign in [
            "https://example.org/",
            "http://localhost:1420/",
            "http://tauri.localhost.evil.org/",
            "tauri://evil/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,x",
            "mailto:a@example.org",
            "about:config",
        ] {
            assert!(!allowed(foreign, None), "{foreign}");
        }
    }

    #[test]
    fn the_dev_server_is_allowed_only_with_its_url() {
        let dev = Some("http://localhost:1420");
        assert!(allowed("http://localhost:1420/index.html", dev));
        assert!(!allowed("http://localhost:1421/", dev));
        assert!(!allowed("http://127.0.0.1:1420/", dev));
        assert!(!allowed("https://localhost:1420/", dev));
    }
}
