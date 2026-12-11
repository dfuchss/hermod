//! The app's windows: the main window, and the navigation guard every window gets.

use tauri::menu::{Menu, MenuItem};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Runtime, Url, WebviewUrl, WebviewWindowBuilder};

/// Creates the main window from the configuration (`create: false` there) with the navigation
/// guard.
pub(crate) fn create_main(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let mut config = main_config(app)?.clone();
    config.url = page(std::mem::take(&mut config.url));
    config.visible = config.visible && shown();
    guarded(app, WebviewWindowBuilder::from_config(app, &config)?)?.build()?;
    Ok(())
}

/// The page a window loads: `url`, or a blank one in UI tests (feature `ui-bridge`), where a
/// browser shows the UI and the app's windows stay hidden.
pub(crate) fn page(url: WebviewUrl) -> WebviewUrl {
    if !cfg!(feature = "ui-bridge") {
        return url;
    }
    Url::parse("about:blank").map_or(url, WebviewUrl::External)
}

/// Whether the app's windows are shown: always, except in UI tests (see [`page`]).
pub(crate) const fn shown() -> bool {
    !cfg!(feature = "ui-bridge")
}

fn main_config<R: Runtime>(
    app: &impl Manager<R>,
) -> Result<&tauri::utils::config::WindowConfig, Box<dyn std::error::Error>> {
    app.config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .ok_or_else(|| "tauri.conf.json has no main window".into())
}

/// `builder` with the navigation guard: the window may only show the app's own pages (served
/// like the main window's), and never opens another window.
pub(crate) fn guarded<'a, R: Runtime, M: Manager<R>>(
    app: &impl Manager<R>,
    builder: WebviewWindowBuilder<'a, R, M>,
) -> Result<WebviewWindowBuilder<'a, R, M>, Box<dyn std::error::Error>> {
    let use_https_scheme = main_config(app)?.use_https_scheme;
    let mut origins = vec![app_origin(use_https_scheme)?];
    // Only a build that loads the dev server (no `custom-protocol`) may show it; a bundled
    // debug build must not.
    if tauri::is_dev() {
        origins.extend(app.config().build.dev_url.clone());
    }
    Ok(builder
        .use_https_scheme(use_https_scheme)
        .on_navigation(move |url| {
            // A clicked mail link is caught here and confirmed; the navigation never happens.
            !crate::links::intercept(url) && navigation_allowed(url, &origins)
        })
        .on_new_window(|_, _| NewWindowResponse::Deny))
}

/// The origin the webview serves the bundled app from: `tauri://localhost`, on Windows and
/// Android `http://tauri.localhost` (`https` with `useHttpsScheme`). The other scheme and any
/// other port go to the network, where `tauri.localhost` is a loopback address.
fn app_origin(use_https_scheme: bool) -> Result<Url, url::ParseError> {
    let origin = if cfg!(any(windows, target_os = "android")) {
        if use_https_scheme {
            "https://tauri.localhost/"
        } else {
            "http://tauri.localhost/"
        }
    } else {
        "tauri://localhost/"
    };
    Url::parse(origin)
}

/// Whether a window may navigate to `url`: one of `origins` (scheme, host and port all
/// equal) or the empty documents the mail iframe (`srcdoc`) is made of. Everything else is
/// denied.
fn navigation_allowed(url: &Url, origins: &[Url]) -> bool {
    if url.scheme() == "about" {
        return matches!(url.as_str(), "about:blank" | "about:srcdoc");
    }
    origins.iter().any(|origin| {
        url.scheme() == origin.scheme()
            && url.host_str() == origin.host_str()
            && url.port_or_known_default() == origin.port_or_known_default()
    })
}

/// Id of the app menu's Quit item, which replaces the predefined one.
pub(crate) const QUIT_MENU_ID: &str = "hermod-quit";

