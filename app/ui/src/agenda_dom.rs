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

/// Focuses the first match of `selector` without scrolling to it; whether there is one.
pub(crate) fn focus_on(selector: &str) -> bool {
    let Some(element) = document()
        .query_selector(selector)
        .ok()
        .flatten()
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
    else {
        return false;
    };
    let options = FocusOptions::new();
    options.set_prevent_scroll(true);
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
