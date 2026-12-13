//! The hints of controls with `data-tooltip`: one floating element, placed by the control under
//! the pointer (or with the keyboard focus) and kept inside the window, so a hint at the edge
//! of the sidebar or the window is never cut off. Below the control by default, above it with
//! `tooltip-above` or when there is no room below. Long hints wrap; `\n` starts a new line.
//! While shown, the hint describes its control (`aria-describedby`) unless it only repeats the
//! control's name; a key press, a scroll or a resize hides it, the next pointer move or focus
//! brings it back at the right place.

use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Element, EventTarget, HtmlElement};

/// Space between a control and its hint.
const GAP: f64 = 6.0;
/// The least space between a hint and the window's edge.
const MARGIN: f64 = 8.0;
/// The id of the hint, for the `aria-describedby` of the control it belongs to.
const ID: &str = "hermod-tooltip";
/// The id of the spoken form of a hint with a shortcut ("Print, shortcut Ctrl+P"): a hidden
/// element, which a description may still refer to.
const SPOKEN_ID: &str = "hermod-tooltip-spoken";

/// A box on the page, in CSS pixels from the window's top left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Area {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

/// Where a hint of `size` goes for the control at `anchor` in a window of `window` (width,
/// height): centred below the control, or above it (`above`, or no room below), then moved
/// sideways into the window. Returns its left and top.
fn place(anchor: Area, size: (f64, f64), window: (f64, f64), above: bool) -> (f64, f64) {
    let (width, height) = size;
    let (window_width, window_height) = window;
    let centred = anchor.left + (anchor.width - width) / 2.0;
    let left = centred.min(window_width - MARGIN - width).max(MARGIN);
    let below = anchor.top + anchor.height + GAP;
    let over = anchor.top - GAP - height;
    let room_below = below + height <= window_height - MARGIN;
    let room_above = over >= MARGIN;
    let top = if room_above && (above || !room_below) {
        over
    } else {
        below
    };
    (left, top)
}

fn area(rect: &web_sys::DomRect) -> Area {
    Area {
        left: rect.left(),
        top: rect.top(),
        width: rect.width(),
        height: rect.height(),
    }
}

/// Keys written as a name (Windows and Linux; the Mac writes symbols, see `SYMBOLS`).
const NAMED_KEYS: [&str; 24] = [
    "Esc",
    "Escape",
    "Delete",
    "Del",
    "Backspace",
    "Enter",
    "Return",
    "Tab",
    "Space",
    "Home",
    "End",
    "PageUp",
    "PageDown",
    "PgUp",
    "PgDn",
    "Up",
    "Down",
    "Left",
    "Right",
    "Insert",
    "Shift",
    "Ctrl",
    "Alt",
    "Cmd",
];
/// The symbols of the Mac's modifier and special keys.
const SYMBOLS: [char; 8] = ['⌘', '⇧', '⌥', '⌃', '↩', '⌫', '⎋', '⇥'];

/// Whether `text` is how a shortcut is written: one character, keys joined by `+`, a Mac key
/// symbol, a key's name or a function key. A word of a hint ("Open  Inbox") is none of these.
fn is_key(text: &str) -> bool {
    let function_key = text
        .strip_prefix('F')
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=12).contains(&number));
    text.chars().count() == 1
        || text.contains('+')
        || text.contains(SYMBOLS)
        || function_key
        || NAMED_KEYS.contains(&text)
}

/// A hint `text` split into its label and its shortcut: the convention is `Label  Key`, the key
/// after the last two spaces (see `keys::label`); only a [`is_key`] counts as one.
fn split_shortcut(text: &str) -> (&str, Option<&str>) {
    match text.rsplit_once("  ") {
        Some((label, key)) if !label.trim().is_empty() && is_key(key) => {
            (label.trim_end(), Some(key))
        }
        _ => (text, None),
    }
}

