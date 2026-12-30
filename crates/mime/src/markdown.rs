//! The user's own Markdown in the reader.
//!
//! Hermod's compose text is Markdown, sent as it is as `text/plain` (see [`crate::compose`]).
//! The part says so with the `Content-Type` parameter [`MARKUP_PARAMETER`]`="markdown"`;
//! mail Hermod wrote before it did carries Hermod's `User-Agent` instead. Either can be forged,
//! so this module only finds the Markdown ([`markdown_source`]); whether it is the user's own
//! is the engine's call. [`render_markdown`] then renders it with the converter compose uses
//! for the HTML alternative (raw HTML shown as text) and cleans the result like an HTML part:
//! the same sanitiser (which also keeps the look of its tables), remote images as placeholders,
//! links left for routing.

use std::borrow::Cow;
use std::sync::Arc;

use mail_parser::{Message, MessagePart, PartKind};

use crate::inline_images::InlineImages;
use crate::remote_images::RemoteReferences;

/// The `Content-Type` parameter of the `text/plain` part Hermod writes; its value is
/// [`MARKDOWN`]. Clients that do not know it ignore it (RFC 2045, 5.1).
pub(crate) const MARKUP_PARAMETER: &str = "hermod-markup";
/// The value of [`MARKUP_PARAMETER`]: the text is Markdown.
pub(crate) const MARKDOWN: &str = "markdown";
/// The `User-Agent` of mail Hermod wrote (before it marked its Markdown part).
const HERMOD_AGENT: &str = "Hermod/";

/// How the rendered Markdown is set: the iframe has no style sheet (the app's CSP allows no
/// `<style>`, and the sanitiser drops every `style`), so the wrapper Hermod adds after cleaning
/// carries it.
const WRAPPER_STYLE: &str = "font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', \
    system-ui, sans-serif; font-size: 14px; line-height: 1.55; color: #1f2328; \
    overflow-wrap: anywhere; max-width: 72em";

/// The Markdown of a message Hermod wrote: the text of its only text body part, if that part
/// is `text/plain` and marked as Markdown (or the message carries Hermod's `User-Agent`).
/// `None` for any other message.
pub fn markdown_source(raw: &[u8]) -> Option<String> {
    crate::parse(raw).and_then(|message| source(&message))
}

/// [`markdown_source`] of a parsed message: at most as much text as the reader shows.
pub(crate) fn source(message: &Message<'_>) -> Option<String> {
    let mut parts = message.text_body();
    let part = parts.next()?;
    if parts.next().is_some() || !is_plain_text(&part) {
        return None;
    }
    let marked = part
        .content_type()
        .and_then(|content_type| content_type.attribute(MARKUP_PARAMETER))
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(MARKDOWN));
    if !marked && !written_by_hermod(message) {
        return None;
    }
    let text = part.text()?;
    Some(crate::body::truncate_text(&text.replace("\r\n", "\n")).to_owned())
}

/// A `text/plain` part (a part without `Content-Type` is one too, RFC 2045, 5.2).
fn is_plain_text(part: &MessagePart<'_>) -> bool {
    matches!(part.kind(), PartKind::Text)
        && part.content_type().is_none_or(|content_type| {
            content_type.ctype() == "text"
                && content_type.subtype().is_none_or(|sub| sub == "plain")
        })
}

/// The message's `User-Agent` names Hermod.
fn written_by_hermod(message: &Message<'_>) -> bool {
    message.headers().iter().any(|header| {
        header.name().as_str().eq_ignore_ascii_case("User-Agent")
            && String::from_utf8_lossy(header.raw_value())
                .trim()
                .starts_with(HERMOD_AGENT)
    })
}

/// `markdown` as the reader shows it: rendered as compose renders the HTML alternative (raw
/// HTML in it stays text), cleaned like an HTML part, with placeholders for its remote images
/// (see [`crate::fill_remote_images`]), and the addresses they index.
pub fn render_markdown(markdown: &str) -> (String, Vec<String>) {
    let html = crate::compose::markdown_to_html(markdown);
    let html = crate::body::bounded(&html);
    let references = Arc::new(RemoteReferences::default());
    let cleaned = crate::sanitize::sanitize_own_markdown(&html, Arc::clone(&references));
    let (cleaned, urls) = references.finish(&cleaned);
    (
        format!("<div style=\"{WRAPPER_STYLE}\">{cleaned}</div>"),
        urls,
    )
}

