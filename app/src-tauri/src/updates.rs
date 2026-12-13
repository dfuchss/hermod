//! Wires the self-update plugin into the app (see `docs/Releasing.md`): how the updater tells
//! Hermod apart, the repository whose releases it installs and the folder of a local test
//! release. Release builds only: debug builds, and with them the demo and the UI test bridge,
//! never check or update (their UI shows an offline status), unless built with the feature
//! `update-testing`. The plugin keeps its state in the app data directory (`updater.json`,
//! `updates/`), beside the store.

use std::path::PathBuf;

use tauri::Wry;
use tauri::plugin::TauriPlugin;
use tauri_plugin_self_update::{AppIdentity, Builder, GitHubRepo};

/// Environment variable naming a folder with a release to update from instead of GitHub, so
/// the whole update can be tried by hand (see `docs/Releasing.md`). Read only in builds with
/// the feature `update-testing`: releases are unsigned, and the folder brings its own checksums,
/// so in a shipped build whoever controls Hermod's environment could install anything.
const DEV_RELEASE_DIR_VAR: &str = "HERMOD_DEV_RELEASE_DIR";

/// The repository whose releases Hermod installs.
const REPOSITORY: (&str, &str) = ("dfuchss", "hermod");

/// The macOS bundle identifier, the `identifier` of `tauri.conf.json`: the updater installs
/// only a bundle that has it.
const BUNDLE_IDENTIFIER: &str = "org.fuchss.hermod";

/// How the updater tells Hermod apart: the product name, the slug of the release assets and
/// the helper argument (`--hermod-apply-update`), and the bundle identifier of
/// `tauri.conf.json`. Also needed before the app starts, by the swap helper (see `run`).
pub(crate) fn identity() -> AppIdentity {
    AppIdentity::new("Hermod", "hermod").bundle_identifier(BUNDLE_IDENTIFIER)
}

/// Adds the updater in release builds; debug builds stay without it, so running the app in
/// development, the demo or the UI tests never asks GitHub nor replaces anything. The feature
/// `update-testing` adds it to debug builds too.
pub(crate) fn with_updater(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    if cfg!(debug_assertions) && !cfg!(feature = "update-testing") {
        return builder;
    }
    builder.plugin(plugin())
}

/// The updater plugin. Its status goes to the main window only (compose windows have no
/// updates section), and applying an update quits as the app menu's Quit does: compose
/// windows save their drafts first.
fn plugin() -> TauriPlugin<Wry> {
    let (owner, name) = REPOSITORY;
    Builder::new(identity(), GitHubRepo::new(owner, name))
        .dev_release_dir(dev_release_dir())
        .emit_to(crate::events::MAIN_WINDOW)
        .on_quit(crate::compose::quit)
        .build()
}

/// The folder of a release to try, in builds with the feature `update-testing` only.
fn dev_release_dir() -> Option<PathBuf> {
    if !cfg!(feature = "update-testing") {
        return None;
    }
    std::env::var_os(DEV_RELEASE_DIR_VAR).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    /// The updater checks the bundle it installs against the identifier, names the release
    /// assets after the binary and shows the product name.
    #[test]
    fn the_identity_matches_the_bundle() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("JSON");
        let identity = super::identity();
        assert_eq!(conf["productName"], identity.name());
        assert_eq!(conf["identifier"], super::BUNDLE_IDENTIFIER);
        assert_eq!(identity.slug(), env!("CARGO_PKG_NAME"));
        assert_eq!(identity.apply_update_argument(), "--hermod-apply-update");
        assert_eq!(super::REPOSITORY.1, identity.slug());
    }
}
