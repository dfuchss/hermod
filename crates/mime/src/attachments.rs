//! The files of a received message: their bytes for saving or opening, and for a forward.
//!
//! A part is named by its id in document order ([`crate::AttachmentInfo::part`]), which is the
//! same every time the same bytes are parsed: the reader lists the attachments of the shown
//! entity (the decrypted one for encrypted mail) and asks for one of them later by that id.

use crate::compose::OutgoingAttachment;
use crate::{attachment_info, is_signature, parse};
use mail_parser::{Message, MessagePart};

/// One attachment of a received message with its decoded bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// As the sender wrote it: untrusted, to be sanitised before it names a file.
    pub filename: Option<String>,
    /// Lowercase `type/subtype`.
    pub mime_type: String,
    pub data: Vec<u8>,
}

/// Attachment `part` of the message `raw`, if `part` is one of the attachments the reader
/// lists (never a body part, a signature or a part of an attached message).
pub fn attachment(raw: &[u8], part: u32) -> Option<Attachment> {
    let message = parse(raw)?;
    listed(&message)
        .find(|candidate| candidate.id() == part)
        .map(|found| decoded(&found))
}

/// Every attachment the reader lists for the message `raw`, in order.
pub fn attachments(raw: &[u8]) -> Vec<Attachment> {
    parse(raw).map_or_else(Vec::new, |message| {
        listed(&message).map(|part| decoded(&part)).collect()
    })
}

/// Whether the message `raw` holds encrypted content anywhere (PGP/MIME, S/MIME, inline PGP):
/// what is made of it must not go out unencrypted without the user saying so.
pub fn is_encrypted(raw: &[u8]) -> bool {
    parse(raw).is_some_and(|message| crate::encrypted::is_encrypted(&message))
}

/// The attachments the reader lists: every attachment of the message except detached
/// signatures, which are shown as the verdict.
pub(crate) fn listed<'m>(message: &'m Message<'_>) -> impl Iterator<Item = MessagePart<'m>> {
    message
        .attachments()
        .filter(|part| !is_signature(&attachment_info(*part).mime_type))
}

/// The listed attachments of `message` as attachments of an outgoing message (a forward, or a
/// draft opened again).
pub(crate) fn outgoing(message: &Message<'_>) -> Vec<OutgoingAttachment> {
    listed(message)
        .map(|part| {
            let attachment = decoded(&part);
            OutgoingAttachment {
                filename: attachment
                    .filename
                    .unwrap_or_else(|| "attachment".to_owned()),
                mime_type: attachment.mime_type,
                data: attachment.data,
            }
        })
        .collect()
}

/// The file name `name` (the sender's) as it reads: without control characters and the
/// invisible ones that change how it reads (a right-to-left override makes `invoice`,
/// U+202E, `fdp.exe` read `invoiceexe.pdf`; zero-width, joiner, filler and tag characters
/// hide what is there), and every run of spaces of any kind as one space (so no wide gap
/// pushes the real extension out of sight). Not yet a safe name for a file: separators and
/// the like stay.
pub fn visible_file_name(name: &str) -> String {
    let mut visible = String::with_capacity(name.len());
    for character in name.chars().filter(|character| !is_invisible(*character)) {
        if character.is_whitespace() {
            if !visible.ends_with(' ') {
                visible.push(' ');
            }
        } else {
            visible.push(character);
        }
    }
    visible
}