/// The floating hint and the control it belongs to.
#[derive(Clone)]
struct Hint {
    element: HtmlElement,
    spoken: HtmlElement,
    anchor: Rc<RefCell<Option<Element>>>,
}

impl Hint {
    fn new() -> Option<Self> {
        let document = web_sys::window()?.document()?;
        let element: HtmlElement = document.create_element("div").ok()?.dyn_into().ok()?;
        element.set_class_name("tooltip");
        element.set_id(ID);
        // Out of the accessibility tree, so no stale hint is found there; a control it
        // describes still gets its text (a description may refer to a hidden element).
        let _ = element.set_attribute("aria-hidden", "true");
        let spoken: HtmlElement = document.create_element("div").ok()?.dyn_into().ok()?;
        spoken.set_id(SPOKEN_ID);
        spoken.set_hidden(true);
        Some(Self {
            element,
            spoken,
            anchor: Rc::default(),
        })
    }

    /// Shows the hint of `control`. In an open modal dialog it goes into the dialog, which is
    /// above everything else on the page.
    fn show(&self, control: Element) {
        let text = control.get_attribute("data-tooltip").unwrap_or_default();
        if text.trim().is_empty() {
            self.hide();
            return;
        }
        let container = control.closest("dialog[open]").ok().flatten().or_else(|| {
            web_sys::window()?
                .document()?
                .body()
                .map(JsCast::unchecked_into)
        });
        let Some(container) = container else {
            return;
        };
        if self.element.parent_element().as_ref() != Some(&container) {
            let _ = container.append_child(&self.element);
            let _ = container.append_child(&self.spoken);
        }
        let (label, shortcut) = split_shortcut(&text);
        let aria_label = control.get_attribute("aria-label");
        let spoken = description(aria_label.as_deref(), label, shortcut);
        self.fill(label, shortcut, spoken.as_deref());
        // Measured at the window's left edge, where nothing narrows it.
        let style = self.element.style();
        let _ = style.set_property("left", "0px");
        let _ = style.set_property("top", "0px");
        let size = area(&self.element.get_bounding_client_rect());
        let Some(window) = window_size() else {
            return;
        };
        let above = control.class_list().contains("tooltip-above");
        let (left, top) = place(
            area(&control.get_bounding_client_rect()),
            (size.width, size.height),
            window,
            above,
        );
        let _ = style.set_property("left", &format!("{left}px"));
        let _ = style.set_property("top", &format!("{top}px"));
        let _ = self.element.class_list().add_1("visible");
        if spoken.is_some() && !control.has_attribute("aria-describedby") {
            let id = if shortcut.is_some() { SPOKEN_ID } else { ID };
            let _ = control.set_attribute("aria-describedby", id);
        }
        if let Some(previous) = self.anchor.replace(Some(control)) {
            undescribe(&previous);
        }
    }

    /// Puts the label into the hint, and the shortcut after it as a key chip; `spoken` is what
    /// a control with a shortcut is described with.
    fn fill(&self, label: &str, shortcut: Option<&str>, spoken: Option<&str>) {
        self.element.set_text_content(Some(label));
        if let Some(key) = shortcut
            && let Some(document) = web_sys::window().and_then(|window| window.document())
            && let Ok(kbd) = document.create_element("kbd")
        {
            kbd.set_text_content(Some(key));
            let _ = self.element.append_child(&kbd);
        }
        self.spoken.set_text_content(spoken);
    }

    fn hide(&self) {
        let _ = self.element.class_list().remove_1("visible");
        if let Some(previous) = self.anchor.take() {
            undescribe(&previous);
        }
    }

    /// The pointer or the focus reached `target`: shows the hint of its control, or hides it.
    fn follow(&self, target: Option<EventTarget>, focus: bool) {
        let element = target.and_then(|target| target.dyn_into::<Element>().ok());
        if focus
            && !element
                .as_ref()
                .is_some_and(|element| element.matches(":focus-visible").unwrap_or(false))
        {
            return;
        }
        let control = element.and_then(|element| element.closest("[data-tooltip]").ok().flatten());
        match control {
            Some(control) if self.anchor.borrow().as_ref() == Some(&control) => {}
            Some(control) => self.show(control),
            None => self.hide(),
        }
    }
}

