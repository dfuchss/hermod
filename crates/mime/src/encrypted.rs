use mail_parser::{Message, MessagePart, PartKind};

const PGP_MESSAGE_ARMOR: &str = "-----BEGIN PGP MESSAGE-----";

/// Whether any part of the message, however deeply nested, is encrypted: PGP/MIME, S/MIME or
/// inline PGP.
pub(crate) fn is_encrypted(message: &Message<'_>) -> bool {
    message
        .parts()
        .any(|part| has_encrypted_content_type(&part) || has_inline_pgp(&part))
}

fn has_encrypted_content_type(part: &MessagePart<'_>) -> bool {
    part.is_content_type("multipart", "encrypted")
        || part.is_content_type("application", "pgp-encrypted")
        || part.is_content_type("application", "pkcs7-mime")
        || part.is_content_type("application", "x-pkcs7-mime")
}

fn has_inline_pgp(part: &MessagePart<'_>) -> bool {
    matches!(part.kind(), PartKind::Text | PartKind::Html)
        && part
            .text()
            .is_some_and(|text| text.contains(PGP_MESSAGE_ARMOR))
}
