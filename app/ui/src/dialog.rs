//! A native modal `<dialog>`: the page behind is inert, Escape closes it and focus returns to
//! where it was.

use leptos::html;
use leptos::prelude::*;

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
        <dialog class=format!("dialog {class}") node_ref=dialog on:close=move |_| on_close()>
            <Show when=move || open.get()>{children()}</Show>
        </dialog>
    }
}
