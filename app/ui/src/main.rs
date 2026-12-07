//! Hermod UI: Leptos client-side rendering, built by Trunk.

mod api;
mod tauri;

use leptos::prelude::*;

#[component]
fn App() -> impl IntoView {
    let info = LocalResource::new(api::app_info);
    view! {
        <main>
            <h1>"Hermod"</h1>
            <Suspense fallback=|| view! { <p>"Loading…"</p> }>
                {move || {
                    info.get()
                        .map(|result| match result {
                            Ok(info) => format!("{} {}", info.name, info.version),
                            Err(message) => format!("Backend unavailable: {message}"),
                        })
                }}
            </Suspense>
        </main>
    }
}

fn main() {
    mount_to_body(App);
}
