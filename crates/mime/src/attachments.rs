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
