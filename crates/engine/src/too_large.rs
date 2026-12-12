//! Stand-ins of mail stored by its header only: its header fields but those of its content,
//! then a plain text note, so the message shows in the list (sender, subject, date) and the
//! reader can say why its body is missing. Which messages are stand-ins is marked in the store
//! (`headers_only`), never by the stand-in's text, which a sender could imitate.
//!
//! Mail the download options or Free space keep without its body ([`headers_only`]) gets it
//! downloaded when it is read ([`crate::bodies`]). Mail larger than Hermod downloads by itself
//! ([`crate::DownloadLimits`]; [`to_download`]) is downloaded only when the user asks
//! ([`crate::manual`]).

/// The header field of a stand-in with the size of the message on the server (for whoever
/// looks at the stored bytes; Hermod goes by the store).
const SIZE_FIELD: &str = "X-Hermod-Headers-Only";
/// The header field that marked stand-ins of too large mail before schema version 4: left out
/// of new stand-ins, like [`SIZE_FIELD`], should a sender have put it in.
const OLD_MARK: &str = "X-Hermod-Too-Large";

/// The message to store for `message` (its header, or the whole message) of `size` bytes on
/// the server, stored by its header only: its header fields but those of its content, then a
/// plain text body saying the body is downloaded when the message is read. Built from the
/// header alone, so the same message always gets the same stand-in.
pub(crate) fn headers_only(message: &[u8], size: u64) -> Vec<u8> {
    let kilobytes = size.div_ceil(1024);
    stand_in(
        message,
        size,
        &format!(
            "Only the header of this message is stored ({kilobytes} KB on the server).\r\n\
             \r\n\
             Hermod downloads the rest when you open it while connected to the server.\r\n"
        ),
    )
}

/// The message to store for `message` (its header) of `size` bytes on the server, too large
/// to download by itself: as [`headers_only`], with a note that the user downloads it.
pub(crate) fn to_download(message: &[u8], size: u64) -> Vec<u8> {
    let megabytes = megabytes(size);
    stand_in(
        message,
        size,
        &format!(
            "This message is too large to download by itself ({megabytes} MB).\r\n\
             \r\n\
             Use Download to get it from the server.\r\n"
        ),
    )
}

/// The header of a POP3 message too large to download whose server sends no header (`TOP`):
/// its subject says so.
pub(crate) fn unknown_header(size: u64) -> Vec<u8> {
    format!("Subject: Message too large: {} MB\r\n\r\n", megabytes(size)).into_bytes()
}

/// `size` bytes in whole megabytes (10^6), rounded up, as the reader shows them.
pub(crate) fn megabytes(size: u64) -> u64 {
    size.div_ceil(1_000_000)
}

fn stand_in(message: &[u8], size: u64, note: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(message.len().min(64 * 1024) + 512);
    for field in fields(message) {
        if !is_content_field(field) {
            bytes.extend_from_slice(field);
        }
    }
    bytes.extend_from_slice(
        format!(
            "MIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             Content-Transfer-Encoding: 8bit\r\n\
             {SIZE_FIELD}: {size}\r\n\
             \r\n\
             {note}"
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
        || name == SIZE_FIELD.to_ascii_lowercase()
        || name == OLD_MARK.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stand_in_to_download_keeps_the_header_and_says_why() {
        let header = b"From: Ann <ann@example.org>\r\nSubject: Holiday\r\n photos\r\n\
                       Content-Type: multipart/mixed;\r\n boundary=b\r\nMIME-Version: 1.0\r\n\
                       X-Hermod-Too-Large: 1\r\nX-Hermod-Headers-Only: 2\r\n\r\n";
        let text = String::from_utf8(to_download(header, 150_000_000)).expect("utf-8");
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
        assert!(!text.contains("X-Hermod-Too-Large"), "{text}");
        assert_eq!(text.matches("X-Hermod-Headers-Only").count(), 1, "{text}");
        assert!(
            text.contains("X-Hermod-Headers-Only: 150000000\r\n"),
            "{text}"
        );
        assert!(
            text.contains("too large to download by itself (150 MB)"),
            "{text}"
        );
        let fields = hermod_mime::index_fields(text.as_bytes());
        assert_eq!(fields.envelope.subject.as_deref(), Some("Holiday photos"));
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
    fn an_unknown_header_names_the_size() {
        let stand_in = to_download(&unknown_header(300_000_001), 300_000_001);
        let fields = hermod_mime::index_fields(&stand_in);
        assert_eq!(
            fields.envelope.subject.as_deref(),
            Some("Message too large: 301 MB")
        );
    }
}
