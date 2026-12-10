//! Inline images (`cid:` references, RFC 2392) of an HTML body, as `data:` URLs.
//!
//! The reader shows HTML in an iframe without any sandbox allowance, under a CSP whose
//! `img-src` already allows `data:`; inlining the referenced parts keeps the iframe free of
//! any request (no protocol handler, no state of which message is shown). Only raster images
//! whose bytes say so are inlined (the declared type is the sender's claim), each and all
//! together within a size budget, which counts every reference (an image referenced a
//! thousand times is a thousand copies in the HTML); any other reference loses its `src`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine as _;
use mail_parser::Message;

/// The largest single image inlined, decoded.
pub(crate) const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
/// The most image bytes inlined into one message, decoded.
pub(crate) const MAX_TOTAL_BYTES: usize = 12 * 1024 * 1024;

/// The most `data:` URL bytes put into one message's HTML: [`MAX_TOTAL_BYTES`] of images in
/// base64, with room for the URLs' prefixes.
const MAX_SHOWN_BYTES: usize = MAX_TOTAL_BYTES / 3 * 4 + 64 * 1024;

/// The `data:` URLs of a message's images by Content-ID (without angle brackets), and how
/// much of them the HTML holds so far.
#[derive(Debug, Default)]
pub(crate) struct InlineImages {
    urls: HashMap<String, String>,
    shown: AtomicUsize,
}

impl InlineImages {
    #[cfg(test)]
    pub(crate) fn from_urls(urls: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            urls: urls.into_iter().collect(),
            shown: AtomicUsize::new(0),
        }
    }

    /// The `data:` URL for the `src` value `src` if it is a `cid:` reference to one of the
    /// images and the message's budget has room for another copy of it.
    pub(crate) fn resolve(&self, src: &str) -> Option<String> {
        let url = self.urls.get(content_id(src)?.as_str())?;
        self.shown
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |shown| {
                shown
                    .checked_add(url.len())
                    .filter(|total| *total <= MAX_SHOWN_BYTES)
            })
            .ok()?;
        Some(url.clone())
    }
}

/// The images of `message` an HTML body may reference, in document order until the budget is
/// spent.
pub(crate) fn inline_images(message: &Message<'_>) -> InlineImages {
    let mut images = HashMap::new();
    let mut budget = MAX_TOTAL_BYTES;
    for part in message.parts() {
        let Some(content_id) = part.content_id().map(str::trim) else {
            continue;
        };
        let size = part.decoded_len();
        if content_id.is_empty()
            || size > MAX_IMAGE_BYTES
            || size > budget
            || images.contains_key(content_id)
        {
            continue;
        }
        let bytes = part.decoded();
        let Some(mime_type) = raster_type(&bytes) else {
            continue;
        };
        budget -= bytes.len().min(budget);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        images.insert(
            content_id.to_owned(),
            format!("data:{mime_type};base64,{encoded}"),
        );
    }
    InlineImages {
        urls: images,
        shown: AtomicUsize::new(0),
    }
}

/// The Content-ID a `cid:` reference `src` names, without angle brackets.
fn content_id(src: &str) -> Option<String> {
    let scheme = src.get(..4)?;
    if !scheme.eq_ignore_ascii_case("cid:") {
        return None;
    }
    let content_id = percent_encoding::percent_decode_str(src.get(4..)?)
        .decode_utf8()
        .ok()?;
    Some(
        content_id
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_owned(),
    )
}

