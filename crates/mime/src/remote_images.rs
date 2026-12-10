//! Remote images (`<img src="http(s)://…">`) of an HTML body, for the reader to load on
//! request without the iframe ever making a request itself.
//!
//! The sanitiser keeps no remote address in the HTML. With
//! [`crate::display_with_remote_images`] each remote image instead gets a placeholder
//! `src="hermod-remote:<n>"` (a scheme nothing loads), `<n>` indexing
//! [`crate::DisplayMessage::remote_images`]. The app fetches what it allows itself (with its
//! own checks) and puts each image in as a `data:` URL with [`fill_remote_images`], which also
//! drops every placeholder left: the reader never sees one. An image the HTML shows at 1×1 or
//! smaller is a tracking pixel and gets no placeholder at all.

use std::sync::Mutex;

/// The most distinct remote images one message may load.
pub const MAX_REMOTE_IMAGES: usize = 48;
/// The longest remote image address kept.
const MAX_URL_LENGTH: usize = 2048;
/// The scheme of the placeholders.
const PLACEHOLDER: &str = "hermod-remote:";
/// A placeholder as html5ever serialises it inside a tag (values are always double-quoted,
/// with `"` escaped, so this cannot occur inside another attribute's value).
const PLACEHOLDER_ATTRIBUTE: &str = " src=\"hermod-remote:";

/// The remote image addresses met while sanitising, in document order, each once.
#[derive(Debug, Default)]
pub(crate) struct RemoteReferences {
    urls: Mutex<Vec<String>>,
}

impl RemoteReferences {
    /// The placeholder for the `src` value `src` if it is an absolute `http` or `https`
    /// address (ammonia has dropped every other scheme by now) and the message has room for
    /// another image.
    pub(crate) fn placeholder(&self, src: &str) -> Option<String> {
        let src = src.trim();
        let web = ["http://", "https://"].iter().any(|scheme| {
            src.get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
        });
        if !web || src.len() > MAX_URL_LENGTH || src.chars().any(char::is_whitespace) {
            return None;
        }
        let mut urls = self
            .urls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = match urls.iter().position(|url| url == src) {
            Some(index) => index,
            None if urls.len() < MAX_REMOTE_IMAGES => {
                urls.push(src.to_owned());
                urls.len() - 1
            }
            None => return None,
        };
        Some(format!("{PLACEHOLDER}{index}"))
    }

    /// `html` (the sanitiser's output with these placeholders) without tracking pixels, and
    /// the addresses its placeholders now index.
    pub(crate) fn finish(&self, html: &str) -> (String, Vec<String>) {
        let urls = std::mem::take(
            &mut *self
                .urls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let mut kept: Vec<String> = Vec::new();
        let html = rewrite_placeholders(html, |index, tag| {
            let url = urls.get(index)?;
            if is_tiny(tag) {
                return None;
            }
            let position = kept.iter().position(|kept| kept == url).unwrap_or_else(|| {
                kept.push(url.clone());
                kept.len() - 1
            });
            Some(format!("{PLACEHOLDER}{position}"))
        });
        (html, kept)
    }
}

/// `html` with each remote image placeholder replaced by `image(n)` (a `data:` URL of
/// [`crate::DisplayMessage::remote_images`]`[n]`) or, where it gives None, without the
/// image's `src`. Call it on every HTML with placeholders before it is shown.
pub fn fill_remote_images(html: &str, mut image: impl FnMut(usize) -> Option<String>) -> String {
    rewrite_placeholders(html, |index, _| {
        image(index).filter(|url| is_data_image_url(url))
    })
}

/// Only what the app made from bytes it checked may go in: a raster `data:` URL in base64,
/// nothing that could close the attribute.
fn is_data_image_url(url: &str) -> bool {
    ["png", "jpeg", "gif", "webp"].iter().any(|kind| {
        url.strip_prefix("data:image/")
            .and_then(|rest| rest.strip_prefix(kind))
            .and_then(|rest| rest.strip_prefix(";base64,"))
            .is_some_and(|data| {
                data.bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
            })
    })
}

/// `html` with the `src` placeholder of each `<img>` tag replaced by `replace(n, tag)` or, for
/// None, removed.
fn rewrite_placeholders(
    html: &str,
    mut replace: impl FnMut(usize, &str) -> Option<String>,
) -> String {
    let mut rewritten = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        rewritten.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = crate::links::tag_end(rest) else {
            break;
        };
        let (tag, after) = rest.split_at(end);
        rest = after;
        match placeholder_in(tag) {
            Some((range, index)) => {
                rewritten.push_str(&tag[..range.start]);
                if let Some(value) = replace(index, tag) {
                    rewritten.push_str(" src=\"");
                    rewritten.push_str(&value);
                    rewritten.push('"');
                }
                rewritten.push_str(&tag[range.end..]);
            }
            None => rewritten.push_str(tag),
        }
    }
    rewritten.push_str(rest);
    rewritten
}