/// `html` cut to size and sanitised for the reader ([`crate::sanitize`]); with `remote`, its
/// remote images become placeholders, listed in the addresses returned.
pub(crate) fn clean_html(html: &str, images: InlineImages, remote: bool) -> (String, Vec<String>) {
    let html: Cow<'_, str> = crate::body::bounded(html);
    if !remote {
        return (
            crate::sanitize::sanitize_html(&html, images, None),
            Vec::new(),
        );
    }
    let references = Arc::new(RemoteReferences::default());
    let cleaned = crate::sanitize::sanitize_html(&html, images, Some(Arc::clone(&references)));
    references.finish(&cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(content_type: &str, extra_headers: &str, body: &str) -> Vec<u8> {
        format!(
            "From: Ada <ada@example.org>\r\nSubject: s\r\n{extra_headers}\
             Content-Type: {content_type}\r\n\r\n{body}\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn a_marked_plain_text_part_is_markdown() {
        let raw = message(
            "text/plain; charset=\"utf-8\"; hermod-markup=\"markdown\"",
            "",
            "**hermod**",
        );
        assert_eq!(
            markdown_source(&raw).as_deref().map(str::trim_end),
            Some("**hermod**")
        );
    }

    #[test]
    fn mail_hermod_wrote_before_the_marker_is_markdown() {
        let raw = message(
            "text/plain; charset=utf-8",
            "User-Agent: Hermod/0.1.0\r\n",
            "*x*",
        );
        assert_eq!(
            markdown_source(&raw).as_deref().map(str::trim_end),
            Some("*x*")
        );
    }

    #[test]
    fn other_mail_is_not_markdown() {
        for raw in [
            message("text/plain; charset=utf-8", "", "**plain**"),
            message("text/plain", "User-Agent: Thunderbird/128\r\n", "**plain**"),
            message("text/plain; hermod-markup=other", "", "**plain**"),
            message("text/html; hermod-markup=markdown", "", "<b>html</b>"),
        ] {
            assert_eq!(markdown_source(&raw), None);
        }
        // Two text parts: not one Markdown body.
        let mixed = b"From: a@example.org\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
            --b\r\nContent-Type: text/plain; hermod-markup=markdown\r\n\r\n**one**\r\n\
            --b\r\nContent-Type: text/plain\r\n\r\ntwo\r\n--b--\r\n";
        assert_eq!(markdown_source(mixed), None);
    }

    /// Raw HTML and scripts in the Markdown are text in the rendered HTML; the Markdown's
    /// own formatting renders.
    #[test]
    fn rendering_escapes_raw_html() {
        let (html, urls) = render_markdown(
            "**bold** <script>alert(1)</script>\n\n<img src=x onerror=alert(1)>\n\n\
             <a href=\"https://evil.example\">bank</a>\n",
        );
        assert_eq!(urls, Vec::<String>::new());
        assert!(html.contains("<strong>bold</strong>"), "{html}");
        for live in ["<script", "<img", "<a "] {
            assert!(!html.contains(live), "{live} in {html}");
        }
        assert!(
            html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "{html}"
        );
    }

    /// Links are kept for routing (web and mail only); remote images become placeholders.
    #[test]
    fn links_and_images_are_cleaned_like_html_mail() {
        let (html, urls) = render_markdown(
            "[site](https://example.org) [x](javascript:alert(1)) \
             ![map](https://maps.example/m.png) ![local](file:///etc/passwd)\n",
        );
        assert!(
            html.contains("<a href=\"https://example.org\" rel=\"noopener noreferrer\">site</a>"),
            "{html}"
        );
        assert!(!html.contains("javascript"), "{html}");
        assert!(!html.contains("file:"), "{html}");
        assert!(!html.contains("maps.example"), "{html}");
        assert!(html.contains("src=\"hermod-remote:0\""), "{html}");
        assert_eq!(urls, vec!["https://maps.example/m.png".to_owned()]);
    }

    #[test]
    fn every_supported_element_renders() {
        let (html, _) = render_markdown(
            "## Plan\n\n*soon* and **now**\n\n- one\n- two\n\n> quoted\n\n`code`\n",
        );
        for element in [
            "<h2>",
            "<em>",
            "<strong>",
            "<ul>",
            "<li>",
            "<blockquote>",
            "<code>",
        ] {
            assert!(html.contains(element), "{element} in {html}");
        }
    }
}
