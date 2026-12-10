//! Inline images (`cid:` references, RFC 2392) of an HTML body, as `data:` URLs.
//!
//! The reader shows HTML in an iframe without any sandbox allowance, under a CSP whose
//! `img-src` already allows `data:`; inlining the referenced parts keeps the iframe free of
//! any request (no protocol handler, no state of which message is shown). Only raster images
//! whose bytes say so are inlined (the declared type is the sender's claim), each and all
//! together within a size budget; any other reference loses its `src`.

use std::collections::HashMap;

use base64::Engine as _;
use mail_parser::Message;

/// The largest single image inlined, decoded.
pub(crate) const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
/// The most image bytes inlined into one message, decoded.
pub(crate) const MAX_TOTAL_BYTES: usize = 12 * 1024 * 1024;

/// `data:` URLs of a message's images by Content-ID (without angle brackets).
pub(crate) type InlineImages = HashMap<String, String>;

/// The images of `message` an HTML body may reference, in document order until the budget is
/// spent.
pub(crate) fn inline_images(message: &Message<'_>) -> InlineImages {
    let mut images = InlineImages::new();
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
    images
}

/// The `data:` URL for the `src` value `src` if it is a `cid:` reference to one of `images`.
pub(crate) fn resolve(images: &InlineImages, src: &str) -> Option<String> {
    let scheme = src.get(..4)?;
    if !scheme.eq_ignore_ascii_case("cid:") {
        return None;
    }
    let content_id = percent_encoding::percent_decode_str(src.get(4..)?)
        .decode_utf8()
        .ok()?;
    let content_id = content_id
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>');
    images.get(content_id).cloned()
}

/// The type of a PNG, JPEG, GIF or WebP image by its first bytes; anything else (SVG above
/// all, which is a document) is not inlined.
fn raster_type(bytes: &[u8]) -> Option<&'static str> {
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
        let url = resolve(&images, "cid:logo@x").unwrap();
        assert!(
            url.starts_with("data:image/png;base64,iVBORw0KGgo"),
            "{url}"
        );
        assert_eq!(resolve(&images, "CID:logo%40x"), Some(url));
        assert_eq!(resolve(&images, "cid:other@x"), None);
        assert_eq!(resolve(&images, "https://x/logo.png"), None);
        assert_eq!(resolve(&images, "cid"), None);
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
        assert!(images.is_empty(), "{:?}", images.keys());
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
        assert_eq!(images.len(), MAX_TOTAL_BYTES / MAX_IMAGE_BYTES);
    }
}
