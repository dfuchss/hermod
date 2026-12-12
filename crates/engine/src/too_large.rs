//! Messages larger than Hermod downloads ([`MAX_MESSAGE_BYTES`] by their `RFC822.SIZE`): the
//! sync fetches only their header and stores it with a short text body that says so, so the
//! message shows in the list (sender, subject, date) and the reader explains why it is empty.
//! It is stored like any message, so later syncs do not try again; the rest of the mailbox
//! syncs as usual.
//!
//! The download options and Free space store other messages the same way, by their header
//! only ([`headers_only`]), but those are marked in the store (`headers_only`), and reading
//! one downloads its body ([`crate::bodies`]).

use hermod_imap::{MAX_MESSAGE_BYTES, RawMessage};

/// The header field that marks a stored stand-in, with the size the server reported.
const MARK: &str = "X-Hermod-Too-Large";
/// The header field that marks the stand-in of a message stored by its header only.
const HEADERS_ONLY_MARK: &str = "X-Hermod-Headers-Only";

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

/// The message to store for `message` (its header, or the whole message) of `size` bytes on
/// the server, stored by its header only: its header fields but those of its content, then a
/// plain text body saying the body is downloaded when the message is read. Built from the
/// header alone, so the same message always gets the same stand-in.
pub(crate) fn headers_only(message: &[u8], size: u64) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(message.len().min(64 * 1024) + 512);
    for field in fields(message) {
        if !is_content_field(field) {
            bytes.extend_from_slice(field);
        }
    }
    let kilobytes = size.div_ceil(1024);
    bytes.extend_from_slice(
        format!(
            "MIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             Content-Transfer-Encoding: 8bit\r\n\
             {HEADERS_ONLY_MARK}: {size}\r\n\
             \r\n\
             Only the header of this message is stored ({kilobytes} KB on the server).\r\n\
             \r\n\
             Hermod downloads the rest when you open it while connected to the server.\r\n"
        )
        .as_bytes(),
    );
    bytes
}

/// Whether the header of `message` announces attachments (`multipart/mixed` at the top): what
/// the message list shows for mail stored by its header only.
pub(crate) fn announces_attachments(message: &[u8]) -> bool {
    fields(message).into_iter().any(|field| {
        let text = String::from_utf8_lossy(field).to_ascii_lowercase();
        text.starts_with("content-type:") && text.contains("multipart/mixed")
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
    name.starts_with("content-")
        || name == "mime-version"
        || name == MARK.to_ascii_lowercase()
        || name == HEADERS_ONLY_MARK.to_ascii_lowercase()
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
    fn a_headers_only_stand_in_keeps_the_header_and_is_the_same_from_header_or_message() {
        let header = b"From: Ann <ann@example.org>\r\nSubject: Q3\r\n\
                       Content-Type: multipart/mixed; boundary=b\r\n\
                       X-Hermod-Headers-Only: 1\r\n\r\n";
        let mut message = header.to_vec();
        message.extend_from_slice(b"--b\r\nContent-Type: text/plain\r\n\r\nsecret\r\n--b--\r\n");
        let stand_in = headers_only(header, 5_000);
        assert_eq!(stand_in, headers_only(&message, 5_000));
        let text = String::from_utf8(stand_in).expect("utf-8");
        assert!(text.starts_with("From: Ann <ann@example.org>\r\nSubject: Q3\r\nMIME-Version"));
        assert!(text.contains("X-Hermod-Headers-Only: 5000\r\n"), "{text}");
        assert_eq!(text.matches("X-Hermod-Headers-Only").count(), 1, "{text}");
        assert!(
            !text.contains("secret") && !text.contains("multipart"),
            "{text}"
        );
        assert!(text.contains("(5 KB on the server)"), "{text}");
        assert!(announces_attachments(header));
        assert!(!announces_attachments(text.as_bytes()));
        let fields = hermod_mime::index_fields(text.as_bytes());
        assert_eq!(fields.envelope.subject.as_deref(), Some("Q3"));
    }

    #[test]
    fn only_messages_over_the_cap_are_too_large() {
        assert!(!is_too_large(MAX_MESSAGE_BYTES));
        assert!(is_too_large(MAX_MESSAGE_BYTES + 1));
    }
}