/// Control characters and the invisible ones that change how a name reads: bidirectional
/// overrides, isolates and marks, zero-width and joining characters, fillers, variation
/// selectors and tags.
fn is_invisible(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{17b4}'
                | '\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

fn decoded(part: &MessagePart<'_>) -> Attachment {
    let info = attachment_info(*part);
    Attachment {
        filename: info.filename,
        mime_type: info.mime_type,
        data: part.decoded().into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIL: &[u8] = b"From: a@example.org\r\n\
        Subject: Files\r\n\
        Content-Type: multipart/mixed; boundary=b\r\n\r\n\
        --b\r\n\
        Content-Type: text/plain\r\n\r\n\
        Body\r\n\
        --b\r\n\
        Content-Type: application/pdf; name=plan.pdf\r\n\
        Content-Disposition: attachment; filename=plan.pdf\r\n\
        Content-Transfer-Encoding: base64\r\n\r\n\
        JVBERi0xLjQ=\r\n\
        --b\r\n\
        Content-Type: application/pgp-signature\r\n\
        Content-Disposition: attachment; filename=signature.asc\r\n\r\n\
        sig\r\n\
        --b--\r\n";

    #[test]
    fn attachments_are_fetched_by_the_part_id_the_reader_lists() {
        let shown = crate::display(MAIL);
        assert_eq!(shown.attachments.len(), 1);
        let part = shown.attachments[0].part;
        let fetched = attachment(MAIL, part).unwrap();
        assert_eq!(fetched.filename.as_deref(), Some("plan.pdf"));
        assert_eq!(fetched.mime_type, "application/pdf");
        assert_eq!(fetched.data, b"%PDF-1.4");
        assert_eq!(attachments(MAIL), [fetched]);
    }

    #[test]
    fn a_large_attachment_comes_out_whole() {
        use base64::Engine as _;
        let data: Vec<u8> = (0..=250u8).cycle().take(20 * 1024 * 1024).collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&data);
        let lines: Vec<&str> = encoded
            .as_bytes()
            .chunks(76)
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect();
        let raw = format!(
            "From: a@example.org\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\nBig file\r\n\
             --b\r\nContent-Type: application/zip\r\n\
             Content-Disposition: attachment; filename=big.zip\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{}\r\n--b--\r\n",
            lines.join("\r\n")
        );
        let shown = crate::display(raw.as_bytes());
        assert_eq!(shown.attachments[0].size, data.len());
        let fetched = attachment(raw.as_bytes(), shown.attachments[0].part).unwrap();
        assert!(fetched.data == data);
    }

    #[test]
    fn file_names_show_what_they_are() {
        assert_eq!(
            visible_file_name("invoice\u{202e}fdp.exe"),
            "invoicefdp.exe"
        );
        assert_eq!(
            visible_file_name("a\u{200b}b\u{2066}c\u{feff}d\u{ad}e\u{e0041}f\u{fe0f}.txt"),
            "abcdef.txt"
        );
        assert_eq!(
            visible_file_name("invoice.pdf\u{3000}\u{2003}      \u{a0}.exe"),
            "invoice.pdf .exe"
        );
        assert_eq!(
            visible_file_name("line\r\nbreak\u{0}\u{2028}.txt"),
            "linebreak.txt"
        );
        assert_eq!(
            visible_file_name("Übersicht 2026.pdf"),
            "Übersicht 2026.pdf"
        );
        // The reader lists, and a forward sends, the visible name.
        let raw = String::from_utf8(MAIL.to_vec())
            .unwrap()
            .replace("filename=plan.pdf", "filename=\"pl\u{202e}fdp.exe\"")
            .into_bytes();
        let shown = crate::display(&raw);
        assert_eq!(shown.attachments[0].filename.as_deref(), Some("plfdp.exe"));
        assert_eq!(attachments(&raw)[0].filename.as_deref(), Some("plfdp.exe"));
    }

    #[test]
    fn body_parts_and_signatures_are_not_attachments() {
        let parsed = parse(MAIL).unwrap();
        for part in parsed.parts() {
            let listed = part.attachment_name() == Some("plan.pdf");
            assert_eq!(
                attachment(MAIL, part.id()).is_some(),
                listed,
                "{}",
                part.id()
            );
        }
        assert_eq!(attachment(MAIL, 9999), None);
        assert_eq!(attachment(b"", 0), None);
    }
}
