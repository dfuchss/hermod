//! What the agenda needs from the page itself: the size of its parts, and the keyboard focus
//! on an event while the events are loaded again.

use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, FocusOptions, HtmlElement, ResizeObserver};

/// Calls `react` with the element once it is there, before it is first painted, and whenever
/// its size changes (also without the window's, e.g. when the sidebar is dragged).
pub(crate) fn on_resize(
    element: impl Fn() -> Option<Element> + 'static,
    react: impl Fn(&Element) + Clone + 'static,
) {
    let active = StoredValue::new_local(None::<(ResizeObserver, Closure<dyn Fn()>)>);
    let stop = move || {
        if let Some(Some((observer, _))) = active.try_update_value(Option::take) {
            observer.disconnect();
        }
    };
    Effect::new(move |_| {
        stop();
        let Some(element) = element() else { return };
        let (react, observed) = (react.clone(), element.clone());
        let callback: Closure<dyn Fn()> = Closure::new(move || react(&observed));
        if let Ok(observer) = ResizeObserver::new(callback.as_ref().unchecked_ref()) {
            observer.observe(&element);
            active.set_value(Some((observer, callback)));
        }
    });
    on_cleanup(stop);
}

fn active_element() -> Option<Element> {
    document().active_element()
}

/// Whether the main button (or a finger) is held down on something inside `selector`. False
/// again only once the click of the release is through.
pub(crate) fn pressed_in(selector: &'static str) -> RwSignal<bool> {
    let pressed = RwSignal::new(false);
    let down = window_event_listener(leptos::ev::pointerdown, move |event| {
        let target = event
            .target()
            .and_then(|target| target.dyn_into::<Element>().ok());
        let inside = target.is_some_and(|target| matches!(target.closest(selector), Ok(Some(_))));
        if inside && event.button() == 0 {
            pressed.set(true);
        }
    });
    let release = move || {
        if pressed.try_get_untracked() == Some(true) {
            let done = move || {
                let _ = pressed.try_set(false);
            };
            set_timeout(done, std::time::Duration::ZERO);
        }
    };
    let up = window_event_listener(leptos::ev::pointerup, move |_| release());
    let cancel = window_event_listener(leptos::ev::pointercancel, move |_| release());
    // The release can happen in another window.
    let away = window_event_listener(leptos::ev::blur, move |_| release());
    on_cleanup(move || {
        down.remove();
        up.remove();
        cancel.remove();
        away.remove();
    });
    pressed
}

/// Focuses the first match of `selector` without scrolling to it; whether there is one.
pub(crate) fn focus_on(selector: &str) -> bool {
    focus(selector, false)
}

/// Like [`focus_on`], and scrolls to it.
pub(crate) fn scroll_to(selector: &str) -> bool {
    focus(selector, true)
}

fn focus(selector: &str, scroll: bool) -> bool {
    let Some(element) = document()
        .query_selector(selector)
        .ok()
        .flatten()
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
    else {
        return false;
    };
    let options = FocusOptions::new();
    options.set_prevent_scroll(!scroll);
    element.focus_with_options(&options).is_ok()
}

/// The event and day the keyboard focus is on.
pub(crate) struct FocusMark {
    event: Option<String>,
    day: Option<String>,
}

impl FocusMark {
    /// Where the focus is, if it is inside the agenda's days.
    pub(crate) fn read() -> Option<Self> {
        let active = active_element()?;
        active.closest(".agenda-body").ok()??;
        let near = |attribute: &str| {
            let holder = active.closest(&format!("[{attribute}]")).ok()??;
            holder.get_attribute(attribute)
        };
        Some(Self {
            event: near("data-event"),
            day: near("data-day"),
        })
    }

    /// Brings a focus lost by drawing the events again back to the same event; if that is
    /// gone, to its day, else to the days as a whole. Never to another event.
    pub(crate) fn restore(&self) {
        let lost = active_element().is_none_or(|active| active.tag_name() == "BODY");
        if !lost {
            return;
        }
        let event = |day: &str| {
            self.event
                .as_ref()
                .is_some_and(|event| focus_on(&format!("[data-event=\"{event}\"]{day}")))
        };
        let day = self.day.as_deref().unwrap_or_default();
        let _ = event(&format!("[data-day=\"{day}\"]"))
            || event("")
            || focus_on(&format!("[data-focus-day=\"{day}\"]"))
            || focus_on(".agenda-body");
    }
}