/// The type of a PNG, JPEG, GIF or WebP image by its first bytes; anything else (SVG above
/// all, which is a document) is not inlined.
pub fn raster_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    fn related(parts: &[(&str, &str, &[u8])]) -> Vec<u8> {
        let mut raw = b"From: a@example.org\r\nContent-Type: multipart/related; boundary=r\r\n\r\n\
            --r\r\nContent-Type: text/html\r\n\r\n<p>x</p>\r\n"
            .to_vec();
        for (content_id, mime_type, data) in parts {
            let encoded = base64::engine::general_purpose::STANDARD.encode(data);
            raw.extend_from_slice(
                format!(
                    "--r\r\nContent-Type: {mime_type}\r\nContent-ID: <{content_id}>\r\n\
                     Content-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n"
                )
                .as_bytes(),
            );
        }
        raw.extend_from_slice(b"--r--\r\n");
        raw
    }

    fn images_of(raw: &[u8]) -> InlineImages {
        inline_images(&crate::parse(raw).unwrap())
    }

    #[test]
    fn a_referenced_png_becomes_a_data_url() {
        let images = images_of(&related(&[("logo@x", "image/png", PNG)]));
        let url = images.resolve("cid:logo@x").unwrap();
        assert!(
            url.starts_with("data:image/png;base64,iVBORw0KGgo"),
            "{url}"
        );
        assert_eq!(images.resolve("CID:logo%40x"), Some(url));
        assert_eq!(images.resolve("cid:other@x"), None);
        assert_eq!(images.resolve("https://x/logo.png"), None);
        assert_eq!(images.resolve("cid"), None);
    }

    #[test]
    fn hostile_references_are_not_inlined() {
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
        let huge = [PNG, &vec![0; MAX_IMAGE_BYTES]].concat();
        let raw = related(&[
            // A declared image that is not one, an SVG document, and one too large.
            ("fake@x", "image/png", b"MZ\x90\0 not a png"),
            ("svg@x", "image/svg+xml", svg),
            ("huge@x", "image/png", &huge),
            ("html@x", "text/html", b"<script>alert(1)</script>"),
        ]);
        let images = images_of(&raw);
        assert!(images.urls.is_empty(), "{:?}", images.urls.keys());
    }

    #[test]
    fn the_total_budget_holds() {
        let big = [PNG, &vec![0; MAX_IMAGE_BYTES - PNG.len()]].concat();
        let ids: Vec<String> = (0..4).map(|index| format!("{index}@x")).collect();
        let parts: Vec<(&str, &str, &[u8])> = ids
            .iter()
            .map(|id| (id.as_str(), "image/png", big.as_slice()))
            .collect();
        let images = images_of(&related(&parts));
        assert_eq!(images.urls.len(), MAX_TOTAL_BYTES / MAX_IMAGE_BYTES);
        // Each of them can be shown once.
        for id in &ids[..images.urls.len()] {
            assert!(images.resolve(&format!("cid:{id}")).is_some(), "{id}");
        }
    }

    #[test]
    fn every_reference_counts_against_the_budget() {
        let big = [PNG, &vec![0; MAX_IMAGE_BYTES - PNG.len()]].concat();
        let raw = related(&[("big@x", "image/png", &big), ("dot@x", "image/png", PNG)]);
        let message = crate::parse(&raw).unwrap();
        // One large image referenced a thousand times stops at the message's budget.
        let html = r#"<img src="cid:big@x">"#.repeat(1000);
        let cleaned = crate::sanitize::sanitize_html(&html, inline_images(&message), None);
        assert_eq!(
            cleaned.matches("data:").count(),
            MAX_TOTAL_BYTES / MAX_IMAGE_BYTES
        );
        assert!(
            cleaned.len() <= MAX_SHOWN_BYTES + html.len(),
            "{}",
            cleaned.len()
        );
        // A small one may repeat often.
        let html = r#"<img src="cid:dot@x">"#.repeat(1000);
        let cleaned = crate::sanitize::sanitize_html(&html, inline_images(&message), None);
        assert_eq!(cleaned.matches("data:").count(), 1000);
    }

    #[test]
    fn deeply_nested_parts_neither_crash_nor_hide_the_budget() {
        use std::fmt::Write as _;
        let depth = 5000;
        let mut raw = String::from("From: a@example.org\r\n");
        for level in 0..depth {
            let _ = write!(
                raw,
                "Content-Type: multipart/related; boundary=b{level}\r\n\r\n--b{level}\r\n"
            );
        }
        raw.push_str("Content-Type: text/html\r\n\r\n<img src=\"cid:a@x\">\r\n");
        let shown = crate::display(raw.as_bytes());
        assert!(
            shown
                .sanitized_html
                .is_none_or(|html| !html.contains("src")),
            "an image that is not there is not shown"
        );
    }
}
