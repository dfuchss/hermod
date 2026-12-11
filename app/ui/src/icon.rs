//! The icons of the UI. Every icon sits next to a text or inside a control with a label of
//! its own, so it is decoration: hidden from assistive technology, which would otherwise
//! announce an unnamed graphic (`leptos_icons` gives each `role="graphics-symbol"`).

use leptos::prelude::*;

/// `icon`, hidden from assistive technology.
#[component]
pub(crate) fn Icon(#[prop(into)] icon: Signal<icondata::Icon>) -> impl IntoView {
    view! { <leptos_icons::Icon icon=icon attr:aria-hidden="true" /> }
}
