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

/// The document of the print view, with the message view that printed it.
#[derive(Clone, Copy)]
pub(crate) struct Printing {
    document: RwSignal<Option<(u64, PrintDocument)>>,
    /// The number the next message view that can print gets.
    next_view: StoredValue<u64>,
}

impl Printing {
    pub(crate) fn provide() -> Self {
        let printing = Self {
            document: RwSignal::new(None),
            next_view: StoredValue::new(0),
        };
        provide_context(printing);
        printing
    }

    /// A message view's way to print: once it is gone, so is what it printed, so the page
    /// does not keep a message the user left (hidden, but in the DOM).
    pub(crate) fn for_view(self) -> ViewPrinting {
        let view = self.next_view.get_value();
        self.next_view.set_value(view.wrapping_add(1));
        let printing = ViewPrinting {
            printing: self,
            view,
        };
        on_cleanup(move || printing.clear());
        printing
    }
}

/// Printing for one message view ([`Printing::for_view`]).
#[derive(Clone, Copy)]
pub(crate) struct ViewPrinting {
    printing: Printing,
    view: u64,
}

impl ViewPrinting {
    /// Lays out `document` in the print view, then has the backend print the window.
    pub(crate) fn print(self, ui: Ui, document: PrintDocument) {
        self.printing.document.set(Some((self.view, document)));
        leptos::task::spawn_local(async move {
            // The view renders before the webview is asked to print.
            gloo_timers::future::TimeoutFuture::new(0).await;
            ui.report(crate::api::print_message().await);
        });
    }

    /// Takes what this view printed out of the print view; another view's stays.
    fn clear(self) {
        let document = self.printing.document;
        if document
            .with_untracked(|printed| printed.as_ref().is_some_and(|(view, _)| *view == self.view))
        {
            document.set(None);
        }
    }

    /// The subject in the print view, for tests.
    #[cfg(test)]
    fn printed(self) -> Option<String> {
        self.printing.document.with_untracked(|printed| {
            printed
                .as_ref()
                .map(|(_, document)| document.subject.clone())
        })
    }
}

/// The print view: a child of the page's body, hidden on screen, the only thing printed.
#[component]
pub(crate) fn PrintView() -> impl IntoView {
    let printing = expect_context::<Printing>();
    view! {
        <article class="print-view" aria-hidden="true">
            {move || printing.document.get().map(|(_, document)| {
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

    fn document(subject: &str) -> PrintDocument {
        PrintDocument {
            subject: subject.to_owned(),
            headers: Vec::new(),
            body: PrintBody::Text(String::new()),
        }
    }

    /// The print view keeps a message only while its view is there.
    #[test]
    fn what_a_message_view_printed_goes_with_it() {
        let owner = Owner::new();
        owner.with(|| {
            let printing = Printing::provide();
            let first_view = Owner::new();
            let first = first_view.with(|| printing.for_view());
            first
                .printing
                .document
                .set(Some((first.view, document("Plans"))));
            assert_eq!(first.printed().as_deref(), Some("Plans"));
            let second_view = Owner::new();
            let second = second_view.with(|| printing.for_view());
            // A view that did not print takes nothing with it.
            second_view.cleanup();
            assert_eq!(first.printed().as_deref(), Some("Plans"));
            first_view.cleanup();
            assert_eq!(first.printed(), None);
            assert_eq!(second.printed(), None);
        });
    }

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
