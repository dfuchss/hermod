//! Messages larger than Hermod downloads ([`MAX_MESSAGE_BYTES`] by their `RFC822.SIZE`): the
//! sync fetches only their header and stores it with a short text body that says so, so the
//! message shows in the list (sender, subject, date) and the reader explains why it is empty.
//! It is stored like any message, so later syncs do not try again; the rest of the mailbox
//! syncs as usual.

use hermod_imap::{MAX_MESSAGE_BYTES, RawMessage};

/// The header field that marks a stored stand-in, with the size the server reported.
const MARK: &str = "X-Hermod-Too-Large";

/// Whether a message of `size` bytes (as the server reports it) is too large to download.
pub(crate) fn is_too_large(size: u64) -> bool {
    size > MAX_MESSAGE_BYTES
}

/// The message to store for `header` (the header of a message of `size` bytes): its header
/// fields but those of its content, then a plain text body saying it was not downloaded.
pub(crate) fn stand_in(header: &RawMessage, size: u64) -> RawMessage {
    let mut bytes = Vec::with_capacity(header.bytes.len() + 512);
    for field in fields(&header.bytes) {
        if !is_content_field(field) {
            bytes.extend_from_slice(field);
        }
    }
    let megabytes = size.div_ceil(1_000_000);
    let limit = MAX_MESSAGE_BYTES / 1_000_000;
    bytes.extend_from_slice(
        format!(
            "MIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             Content-Transfer-Encoding: 8bit\r\n\
             {MARK}: {size}\r\n\
             \r\n\
             Too large to download ({megabytes} MB).\r\n\
             \r\n\
             Hermod downloads messages of up to {limit} MB. This one stays on the server: \
             open it in your provider's webmail or another mail app.\r\n"
        )
        .as_bytes(),
    );
    RawMessage {
        uid: header.uid,
        internal_date: header.internal_date,
        bytes,
    }
}

/// Whether `stored` is a stand-in made by [`stand_in`]: its last header field is the mark.
pub(crate) fn is_stand_in(stored: &[u8]) -> bool {
    fields(stored).last().is_some_and(|field| {
        let name = field.split(|byte| *byte == b':').next().unwrap_or_default();
        String::from_utf8_lossy(name)
            .trim()
            .eq_ignore_ascii_case(MARK)
    })
}

/// The header fields of `header`, each with its folded lines and line ends, up to the blank
/// line that ends the header.
fn fields(header: &[u8]) -> Vec<&[u8]> {
    let mut fields: Vec<&[u8]> = Vec::new();
    let mut start = 0;
    for line in header.split_inclusive(|byte| *byte == b'\n') {
        let end = start + line.len();
        if matches!(line, b"\r\n" | b"\n") {
            break;
        }
        match (line.first(), fields.last_mut()) {
            // A folded line continues the field before it.
            (Some(b' ' | b'\t'), Some(last)) => *last = &header[end - line.len() - last.len()..end],
            _ => fields.push(line),
        }
        start = end;
    }
    fields
}

/// Whether `field` describes the content left out (`Content-*`, `MIME-Version`) or is a mark
/// of Hermod's own that a sender may have put in.
fn is_content_field(field: &[u8]) -> bool {
    let name = field.split(|byte| *byte == b':').next().unwrap_or_default();
    let name = String::from_utf8_lossy(name).trim().to_ascii_lowercase();
    name.starts_with("content-") || name == "mime-version" || name == MARK.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_imap::Uid;

    #[test]
    fn the_stand_in_keeps_the_header_and_says_why() {
        let header = RawMessage {
            uid: Uid(4),
            internal_date: Some(7),
            bytes: b"From: Ann <ann@example.org>\r\nSubject: Holiday\r\n photos\r\n\
                     Content-Type: multipart/mixed;\r\n boundary=b\r\nMIME-Version: 1.0\r\n\
                     X-Hermod-Too-Large: 1\r\n\r\n"
                .to_vec(),
        };
        let stored = stand_in(&header, 150_000_000);
        assert_eq!(stored.uid, Uid(4));
        assert_eq!(stored.internal_date, Some(7));
        let text = String::from_utf8(stored.bytes).expect("utf-8");
        assert!(
            text.starts_with(
                "From: Ann <ann@example.org>\r\nSubject: Holiday\r\n photos\r\nMIME-Version: 1.0\r\n\
                 Content-Type: text/plain; charset=utf-8\r\n"
            ),
            "{text}"
        );
        assert!(
            !text.contains("multipart") && !text.contains("boundary"),
            "{text}"
        );
        assert_eq!(text.matches("X-Hermod-Too-Large").count(), 1, "{text}");
        assert!(text.contains("X-Hermod-Too-Large: 150000000\r\n"), "{text}");
        assert!(
            text.contains("\r\n\r\nToo large to download (150 MB).\r\n"),
            "{text}"
        );
        let fields = hermod_mime::index_fields(text.as_bytes());
        assert_eq!(fields.envelope.subject.as_deref(), Some("Holiday photos"));
        assert!(fields.body_text.contains("Too large to download"));
    }

    #[test]
    fn only_messages_over_the_cap_are_too_large() {
        assert!(!is_too_large(MAX_MESSAGE_BYTES));
        assert!(is_too_large(MAX_MESSAGE_BYTES + 1));
    }
}
