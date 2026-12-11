//! Keyboard shortcuts: which key presses are meant for the app and not for a text field or an
//! open dialog.

use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement, KeyboardEvent};

fn target_element(event: &KeyboardEvent) -> Option<Element> {
    event.target()?.dyn_into::<Element>().ok()
}

/// Whether the key goes to a text field (or a select), where letters are typed, not shortcuts.
fn is_typing(event: &KeyboardEvent) -> bool {
    target_element(event).is_some_and(|element| {
        matches!(element.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT")
            || element
                .dyn_ref::<HtmlElement>()
                .is_some_and(HtmlElement::is_content_editable)
    })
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
    let selector = format!("button[data-shortcut=\"{key}\"]:not(:disabled)");
    web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector(&selector).ok().flatten())
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
        .map(|button| button.click())
        .is_some()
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
