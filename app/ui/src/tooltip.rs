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

/// The floating hint and the control it belongs to.
#[derive(Clone)]
struct Hint {
    element: HtmlElement,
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
        Some(Self {
            element,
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
        }
        self.element.set_text_content(Some(&text));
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
        if describes(control.get_attribute("aria-label").as_deref(), &text)
            && !control.has_attribute("aria-describedby")
        {
            let _ = control.set_attribute("aria-describedby", ID);
        }
        if let Some(previous) = self.anchor.replace(Some(control)) {
            undescribe(&previous);
        }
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

/// Whether a hint `text` tells more than the control's `label` (its `aria-label`), so it is
/// worth reading out as the control's description.
fn describes(label: Option<&str>, text: &str) -> bool {
    label.is_none_or(|label| label.trim() != text.trim())
}

/// Drops the description [`Hint::show`] gave `control`.
fn undescribe(control: &Element) {
    if control.get_attribute("aria-describedby").as_deref() == Some(ID) {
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
    fn a_hint_that_repeats_the_name_is_no_description() {
        assert!(!describes(Some("Sync now"), "Sync now"));
        assert!(describes(Some("Settings"), "Settings  Ctrl+,"));
        assert!(describes(None, "Encrypt for every recipient and you"));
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
