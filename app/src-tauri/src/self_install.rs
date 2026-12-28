//! Wires the self-install plugin into the app: what Hermod tells the desktop about itself when
//! the user adds it to the app menu (Linux) or Start menu (Windows) or makes it the mail app.
//! Nothing is written at startup. Debug builds, and with them
//! the demo and the UI test bridge, offer nothing and refuse every action.

use tauri::Wry;
use tauri::plugin::TauriPlugin;
use tauri_plugin_self_install::Builder;

const COMMENT: &str = "A personal mail client";
/// The app menu categories on Linux.
const CATEGORIES: [&str; 3] = ["Network", "Email", "Office"];
/// The link scheme Hermod opens; `tauri-plugin-deep-link` hands the links over.
const LINK_SCHEME: &str = "mailto";

/// The plugin. It gets the name because the product name of `tauri.linux.conf.json` is the
/// `AppImage`'s lowercase one.
pub(crate) fn plugin() -> TauriPlugin<Wry> {
    Builder::new()
        .name(crate::APP_NAME)
        .comment(COMMENT)
        .categories(CATEGORIES)
        .entry_key("GenericName", "Mail Client")
        .icon(include_bytes!("../icons/32x32.png"))
        .icon(include_bytes!("../icons/64x64.png"))
        .icon(include_bytes!("../icons/128x128.png"))
        .icon(include_bytes!("../icons/128x128@2x.png"))
        .icon(include_bytes!("../icons/icon.png"))
        .scheme(LINK_SCHEME)
        .build()
}

#[cfg(test)]
mod tests {
    /// The bundles' entry (the template of the deb and the rpm) and the one the plugin writes
    /// agree. The bundler fills in the comment and, from the deep-link schemes, the MIME type.
    #[test]
    fn the_entry_matches_the_bundles_template() {
        let template = include_str!("../linux/Hermod.desktop");
        let categories = format!("Categories={};", super::CATEGORIES.join(";"));
        assert!(
            template.lines().any(|line| line == categories),
            "{template}"
        );
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("JSON");
        assert_eq!(conf["productName"], crate::APP_NAME);
        assert_eq!(conf["bundle"]["shortDescription"], super::COMMENT);
        assert_eq!(
            conf["plugins"]["deep-link"]["desktop"]["schemes"],
            serde_json::json!([super::LINK_SCHEME])
        );
    }
}
