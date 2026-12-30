//! Keyboard shortcuts: which key presses are meant for the app and not for a text field or an
//! open dialog.

use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement, KeyboardEvent};

fn target_element(event: &KeyboardEvent) -> Option<Element> {
    event.target()?.dyn_into::<Element>().ok()
}

/// Whether the key goes to a text field (or a select), where letters are typed, not shortcuts.
pub(crate) fn is_typing(event: &KeyboardEvent) -> bool {
    target_element(event).is_some_and(|element| {
        matches!(element.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT")
            || element
                .dyn_ref::<HtmlElement>()
                .is_some_and(HtmlElement::is_content_editable)
    })
}

/// Whether the key belongs to an input method's composition, such as the Enter that confirms a
/// candidate. `WebKit` ends the composition before that keydown arrives, so `isComposing` is
/// false there and only the key code 229 ("processed by the input method") tells.
pub(crate) fn is_composing(event: &KeyboardEvent) -> bool {
    event.is_composing() || event.key_code() == 229
}

/// Whether a modal dialog is open; shortcuts must not act on the page behind it.
pub(crate) fn dialog_open() -> bool {
    web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector("dialog[open]").ok().flatten())
        .is_some()
}

/// A key press without modifiers, outside text fields and dialogs, that nothing handled yet.
pub(crate) fn is_plain_shortcut(event: &KeyboardEvent) -> bool {
    !event.default_prevented()
        && !event.meta_key()
        && !event.ctrl_key()
        && !event.alt_key()
        && !is_typing(event)
        && !dialog_open()
}

/// Selects the text of the element; false if there is none.
pub(crate) fn select_text(selector: &str) -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let element = window
        .document()
        .and_then(|document| document.query_selector(selector).ok().flatten());
    let (Some(element), Ok(Some(selection))) = (element, window.get_selection()) else {
        return false;
    };
    selection.select_all_children(&element).is_ok()
}

/// Whether the key press goes to a focused button or link, which Enter presses.
pub(crate) fn on_button(event: &KeyboardEvent) -> bool {
    target_element(event)
        .and_then(|element| {
            element
                .closest("button, a[href], [role=button]")
                .ok()
                .flatten()
        })
        .is_some()
}

/// Runs `press` for Enter or Space, the keys that press a button, on an element that only has
/// the role of one (Space must not scroll the page as well).
pub(crate) fn press_button(event: &KeyboardEvent, press: impl FnOnce()) {
    if matches!(event.key().as_str(), "Enter" | " ") {
        event.prevent_default();
        press();
    }
}

/// Whether the key press comes from inside the reader, where the arrow keys scroll.
pub(crate) fn in_reader(event: &KeyboardEvent) -> bool {
    target_element(event)
        .and_then(|element| element.closest(".reader").ok().flatten())
        .is_some()
}

/// Whether the key press comes from the compose window, where letters are never shortcuts.
pub(crate) fn in_compose(event: &KeyboardEvent) -> bool {
    target_element(event)
        .and_then(|element| element.closest(".compose").ok().flatten())
        .is_some()
}

/// Clicks the first button marked with `data-shortcut="<key>"`, if it is enabled; true if one
/// was clicked. The buttons keep the behaviour, the keyboard only reaches them.
pub(crate) fn click_shortcut(key: &str) -> bool {
    click_shortcut_for(key, None)
}

/// Like [`click_shortcut`], also for the buttons that act on one message (`data-message`), if
/// it is `message`, the open one: while a message loads, the reader still shows the last one
/// with its buttons.
pub(crate) fn click_shortcut_for(key: &str, message: Option<i64>) -> bool {
    let selector = shortcut_selector(key, message);
    web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector(&selector).ok().flatten())
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
        .map(|button| button.click())
        .is_some()
}