/// Where the placeholder attribute of an `<img>` tag is, and its number.
fn placeholder_in(tag: &str) -> Option<(std::ops::Range<usize>, usize)> {
    let inner = tag.strip_prefix("<img")?;
    if !inner.starts_with([' ', '>', '/']) {
        return None;
    }
    let start = tag.find(PLACEHOLDER_ATTRIBUTE)?;
    let digits_start = start + PLACEHOLDER_ATTRIBUTE.len();
    let digits_length = tag[digits_start..].find('"')?;
    let index = tag[digits_start..digits_start + digits_length]
        .parse()
        .ok()?;
    Some((start..digits_start + digits_length + 1, index))
}

/// The tag shows its image at most 1×1 pixels (a tracking pixel).
fn is_tiny(tag: &str) -> bool {
    let at_most_one = |name: &str| {
        attribute(tag, name).is_some_and(|value| {
            value
                .trim()
                .trim_end_matches("px")
                .parse::<f64>()
                .is_ok_and(|pixels| pixels <= 1.0)
        })
    };
    at_most_one("width") && at_most_one("height")
}

/// The raw value of attribute `name` in a serialised tag.
fn attribute<'tag>(tag: &'tag str, name: &str) -> Option<&'tag str> {
    let marker = format!(" {name}=\"");
    let start = tag.find(&marker)? + marker.len();
    let length = tag[start..].find('"')?;
    Some(&tag[start..start + length])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inline_images::InlineImages;

    fn clean(html: &str) -> (String, Vec<String>) {
        let remote = std::sync::Arc::new(RemoteReferences::default());
        let cleaned = crate::sanitize::sanitize_html(
            html,
            InlineImages::default(),
            Some(std::sync::Arc::clone(&remote)),
        );
        remote.finish(&cleaned)
    }

    #[test]
    fn remote_images_become_numbered_placeholders() {
        let (html, urls) = clean(
            r#"<p><img src="https://a.example/1.png" alt="One"><img src="HTTP://b.example/2.gif"><img src="https://a.example/1.png"></p>"#,
        );
        assert_eq!(
            html,
            r#"<p><img src="hermod-remote:0" alt="One"><img src="hermod-remote:1"><img src="hermod-remote:0"></p>"#
        );
        assert_eq!(urls, ["https://a.example/1.png", "HTTP://b.example/2.gif"]);
    }

    #[test]
    fn senders_cannot_write_placeholders_or_other_schemes() {
        for hostile in [
            r#"<img src="hermod-remote:0">"#,
            r#"<img src="ftp://a.example/x.png">"#,
            r#"<img src="//a.example/x.png">"#,
            r#"<img src="data:image/png;base64,AAAA">"#,
            r#"<img srcset="https://a.example/x.png 1x">"#,
            r#"<p data-x=' src="hermod-remote:0"'>x</p>"#,
        ] {
            let (html, urls) = clean(hostile);
            assert!(urls.is_empty(), "{hostile}: {urls:?}");
            assert!(!html.contains("src=\"hermod"), "{hostile}: {html}");
        }
    }

    #[test]
    fn tracking_pixels_get_no_placeholder() {
        let (html, urls) = clean(
            r#"<img src="https://t.example/o.gif" width="1" height="1"><img src="https://t.example/z.gif" width="0px" height="0"><img src="https://a.example/logo.png" width="1" height="40">"#,
        );
        assert_eq!(urls, ["https://a.example/logo.png"]);
        assert_eq!(html.matches("hermod-remote:0").count(), 1, "{html}");
        assert_eq!(html.matches("src=").count(), 1, "{html}");
    }

    #[test]
    fn the_number_of_images_is_capped() {
        use std::fmt::Write as _;
        let mut html = String::new();
        for index in 0..MAX_REMOTE_IMAGES + 5 {
            let _ = write!(html, r#"<img src="https://a.example/{index}.png">"#);
        }
        let (_, urls) = clean(&html);
        assert_eq!(urls.len(), MAX_REMOTE_IMAGES);
    }

    #[test]
    fn filling_puts_in_checked_data_urls_and_drops_the_rest() {
        let html = r#"<img src="hermod-remote:0" alt="a"><img src="hermod-remote:1"><p>src="hermod-remote:0"</p>"#;
        let filled = fill_remote_images(html, |index| match index {
            0 => Some("data:image/png;base64,iVBORw0K".to_owned()),
            _ => Some("javascript:alert(1)".to_owned()),
        });
        assert_eq!(
            filled,
            r#"<img src="data:image/png;base64,iVBORw0K" alt="a"><img><p>src="hermod-remote:0"</p>"#
        );
        let dropped = fill_remote_images(html, |_| None);
        assert!(!dropped.contains("<img src"), "{dropped}");
        assert!(!is_data_image_url("data:image/svg+xml;base64,PHN2Zz4="));
        assert!(!is_data_image_url("data:image/png;base64,AA\"onerror=x"));
    }
}
