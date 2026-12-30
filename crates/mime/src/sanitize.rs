use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use ammonia::{Builder, UrlRelative};

use crate::inline_images::InlineImages;
use crate::remote_images::RemoteReferences;
use crate::tables;

/// Cleans HTML for display in a sandboxed iframe.
///
/// ammonia's defaults already drop `script`/`style` (with content), `on*` handlers, `style`
/// attributes (so CSS `url()` cannot load), `target` and `iframe`/`object`/`link`/`base`. On
/// top of that nothing can load from anywhere: an `<img>` keeps its `src` only if it is a
/// `cid:` reference to one of `images`, which becomes that image's `data:` URL, or, with
/// `remote`, an `http(s)` address, which becomes a placeholder the app fills (see
/// [`crate::remote_images`]). Links keep an
/// absolute `http`, `https` or `mailto` address (with `rel="noopener noreferrer"`) for the app
/// to route through its confirmation (see [`crate::route_links`]); relative addresses and every
/// other URL attribute are dropped.
pub(crate) fn sanitize_html(
    html: &str,
    images: InlineImages,
    remote: Option<Arc<RemoteReferences>>,
) -> String {
    mail_cleaner(images, remote).clean(html).to_string()
}

/// [`sanitize_html`] for the HTML Hermod renders from the user's own Markdown: it also keeps
/// the styles of [`crate::tables`], letter for letter, and still no others.
pub(crate) fn sanitize_own_markdown(html: &str, remote: Arc<RemoteReferences>) -> String {
    let header_styles = tables::header_styles();
    let cell_styles = tables::cell_styles();
    let mut cleaner = mail_cleaner(InlineImages::default(), Some(remote));
    cleaner
        .add_tag_attribute_values("div", "style", [tables::WRAPPER_STYLE])
        .add_tag_attribute_values("table", "style", [tables::TABLE_STYLE])
        .add_tag_attribute_values("th", "style", &header_styles)
        .add_tag_attribute_values("td", "style", &cell_styles);
    cleaner.clean(html).to_string()
}

fn mail_cleaner<'a>(images: InlineImages, remote: Option<Arc<RemoteReferences>>) -> Builder<'a> {
    let mut cleaner = Builder::default();
    cleaner
        .url_schemes(HashSet::from(["http", "https", "mailto", "cid"]))
        .url_relative(UrlRelative::Deny)
        .attribute_filter(move |element, attribute, value| {
            filter_attribute(&images, remote.as_deref(), element, attribute, value)
        });
    cleaner
}

/// ammonia has checked the scheme of URL attributes against the list above by now.
fn filter_attribute<'u>(
    images: &InlineImages,
    remote: Option<&RemoteReferences>,
    element: &str,
    attribute: &str,
    value: &'u str,
) -> Option<Cow<'u, str>> {
    match (element, attribute) {
        ("img", "src") => images
            .resolve(value)
            .or_else(|| remote?.placeholder(value))
            .map(Cow::Owned),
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
        sanitize_html(html, images, None)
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

    #[test]
    fn nothing_else_can_navigate_submit_or_load() {
        for hostile in [
            r#"<form action="https://evil.example/"><input name="p"><button>Go</button></form>"#,
            r#"<meta http-equiv="refresh" content="0;url=https://evil.example/">"#,
            r#"<base href="https://evil.example/">"#,
            r#"<map><area href="https://evil.example/" shape="rect"></map>"#,
            r#"<svg><a href="https://evil.example/"><text>x</text></a></svg>"#,
            r#"<svg><a xlink:href="https://evil.example/">x</a></svg>"#,
            r#"<p style="background:url(https://evil.example/t.gif)">x</p>"#,
            r#"<div background="https://evil.example/t.gif">x</div>"#,
            r#"<img src="x" onerror="alert(1)">"#,
            r#"<iframe src="https://evil.example/"></iframe>"#,
            r#"<link rel="stylesheet" href="https://evil.example/s.css">"#,
            r#"<video poster="https://evil.example/p.gif"></video>"#,
            r#"<a href="https://a.example/" ping="https://evil.example/">x</a>"#,
            "<style>@import url(https://evil.example/s.css)</style>",
        ] {
            let cleaned = clean(hostile);
            for marker in [
                "evil", "<form", "<meta", "<base", "<svg", "style", "onerror",
            ] {
                assert!(!cleaned.contains(marker), "{hostile}: {cleaned}");
            }
        }
    }

    /// The table styles are for the user's own Markdown: mail gets none, and there no other.
    #[test]
    fn only_own_markdown_keeps_table_styles_and_no_others() {
        let own = format!("<table style=\"{}\"></table>", tables::TABLE_STYLE);
        assert!(!clean(&own).contains("style"));
        let keep = |html: &str| sanitize_own_markdown(html, Arc::default());
        assert!(keep(&own).contains(&own[..own.len() - "</table>".len()]));
        for refused in [
            "<table><tr><td style=\"position:fixed\">x</td></tr></table>",
            "<table onclick=\"alert(1)\"><tr><td>x</td></tr></table>",
            "<div style=\"overflow-x:auto;margin:1em 0;position:fixed\">x</div>",
        ] {
            let cleaned = keep(refused);
            assert!(
                !cleaned.contains("style") && !cleaned.contains("onclick"),
                "{refused}: {cleaned}"
            );
        }
    }

    #[test]
    fn hidden_scripts_in_link_targets_are_dropped() {
        for hostile in [
            "java&#x09;script:alert(1)",
            "java\tscript:alert(1)",
            "&#x20;javascript:alert(1)",
            "\u{1}javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "jav&#x0A;ascript:alert(1)",
            "&#106;avascript:alert(1)",
            "vbscript:msgbox(1)",
            " https://example.org/",
            "ht&#x09;tps://example.org/",
        ] {
            let cleaned = clean(&format!(r#"<a href="{hostile}">x</a>"#));
            assert!(!cleaned.contains("href"), "{hostile}: {cleaned}");
        }
    }
}