/// The default menu, with a Quit item of Hermod's own (Cmd+Q): the predefined one terminates
/// the app at once, before compose windows can save their drafts ([`crate::compose::quit`]).
pub(crate) fn app_menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let menu = Menu::default(app)?;
    for item in menu.items()? {
        let Some(submenu) = item.as_submenu() else {
            continue;
        };
        for (position, entry) in submenu.items()?.iter().enumerate() {
            let is_quit = entry
                .as_predefined_menuitem()
                .and_then(|predefined| predefined.text().ok())
                .is_some_and(|text| text.trim_start_matches('&').starts_with("Quit"));
            if is_quit {
                let quit =
                    MenuItem::with_id(app, QUIT_MENU_ID, "Quit Hermod", true, Some("CmdOrCtrl+Q"))?;
                submenu.remove_at(position)?;
                submenu.insert(&quit, position)?;
            }
        }
    }
    Ok(menu)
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

    fn allowed(url: &str, origins: &[&str]) -> bool {
        let origins: Vec<Url> = origins
            .iter()
            .map(|origin| Url::parse(origin).unwrap())
            .collect();
        navigation_allowed(&Url::parse(url).unwrap(), &origins)
    }

    #[test]
    fn only_the_apps_own_origin_is_shown() {
        let app = ["tauri://localhost/"];
        for own in [
            "tauri://localhost/",
            "tauri://localhost/index.html",
            "TAURI://localhost/",
            "about:blank",
            "about:srcdoc",
        ] {
            assert!(allowed(own, &app), "{own}");
        }
        for foreign in [
            "https://example.org/",
            "http://localhost:1420/",
            "http://tauri.localhost/",
            "tauri://localhost:8080/",
            // The host of a custom scheme is opaque and kept as written; denied to be safe.
            "tauri://LOCALHOST/",
            "tauri://evil/",
            "tauri://localhost.evil.org/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,x",
            "blob:tauri://localhost/x",
            "mailto:a@example.org",
            "about:config",
            "about:blank#x",
        ] {
            assert!(!allowed(foreign, &app), "{foreign}");
        }
    }

    /// On Windows only the configured scheme on the default port is served by the webview;
    /// the other scheme or another port reaches whatever listens on loopback.
    #[test]
    fn the_windows_origin_needs_its_scheme_and_port() {
        let app = ["http://tauri.localhost/"];
        assert!(allowed("http://tauri.localhost/index.html", &app));
        assert!(allowed("http://tauri%2Elocalhost/", &app));
        assert!(allowed("http://tauri.localhost:80/", &app));
        for foreign in [
            "https://tauri.localhost/",
            "http://tauri.localhost:8080/",
            "http://tauri.localhost.evil.org/",
            "http://tauri.localhost@evil.org/",
        ] {
            assert!(!allowed(foreign, &app), "{foreign}");
        }
    }

    #[test]
    fn the_dev_server_is_allowed_only_with_its_url() {
        let dev = ["tauri://localhost/", "http://localhost:1420"];
        assert!(allowed("http://localhost:1420/index.html", &dev));
        assert!(!allowed("http://localhost:1421/", &dev));
        assert!(!allowed("http://127.0.0.1:1420/", &dev));
        assert!(!allowed("https://localhost:1420/", &dev));
    }

    #[test]
    fn the_app_origin_parses() {
        assert!(app_origin(false).is_ok());
        assert!(app_origin(true).is_ok());
    }

    /// The release webview fetches the UI's wasm module from the app origin, which `connect-src`
    /// governs; without `'self'` there the release app opened a blank window (dev builds do not
    /// apply the CSP, so only the bundle showed it).
    #[test]
    fn the_csp_lets_the_release_ui_fetch_its_wasm() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let csp = conf["app"]["security"]["csp"].as_str().unwrap();
        let connect = csp
            .split(';')
            .map(str::trim)
            .find(|directive| directive.starts_with("connect-src"))
            .unwrap();
        assert!(
            connect.split_whitespace().any(|source| source == "'self'"),
            "{connect}"
        );
    }
}
