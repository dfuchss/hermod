use std::borrow::Cow;
use std::collections::HashSet;

use ammonia::{Builder, UrlRelative};

use crate::inline_images::InlineImages;

/// Cleans HTML for display in a sandboxed iframe.
///
/// ammonia's defaults already drop `script`/`style` (with content), `on*` handlers, `style`
/// attributes (so CSS `url()` cannot load), `target` and `iframe`/`object`/`link`/`base`. On
/// top of that nothing can load from anywhere: an `<img>` keeps its `src` only if it is a
/// `cid:` reference to one of `images`, which becomes that image's `data:` URL. Links keep an
/// absolute `http`, `https` or `mailto` address (with `rel="noopener noreferrer"`) for the app
/// to route through its confirmation (see [`crate::route_links`]); relative addresses and every
/// other URL attribute are dropped.
pub(crate) fn sanitize_html(html: &str, images: InlineImages) -> String {
    Builder::default()
        .url_schemes(HashSet::from(["http", "https", "mailto", "cid"]))
        .url_relative(UrlRelative::Deny)
        .attribute_filter(move |element, attribute, value| {
            filter_attribute(&images, element, attribute, value)
        })
        .clean(html)
        .to_string()
}

/// ammonia has checked the scheme of URL attributes against the list above by now.
fn filter_attribute<'u>(
    images: &InlineImages,
    element: &str,
    attribute: &str,
    value: &'u str,
) -> Option<Cow<'u, str>> {
    match (element, attribute) {
        ("img", "src") => images.resolve(value).map(Cow::Owned),
        ("a", "href") => {
            let web_or_mail = ["http:", "https:", "mailto:"].iter().any(|scheme| {
                value
                    .get(..scheme.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
            });
            web_or_mail.then_some(Cow::Borrowed(value))
        }
        (_, "src" | "href" | "srcset" | "cite" | "xlink:href") => None,
        _ => Some(Cow::Borrowed(value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(html: &str) -> String {
        let images = InlineImages::from_urls([(
            "logo@x".to_owned(),
            "data:image/png;base64,AAAA".to_owned(),
        )]);
        sanitize_html(html, images)
    }

    #[test]
    fn web_and_mail_links_stay_for_routing() {
        assert_eq!(
            clean(r#"<a href="https://example.org/a?b=1&amp;c=2" target="_blank">x</a>"#),
            r#"<a href="https://example.org/a?b=1&amp;c=2" rel="noopener noreferrer">x</a>"#
        );
        assert!(clean(r#"<a href="mailto:a@example.org">m</a>"#).contains("href=\"mailto:"));
        for refused in [
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "file:///etc/passwd",
            "cid:logo@x",
            "page.html",
            "//evil.example/x",
            "#top",
            "tauri://localhost/",
        ] {
            let cleaned = clean(&format!(r#"<a href="{refused}">x</a>"#));
            assert!(!cleaned.contains("href"), "{refused}: {cleaned}");
        }
    }

    #[test]
    fn only_inline_images_load() {
        assert_eq!(
            clean(r#"<img src="cid:logo@x" alt="Logo">"#),
            r#"<img src="data:image/png;base64,AAAA" alt="Logo">"#
        );
        for blocked in [
            r#"<img src="https://tracker.example/p.gif">"#,
            r#"<img src="cid:missing@x">"#,
            r#"<img src="data:image/png;base64,AAAA">"#,
            r#"<img srcset="https://tracker.example/p.gif 1x">"#,
            r#"<img src="//tracker.example/p.gif">"#,
        ] {
            let cleaned = clean(blocked);
            assert!(!cleaned.contains("src"), "{blocked}: {cleaned}");
        }
        assert!(!clean(r#"<blockquote cite="https://x.example/">q</blockquote>"#).contains("cite"));
    }
}