/// What a hint with this `label` and `shortcut` adds to the control it belongs to (whose name
/// is its `aria-label`, if any): the shortcut alone where the name already is the label, so the
/// name is not read twice; the whole hint where it tells more than the name; None where it only
/// repeats the name.
fn description(aria_label: Option<&str>, label: &str, shortcut: Option<&str>) -> Option<String> {
    let named = aria_label.is_some_and(|name| name.trim() == label.trim());
    match shortcut {
        Some(key) if named => Some(format!("Shortcut {key}")),
        Some(key) => Some(format!("{label}, shortcut {key}")),
        None if named => None,
        None => Some(label.to_owned()),
    }
}

/// Drops the description [`Hint::show`] gave `control`.
fn undescribe(control: &Element) {
    if matches!(
        control.get_attribute("aria-describedby").as_deref(),
        Some(ID | SPOKEN_ID)
    ) {
        let _ = control.remove_attribute("aria-describedby");
    }
}

fn window_size() -> Option<(f64, f64)> {
    let window = web_sys::window()?;
    let size = |value: Result<JsValue, JsValue>| value.ok().and_then(|value| value.as_f64());
    Some((size(window.inner_width())?, size(window.inner_height())?))
}

/// Shows the hints of this window's controls from now on.
pub(crate) fn install() {
    use leptos::prelude::window_event_listener;
    let Some(hint) = Hint::new() else {
        return;
    };
    let over = hint.clone();
    let _ = window_event_listener(leptos::ev::mouseover, move |event| {
        over.follow(event.target(), false);
    });
    let out = hint.clone();
    let _ = window_event_listener(leptos::ev::mouseout, move |event| {
        // Out of the window.
        if event.related_target().is_none() {
            out.hide();
        }
    });
    let focus = hint.clone();
    let _ = window_event_listener(leptos::ev::focusin, move |event| {
        focus.follow(event.target(), true);
    });
    let blur = hint.clone();
    let _ = window_event_listener(leptos::ev::focusout, move |_| blur.hide());
    hide_on_moving_on(&hint);
}

