//! The app's windows: the main window, where the other windows open, and the navigation guard
//! every window gets.

use crate::events::MAIN_WINDOW;
use tauri::menu::{Menu, MenuItem};
use tauri::webview::NewWindowResponse;
use tauri::{
    AppHandle, LogicalSize, Manager, PhysicalPosition, Runtime, Url, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder, MessageDialogBuilder};

/// Creates the main window from the configuration (`create: false` there) with the navigation
/// guard: at start, and again when it was closed while a compose window kept Hermod running.
/// Its label stays `main`, which its capability (`capabilities/main.json`) is bound to.
pub(crate) fn create_main<R: Runtime, M: Manager<R>>(
    app: &M,
) -> Result<WebviewWindow<R>, Box<dyn std::error::Error>> {
    let mut config = main_config(app)?.clone();
    config.url = page(std::mem::take(&mut config.url));
    config.visible = config.visible && shown();
    Ok(guarded(app, WebviewWindowBuilder::from_config(app, &config)?)?.build()?)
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
        .find(|window| window.label == MAIN_WINDOW)
        .ok_or_else(|| "tauri.conf.json has no main window".into())
}

/// How far each further child window opens right of and below the one before, in logical pixels.
const CASCADE_STEP: f64 = 28.0;

/// After this many child windows the cascade starts over in the centre.
const CASCADE_LENGTH: usize = 8;

/// A rectangle on the desktop. Its unit is the one in which all monitors share one coordinate
/// space: physical pixels on Windows, logical ones elsewhere (there every monitor's physical
/// values are its logical ones times its own scale factor).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// The window to place, in the unit of [`Area`].
#[derive(Debug, Clone, Copy)]
struct Child {
    /// The wanted and the smallest inner size.
    size: (f64, f64),
    min: (f64, f64),
    /// What the title bar and borders add to the inner size.
    frame: (f64, f64),
    /// The cascade offset, to the right and down.
    offset: f64,
}

/// Where `child` opens: centred over `anchor`, moved by its offset, and inside `work` (a
/// monitor without its task bar, dock or menu bar). Returns the outer position and the inner
/// size, which shrinks to fit `work`, though not below the minimum: a window still too large
/// starts at the top left of `work`, so its title bar stays in reach.
fn beside(anchor: Area, work: Area, child: Child) -> Area {
    let width = child
        .size
        .0
        .min(work.width - child.frame.0)
        .max(child.min.0);
    let height = child
        .size
        .1
        .min(work.height - child.frame.1)
        .max(child.min.1);
    let along = |start: f64, length: f64, outer: f64, work_start: f64, work_length: f64| {
        (start + (length - outer) / 2.0 + child.offset)
            .min(work_start + work_length - outer)
            .max(work_start)
    };
    Area {
        x: along(
            anchor.x,
            anchor.width,
            width + child.frame.0,
            work.x,
            work.width,
        ),
        y: along(
            anchor.y,
            anchor.height,
            height + child.frame.1,
            work.y,
            work.height,
        ),
        width,
        height,
    }
}

/// Where a new child window goes.
#[derive(Debug, Clone, Copy)]
struct Placement {
    /// The outer position and inner size, in the unit of [`Area`].
    area: Area,
    /// Such units per logical pixel on the target monitor.
    unit: f64,
}

/// Where a new message or compose window of `size` (at least `min`, in logical pixels) goes: on
/// the monitor of the focused window, else of the main window, centred over it. None if there
/// is no such window, it is minimised or its monitor is unknown: the system places it then.
fn placement<R: Runtime>(
    app: &AppHandle<R>,
    size: (f64, f64),
    min: (f64, f64),
) -> Option<Placement> {
    let windows = app.webview_windows();
    let anchor = windows
        .values()
        .find(|window| window.is_focused().unwrap_or(false))
        .or_else(|| windows.get(MAIN_WINDOW))?;
    if anchor.is_minimized().unwrap_or(true) {
        return None;
    }
    let monitor = anchor.current_monitor().ok().flatten()?;
    // What turns a window's or a monitor's physical values into the unit of `Area`.
    let divisor = |scale: f64| if cfg!(windows) { 1.0 } else { scale };
    let window_divisor = divisor(anchor.scale_factor().ok()?);
    let monitor_divisor = divisor(monitor.scale_factor());
    let unit = if cfg!(windows) {
        monitor.scale_factor()
    } else {
        1.0
    };
    let position = anchor
        .outer_position()
        .ok()?
        .to_logical::<f64>(window_divisor);
    let outer = anchor.outer_size().ok()?.to_logical::<f64>(window_divisor);
    let inner = anchor.inner_size().ok()?.to_logical::<f64>(window_divisor);
    let work = monitor.work_area();
    let work_position = work.position.to_logical::<f64>(monitor_divisor);
    let work_size = work.size.to_logical::<f64>(monitor_divisor);
    let children = windows.keys().filter(|label| *label != MAIN_WINDOW).count();
    let step = u8::try_from(children % CASCADE_LENGTH).unwrap_or_default();
    let area = beside(
        Area {
            x: position.x,
            y: position.y,
            width: outer.width,
            height: outer.height,
        },
        Area {
            x: work_position.x,
            y: work_position.y,
            width: work_size.width,
            height: work_size.height,
        },
        Child {
            size: (size.0 * unit, size.1 * unit),
            min: (min.0 * unit, min.1 * unit),
            // The child gets the same decorations as the window it opens beside.
            frame: (
                (outer.width - inner.width).max(0.0),
                (outer.height - inner.height).max(0.0),
            ),
            offset: f64::from(step) * CASCADE_STEP * unit,
        },
    );
    Some(Placement { area, unit })
}