/// The enabled buttons of `key` that act on no particular message, or on `message`.
fn shortcut_selector(key: &str, message: Option<i64>) -> String {
    let button = format!("button[data-shortcut=\"{key}\"]:not(:disabled)");
    let general = format!("{button}:not([data-message])");
    match message {
        Some(id) => format!("{general}, {button}[data-message=\"{id}\"]"),
        None => general,
    }
}

/// Focuses the first element matching `selector`; true if there was one.
pub(crate) fn focus(selector: &str) -> bool {
    web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector(selector).ok().flatten())
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
        .and_then(|element| element.focus().ok())
        .is_some()
}

/// Whether the app runs on macOS, where shortcuts take ⌘ (Ctrl everywhere else).
pub(crate) fn is_mac() -> bool {
    user_agent_names("Mac")
}

/// Whether the app runs on Windows, where the style sheet shapes the scrollbars.
pub(crate) fn is_windows() -> bool {
    user_agent_names("Windows")
}

fn user_agent_names(system: &str) -> bool {
    web_sys::window()
        .and_then(|window| window.navigator().user_agent().ok())
        .is_some_and(|agent| agent.contains(system))
}

/// How this platform writes a shortcut spelled like `Mod+P`, `Shift+R` or `Backspace`
/// (`Mod` is ⌘ on macOS, Ctrl elsewhere): see [`label_for`].
pub(crate) fn label(shortcut: &str) -> String {
    label_for(shortcut, is_mac())
}

/// A shortcut spelled like `Mod+P` as macOS writes it (`mac`: symbols run together, ⌘P, ⇧R,
/// ⌫) or as Windows and Linux do (names joined by `+`: Ctrl+P, Shift+R, Backspace).
pub(crate) fn label_for(shortcut: &str, mac: bool) -> String {
    let keys = shortcut.split('+').map(|key| match (key, mac) {
        ("Mod", true) => "⌘",
        ("Mod", false) => "Ctrl",
        ("Shift", true) => "⇧",
        ("Alt", true) => "⌥",
        ("Enter", true) => "↩",
        // The Mac's delete key is Backspace.
        ("Backspace" | "Delete", true) => "⌫",
        (key, _) => key,
    });
    keys.collect::<Vec<_>>().join(if mac { "" } else { "+" })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// J then R must not answer the message before: its button names another message.
    #[test]
    fn a_shortcut_reaches_only_buttons_of_the_open_message() {
        let general = r#"button[data-shortcut="r"]:not(:disabled):not([data-message])"#;
        assert_eq!(shortcut_selector("r", None), general);
        assert_eq!(
            shortcut_selector("r", Some(7)),
            format!(r#"{general}, button[data-shortcut="r"]:not(:disabled)[data-message="7"]"#)
        );
    }

    /// Linux and Windows show Ctrl and the key names, never the Mac's symbols.
    #[test]
    fn shortcuts_are_written_as_the_platform_does() {
        assert_eq!(label_for("Mod+P", true), "⌘P");
        assert_eq!(label_for("Mod+P", false), "Ctrl+P");
        assert_eq!(label_for("Mod+,", false), "Ctrl+,");
        assert_eq!(label_for("Mod+Enter", true), "⌘↩");
        assert_eq!(label_for("Mod+Enter", false), "Ctrl+Enter");
        assert_eq!(label_for("Shift+R", true), "⇧R");
        assert_eq!(label_for("Shift+R", false), "Shift+R");
        assert_eq!(label_for("Backspace", true), "⌫");
        assert_eq!(label_for("Backspace", false), "Backspace");
        assert_eq!(label_for("Delete", true), "⌫");
        assert_eq!(label_for("Delete", false), "Delete");
        assert_eq!(label_for("J", false), "J");
        for spelled in ["Mod+A", "Shift+J", "Mod+Enter", "Backspace", "Delete"] {
            let shown = label_for(spelled, false);
            assert!(!shown.contains(['⌘', '⇧', '⌥', '↩', '⌫']), "{shown}");
        }
    }
}