/// A click, a key press, a scroll (of any element) or a resize moves on: the hint would cover
/// what comes next, or no longer sit at its control. Tab's focus shows the next hint after it.
fn hide_on_moving_on(hint: &Hint) {
    use leptos::prelude::window_event_listener;
    let press = hint.clone();
    let _ = window_event_listener(leptos::ev::mousedown, move |_| press.hide());
    let key = hint.clone();
    let _ = window_event_listener(leptos::ev::keydown, move |_| key.hide());
    let wheel = hint.clone();
    let _ = window_event_listener(leptos::ev::wheel, move |_| wheel.hide());
    let resize = hint.clone();
    let _ = window_event_listener(leptos::ev::resize, move |_| resize.hide());
    // A scroll does not bubble: caught on its way down instead, for every scrolling element.
    // Leaked on purpose, like the listeners above: they live as long as the window.
    let scroll = hint.clone();
    let closure = Closure::<dyn FnMut()>::new(move || scroll.hide());
    if let Some(window) = web_sys::window() {
        let _ = window.add_event_listener_with_callback_and_bool(
            "scroll",
            closure.as_ref().unchecked_ref(),
            true,
        );
    }
    closure.forget();
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: (f64, f64) = (1000.0, 600.0);

    fn control(left: f64, top: f64) -> Area {
        Area {
            left,
            top,
            width: 32.0,
            height: 32.0,
        }
    }

    #[test]
    fn a_hint_describes_what_the_name_does_not_say() {
        assert_eq!(description(Some("Sync now"), "Sync now", None), None);
        assert_eq!(
            description(Some("Settings"), "Settings", Some("Ctrl+,")).as_deref(),
            Some("Shortcut Ctrl+,")
        );
        assert_eq!(
            description(None, "Settings", Some("Ctrl+,")).as_deref(),
            Some("Settings, shortcut Ctrl+,")
        );
        assert_eq!(
            description(None, "Encrypt for every recipient and you", None).as_deref(),
            Some("Encrypt for every recipient and you")
        );
    }

    /// Every shortcut the app writes with `keys::label` (and the named keys of `keys::label_for`)
    /// is told from a word of a hint, as the Mac and as Windows and Linux write it.
    #[test]
    fn every_label_of_a_key_is_a_key() {
        let shortcuts = [
            "Delete",
            "Backspace",
            "Enter",
            "Escape",
            "Tab",
            "Space",
            "Mod+,",
            "Mod+Enter",
            "Mod+P",
            "Mod+Shift+K",
            "Shift+J",
            "Shift+K",
            "Shift+R",
            "Alt+Enter",
            "Up",
            "Down",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "F1",
            "F5",
            "F12",
            "J",
            "?",
            "/",
        ];
        for shortcut in shortcuts {
            for mac in [true, false] {
                let label = crate::keys::label_for(shortcut, mac);
                assert!(is_key(&label), "{shortcut} as {label} (mac: {mac})");
            }
        }
        for word in ["Inbox", "Draft", "F13", "Function", "Open"] {
            assert!(!is_key(word), "{word}");
        }
    }

    #[test]
    fn a_shortcut_follows_the_two_spaces_of_the_label() {
        for (text, label, key) in [
            ("Calendar  ⌘2", "Calendar", "⌘2"),
            ("Print  Ctrl+P", "Print", "Ctrl+P"),
            ("Settings  Ctrl+,", "Settings", "Ctrl+,"),
            ("Print  ⌘P", "Print", "⌘P"),
            ("Delete  ⌫", "Delete", "⌫"),
            ("Delete  Delete", "Delete", "Delete"),
            ("Clear the selection  Esc", "Clear the selection", "Esc"),
            ("Search  /", "Search", "/"),
        ] {
            assert_eq!(split_shortcut(text), (label, Some(key)), "{text}");
        }
        for text in [
            "Sync now",
            "Open  Inbox",
            "Two  words here",
            "  A",
            "Label  ",
            "Label  two words",
        ] {
            assert_eq!(split_shortcut(text), (text, None), "{text}");
        }
    }

    #[test]
    fn a_hint_is_centred_below_its_control() {
        let (left, top) = place(control(400.0, 100.0), (80.0, 20.0), WINDOW, false);
        assert!((left - 376.0).abs() < f64::EPSILON);
        assert!((top - 138.0).abs() < f64::EPSILON);
    }

    #[test]
    fn a_hint_at_an_edge_stays_inside_the_window() {
        let (left, _) = place(control(2.0, 100.0), (200.0, 20.0), WINDOW, false);
        assert!((left - MARGIN).abs() < f64::EPSILON);
        let (left, _) = place(control(960.0, 100.0), (200.0, 20.0), WINDOW, false);
        assert!((left - (1000.0 - MARGIN - 200.0)).abs() < f64::EPSILON);
    }

    #[test]
    fn a_hint_goes_above_when_asked_or_when_there_is_no_room_below() {
        let (_, top) = place(control(400.0, 300.0), (80.0, 20.0), WINDOW, true);
        assert!((top - 274.0).abs() < f64::EPSILON);
        let (_, top) = place(control(400.0, 560.0), (80.0, 20.0), WINDOW, false);
        assert!((top - 534.0).abs() < f64::EPSILON);
        // At the top, above has no room: below after all.
        let (_, top) = place(control(400.0, 4.0), (80.0, 20.0), WINDOW, true);
        assert!((top - 42.0).abs() < f64::EPSILON);
    }
}
