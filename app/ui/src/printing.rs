//! Printing the open message: its From, To, Cc, Date and Subject and the body as the reader
//! shows it (text, or the sanitised HTML with only the images already in it), laid out in a
//! print view that only the print stylesheet shows (`@media print` hides the app around it).
//! The backend then asks the webview to print (`print_message`). Nothing is loaded for it: the
//! HTML is what the reader's frame shows, and the window's CSP allows no remote content.

use crate::state::Ui;
use leptos::html;
use leptos::prelude::*;

/// What a printout shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrintDocument {
    pub subject: String,
    /// From, To, Cc and Date, the empty ones left out.
    pub headers: Vec<(&'static str, String)>,
    pub body: PrintBody,
}

/// The body as the reader shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrintBody {
    Text(String),
    /// Sanitised HTML (no scripts, styles or remote references).
    Html(String),
}

/// The header lines of a printout, in their order, without the empty ones.
pub(crate) fn header_lines(
    from: Option<String>,
    to: Option<String>,
    cc: Option<String>,
    date: Option<String>,
) -> Vec<(&'static str, String)> {
    [("From", from), ("To", to), ("Cc", cc), ("Date", date)]
        .into_iter()
        .filter_map(|(name, value)| {
            value
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .map(|value| (name, value))
        })
        .collect()
}

/// The document of the print view.
#[derive(Clone, Copy)]
pub(crate) struct Printing {
    document: RwSignal<Option<PrintDocument>>,
}

impl Printing {
    pub(crate) fn provide() -> Self {
        let printing = Self {
            document: RwSignal::new(None),
        };
        provide_context(printing);
        printing
    }

    /// Lays out `document` in the print view, then has the backend print the window.
    pub(crate) fn print(self, ui: Ui, document: PrintDocument) {
        self.document.set(Some(document));
        leptos::task::spawn_local(async move {
            // The view renders before the webview is asked to print.
            gloo_timers::future::TimeoutFuture::new(0).await;
            ui.report(crate::api::print_message().await);
        });
    }
}

/// The print view: a child of the page's body, hidden on screen, the only thing printed.
#[component]
pub(crate) fn PrintView() -> impl IntoView {
    let printing = expect_context::<Printing>();
    view! {
        <article class="print-view" aria-hidden="true">
            {move || printing.document.get().map(|document| {
                let headers = document.headers.into_iter().map(|(name, value)| view! {
                    <dt>{name}":"</dt>
                    <dd>{value}</dd>
                }).collect_view();
                let body = match document.body {
                    PrintBody::Text(text) => view! { <pre class="print-body">{text}</pre> }.into_any(),
                    PrintBody::Html(html) => view! { <HtmlBody html /> }.into_any(),
                };
                view! {
                    <h1 class="print-subject">{document.subject}</h1>
                    <dl class="print-headers">{headers}</dl>
                    <hr />
                    {body}
                }
            })}
        </article>
    }
}

/// The sanitised HTML in a shadow root: the app's styles and ids stay apart from the mail's.
#[component]
fn HtmlBody(html: String) -> impl IntoView {
    let host = NodeRef::<html::Div>::new();
    Effect::new(move |_| {
        let Some(host) = host.get() else {
            return;
        };
        let root = host.shadow_root().or_else(|| {
            let init = web_sys::ShadowRootInit::new(web_sys::ShadowRootMode::Open);
            host.attach_shadow(&init).ok()
        });
        if let Some(root) = root {
            root.set_inner_html(&html);
        }
    });
    view! { <div class="print-body print-html" node_ref=host></div> }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_headers_are_left_out_and_the_order_kept() {
        let lines = header_lines(
            Some("Ann <ann@example.org>".to_owned()),
            Some(" me@example.org ".to_owned()),
            Some("  ".to_owned()),
            Some("Tue, 1 Dec 2026, 10:00".to_owned()),
        );
        assert_eq!(
            lines,
            [
                ("From", "Ann <ann@example.org>".to_owned()),
                ("To", "me@example.org".to_owned()),
                ("Date", "Tue, 1 Dec 2026, 10:00".to_owned()),
            ]
        );
        assert_eq!(header_lines(None, None, None, None), []);
    }
}
