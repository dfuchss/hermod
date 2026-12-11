//! A native modal `<dialog>`: the page behind is inert, Escape closes it and focus returns to
//! where it was. Tab and Shift+Tab cycle through the dialog's controls: a native dialog lets
//! focus leave it past the last control.

use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

/// The controls Tab can reach.
const FOCUSABLE: &str = "a[href], button:not([disabled]), input:not([disabled]):not([type=hidden]), \
     select:not([disabled]), textarea:not([disabled]), summary, iframe, \
     [tabindex]:not([tabindex='-1'])";

/// Shows `children` as a modal while `open` is true; `on_close` runs when the user closes it
/// (Escape) and should set `open` to false. `class` adds a class for dialogs of another size.
#[component]
pub(crate) fn Modal(
    #[prop(into)] open: Signal<bool>,
    on_close: impl Fn() + 'static,
    #[prop(optional)] class: &'static str,
    children: ChildrenFn,
) -> impl IntoView {
    let dialog = NodeRef::<html::Dialog>::new();
    // Runs after the content rendered, so `showModal` focuses its `autofocus` element.
    Effect::new(move |_| {
        let Some(element) = dialog.get() else {
            return;
        };
        match (open.get(), element.open()) {
            (true, false) => {
                if let Err(error) = element.show_modal() {
                    web_sys::console::error_1(&error);
                }
            }
            (false, true) => element.close(),
            _ => {}
        }
    });
    view! {
        <dialog
            class=format!("dialog {class}")
            node_ref=dialog
            on:close=move |_| on_close()
            on:keydown=move |event| {
                if event.key() == "Tab"
                    && let Some(element) = dialog.get_untracked()
                    && keep_focus_inside(&element, event.shift_key())
                {
                    event.prevent_default();
                }
            }
        >
            <Show when=move || open.get()>{children()}</Show>
        </dialog>
    }
}

/// Moves the focus to the next control of `dialog` (or, `backwards`, the previous one), around
/// the ends; true if it did, so the browser must not move it as well. Always, not just at the
/// ends: Safari skips buttons on Tab unless the user turned that on, so from the last field it
/// would leave the dialog.
fn keep_focus_inside(dialog: &web_sys::HtmlDialogElement, backwards: bool) -> bool {
    let Ok(found) = dialog.query_selector_all(FOCUSABLE) else {
        return false;
    };
    let controls: Vec<web_sys::HtmlElement> = (0..found.length())
        .filter_map(|index| found.item(index)?.dyn_into::<web_sys::HtmlElement>().ok())
        // Hidden ones (display: none) have no offset parent.
        .filter(|control| control.offset_parent().is_some())
        .collect();
    let active = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.active_element());
    let current = active.and_then(|active| {
        controls
            .iter()
            .position(|control| control.unchecked_ref::<web_sys::Element>() == &active)
    });
    let Some(target) = wrap_target(controls.len(), current, backwards) else {
        return false;
    };
    controls[target].focus().is_ok()
}

/// Where Tab goes among `count` controls with focus on `current` (None: not on one of them):
/// the next one (or, `backwards`, the previous one), around the ends. None: no controls.
fn wrap_target(count: usize, current: Option<usize>, backwards: bool) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match (current, backwards) {
        (None | Some(0), true) => last,
        (Some(index), true) => index - 1,
        (Some(index), false) if index < last => index + 1,
        (_, false) => 0,
    })
}

#[cfg(test)]
mod tests {
    use super::wrap_target;

    #[test]
    fn tab_wraps_around_the_ends_of_a_dialog() {
        assert_eq!(wrap_target(3, Some(2), false), Some(0));
        assert_eq!(wrap_target(3, Some(0), true), Some(2));
        assert_eq!(wrap_target(1, Some(0), false), Some(0));
        // In the middle too: Safari would skip the buttons and leave the dialog.
        assert_eq!(wrap_target(3, Some(1), false), Some(2));
        assert_eq!(wrap_target(3, Some(1), true), Some(0));
        // Focus outside the controls comes back in.
        assert_eq!(wrap_target(3, None, false), Some(0));
        assert_eq!(wrap_target(3, None, true), Some(2));
        assert_eq!(wrap_target(0, None, false), None);
    }
}