/// Builds a message or compose window of `size` (at least `min`, in logical pixels) on the
/// monitor of the window it belongs to ([`placement`]). Wayland ignores the position.
pub(crate) fn build_beside<R: Runtime>(
    app: &AppHandle<R>,
    builder: WebviewWindowBuilder<'_, R, AppHandle<R>>,
    size: (f64, f64),
    min: (f64, f64),
) -> tauri::Result<WebviewWindow<R>> {
    let placement = placement(app, size, min);
    let mut builder = builder.min_inner_size(min.0, min.1);
    // Windows: the builder takes logical positions only, which monitors with different scale
    // factors make ambiguous. The window stays hidden until it is moved in physical pixels.
    let moved_after = placement.filter(|_| cfg!(windows));
    builder = builder.visible(shown() && moved_after.is_none());
    builder = match placement {
        Some(Placement { area, unit }) => builder
            .position(area.x / unit, area.y / unit)
            .inner_size(area.width / unit, area.height / unit),
        None => builder.inner_size(size.0, size.1),
    };
    let window = builder.build()?;
    if let Some(Placement { area, unit }) = moved_after {
        // A window left where the builder put it is not worth an error.
        let _ = window.set_position(PhysicalPosition::new(area.x, area.y));
        // Moving to a monitor with another scale factor may have resized it.
        let _ = window.set_size(LogicalSize::new(area.width / unit, area.height / unit));
        if shown() {
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
    Ok(window)
}

/// `builder` with the navigation guard: the window may only show the app's own pages (served
/// like the main window's), and never opens another window; and without the native file drop
/// handler.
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
    // A demo never shares the webview profile of the real app (Windows: WebView2 serves all apps
    // of one identifier from one browser process, so the demo's theme would reach the real one).
    #[cfg(feature = "demo")]
    let builder = if crate::demo::enabled() {
        builder.data_directory(std::env::temp_dir().join("hermod-demo-webview"))
    } else {
        builder
    };
    Ok(builder
        // The page's own drag and drop (messages onto folders): the webview's file drop handler
        // would take every drag on Windows and macOS. No window takes dropped files.
        .disable_drag_drop_handler()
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

/// Shows, un-minimizes and focuses the main window (a second launch, a `mailto:` link, a
/// click on the dock icon); if it was closed while a compose window kept Hermod running, it
/// opens again. True if it was opened again.
pub(crate) fn focus_main<R: Runtime>(app: &AppHandle<R>) -> bool {
    let (window, reopened) = match app.get_webview_window(MAIN_WINDOW) {
        Some(window) => (window, false),
        None => match create_main(app) {
            Ok(window) => (window, true),
            // Hermod keeps running with its compose windows; the next launch tries again.
            Err(_) => return false,
        },
    };
    // A window that cannot be shown or focused is not worth an error: the mail is not lost.
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    reopened
}

/// A file dialog of the dialog plugin, modal to the main window while it is open (every file
/// dialog is asked for there).
pub(crate) fn file_dialog<R: Runtime>(app: &AppHandle<R>) -> FileDialogBuilder<R> {
    let dialog = app.dialog().file();
    match dialog_parent(app) {
        Some(main) => dialog.set_parent(&main),
        None => dialog,
    }
}

/// A message dialog of the dialog plugin, modal to the main window while it is open.
pub(crate) fn message_dialog<R: Runtime>(
    app: &AppHandle<R>,
    message: impl Into<String>,
) -> MessageDialogBuilder<R> {
    let dialog = app.dialog().message(message);
    match dialog_parent(app) {
        Some(main) => dialog.parent(&main),
        None => dialog,
    }
}

/// The window dialogs are modal to: the main window, except on macOS. There a parent makes the
/// dialog a sheet, whose animation runs a nested run loop that can re-enter tao's event handler
/// and deadlock on its mutex; a free-standing panel is app-modal anyway.
fn dialog_parent<R: Runtime>(app: &AppHandle<R>) -> Option<WebviewWindow<R>> {
    if cfg!(target_os = "macos") {
        return None;
    }
    app.get_webview_window(MAIN_WINDOW)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::test::{mock_builder, mock_context, noop_assets};

    /// A mock app configured like Hermod: the main window is made by the app, not at start.
    fn mock_app() -> tauri::App<tauri::test::MockRuntime> {
        let mut context = mock_context(noop_assets());
        context.config_mut().app.windows = vec![tauri::utils::config::WindowConfig {
            label: MAIN_WINDOW.to_owned(),
            create: false,
            ..Default::default()
        }];
        mock_builder().build(context).unwrap()
    }

    /// Closed while a compose window kept Hermod running, the main window comes back on a
    /// second launch or a click on the dock icon, with the label its capability is bound to.
    #[test]
    fn a_closed_main_window_opens_again() {
        let app = mock_app();
        assert!(app.get_webview_window(MAIN_WINDOW).is_none());
        assert!(focus_main(app.handle()), "opened again");
        assert!(app.get_webview_window(MAIN_WINDOW).is_some());
        assert!(!focus_main(app.handle()), "only brought forward");
        assert_eq!(app.webview_windows().len(), 1);
    }

    /// Dialogs are modal to the main window on Linux and Windows; on macOS, where a parent
    /// would make them sheets that can deadlock tao, they stand on their own.
    #[test]
    fn dialogs_are_modal_to_the_main_window_but_no_sheets() {
        let app = mock_app();
        assert!(dialog_parent(app.handle()).is_none(), "no main window");
        focus_main(app.handle());
        let parent = dialog_parent(app.handle()).map(|window| window.label().to_owned());
        let expected = (!cfg!(target_os = "macos")).then(|| MAIN_WINDOW.to_owned());
        assert_eq!(parent, expected);
    }

    const fn area(x: f64, y: f64, width: f64, height: f64) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    const SCREEN: Area = area(0.0, 0.0, 1920.0, 1040.0);

    const CHILD: Child = Child {
        size: (800.0, 600.0),
        min: (480.0, 360.0),
        frame: (0.0, 30.0),
        offset: 0.0,
    };

    #[test]
    fn a_child_window_is_centred_over_its_window() {
        let anchor = area(200.0, 100.0, 1200.0, 830.0);
        assert_eq!(
            beside(anchor, SCREEN, CHILD),
            area(400.0, 200.0, 800.0, 600.0)
        );
    }

    #[test]
    fn further_child_windows_cascade() {
        let anchor = area(200.0, 100.0, 1200.0, 830.0);
        let child = Child {
            offset: 56.0,
            ..CHILD
        };
        assert_eq!(
            beside(anchor, SCREEN, child),
            area(456.0, 256.0, 800.0, 600.0)
        );
    }

    #[test]
    fn a_child_window_stays_inside_the_work_area() {
        for (anchor, x, y) in [
            (area(-300.0, 200.0, 600.0, 630.0), 0.0, 200.0),
            (area(1600.0, 200.0, 600.0, 630.0), 1120.0, 200.0),
            (area(600.0, -200.0, 800.0, 630.0), 600.0, 0.0),
            (area(600.0, 800.0, 800.0, 630.0), 600.0, 410.0),
        ] {
            assert_eq!(
                beside(anchor, SCREEN, CHILD),
                area(x, y, 800.0, 600.0),
                "{anchor:?}"
            );
        }
    }

    /// A monitor left of and above the primary one.
    #[test]
    fn a_monitor_may_have_negative_coordinates() {
        let work = area(-1920.0, -500.0, 1920.0, 1040.0);
        let anchor = area(-1600.0, -400.0, 1200.0, 830.0);
        assert_eq!(
            beside(anchor, work, CHILD),
            area(-1400.0, -300.0, 800.0, 600.0)
        );
        let off_left = area(-2400.0, -400.0, 600.0, 630.0);
        assert_eq!(
            beside(off_left, work, CHILD),
            area(-1920.0, -400.0, 800.0, 600.0)
        );
    }

    /// Windows at 150%: everything is in physical pixels, the child's sizes too.
    #[test]
    fn a_scaled_child_window_is_centred_in_physical_pixels() {
        let work = area(1920.0, 0.0, 3840.0, 2100.0);
        let anchor = area(2920.0, 200.0, 1800.0, 1245.0);
        let child = Child {
            size: (1200.0, 900.0),
            min: (720.0, 540.0),
            frame: (0.0, 45.0),
            offset: 42.0,
        };
        assert_eq!(
            beside(anchor, work, child),
            area(3262.0, 392.0, 1200.0, 900.0)
        );
    }

    #[test]
    fn a_child_window_shrinks_to_a_small_work_area_but_not_below_its_minimum() {
        let anchor = area(0.0, 0.0, 700.0, 500.0);
        let small = area(0.0, 25.0, 700.0, 500.0);
        assert_eq!(beside(anchor, small, CHILD), area(0.0, 25.0, 700.0, 470.0));
        let tiny = area(100.0, 25.0, 400.0, 300.0);
        assert_eq!(beside(anchor, tiny, CHILD), area(100.0, 25.0, 480.0, 360.0));
    }

    #[test]
    fn without_a_window_to_open_beside_the_system_places_it() {
        let app = mock_app();
        assert!(placement(app.handle(), CHILD.size, CHILD.min).is_none());
    }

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
