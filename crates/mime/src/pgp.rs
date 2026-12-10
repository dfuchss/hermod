//! PGP/MIME (RFC 3156): the `multipart/signed` and `multipart/encrypted` wrappers of outgoing
//! mail, and finding the signed or encrypted data in incoming mail.
//!
//! Own code: no maintained crate builds or takes apart RFC 3156 structures; the MIME writing is
//! `mail-builder`'s, the parsing (with the byte offsets a signature check needs) `mail-parser`'s.
//! The `OpenPGP` work itself is hermod-gpg's.

use std::borrow::Cow;

use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::text::Text;
use mail_builder::mime::{BodyPart, MimePart, make_boundary};
use mail_parser::{MessagePart, PartKind};

use crate::compose::{Draft, TextEncoding, body_part_with, write_part};

const SIGNATURE_TYPE: &str = "application/pgp-signature";
const ENCRYPTED_TYPE: &str = "application/pgp-encrypted";
/// How deep [`find_signed`] looks for a signed part below the top level.
const MAX_DEPTH: usize = 16;

/// The body of `draft` as the bytes a signature covers (its `Content-*` headers included). A
/// line starting with `From ` is changed by some transports (mbox `>From ` quoting), which
/// would break the signature, so then every part is base64-encoded (RFC 3156, section 3).
/// Lines with trailing whitespace are already quoted-printable or base64 (`mail-builder`).
pub fn signable_body(draft: &Draft) -> Vec<u8> {
    let automatic = write_part(body_part_with(draft, TextEncoding::Automatic));
    if has_from_line(&automatic) {
        write_part(body_part_with(draft, TextEncoding::Base64))
    } else {
        automatic
    }
}

/// Whether a line of `bytes` starts with `From `; a bare CR counts as a line end too.
pub fn has_from_line(bytes: &[u8]) -> bool {
    bytes.starts_with(b"From ")
        || bytes
            .windows(6)
            .any(|window| window == b"\nFrom " || window == b"\rFrom ")
}

/// The `multipart/signed` entity of `signed` (the exact bytes the signature was made over) and
/// its armored detached `signature`; `micalg` is the hash, e.g. `pgp-sha256`.
pub fn signed_body(signed: &[u8], signature: &[u8], micalg: &str) -> Vec<u8> {
    let signature = to_crlf(signature).into_owned();
    let signature_part = MimePart::new(
        ContentType::new(SIGNATURE_TYPE).attribute("name", "signature.asc"),
        BodyPart::Binary(signature.into()),
    )
    .header(
        "Content-Description",
        Text::new("OpenPGP digital signature"),
    )
    .transfer_encoding("7bit")
    .attachment("signature.asc");
    write_part(MimePart::new(
        ContentType::new("multipart/signed")
            .attribute("micalg", micalg.to_owned())
            .attribute("protocol", SIGNATURE_TYPE)
            .attribute("boundary", make_boundary("_")),
        vec![MimePart::raw(signed), signature_part],
    ))
}

/// The `multipart/encrypted` entity around an armored `OpenPGP` message.
pub fn encrypted_body(armored: &[u8]) -> Vec<u8> {
    let armored = to_crlf(armored).into_owned();
    let control = MimePart::new(ENCRYPTED_TYPE, BodyPart::Binary(b"Version: 1\r\n".into()))
        .header(
            "Content-Description",
            Text::new("PGP/MIME version identification"),
        )
        .transfer_encoding("7bit");
    let payload = MimePart::new(
        ContentType::new("application/octet-stream").attribute("name", "encrypted.asc"),
        BodyPart::Binary(armored.into()),
    )
    .header(
        "Content-Description",
        Text::new("OpenPGP encrypted message"),
    )
    .header(
        "Content-Disposition",
        ContentType::new("inline").attribute("filename", "encrypted.asc"),
    )
    .transfer_encoding("7bit");
    write_part(MimePart::new(
        ContentType::new("multipart/encrypted")
            .attribute("protocol", ENCRYPTED_TYPE)
            .attribute("boundary", make_boundary("_")),
        vec![control, payload],
    ))
}

/// `bytes` with every line ending CRLF: the canonical form signatures are made over (RFC 3156,
/// section 5). gpg writes armor with bare LF.
pub fn to_crlf(bytes: &[u8]) -> Cow<'_, [u8]> {
    let has_bare_line_feed = bytes
        .iter()
        .enumerate()
        .any(|(index, &byte)| byte == b'\n' && (index == 0 || bytes[index - 1] != b'\r'));
    if !has_bare_line_feed {
        return Cow::Borrowed(bytes);
    }
    let mut canonical = Vec::with_capacity(bytes.len() + bytes.len() / 32);
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' && (index == 0 || bytes[index - 1] != b'\r') {
            canonical.push(b'\r');
        }
        canonical.push(byte);
    }
    Cow::Owned(canonical)
}

/// A `multipart/signed` part found in a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedData {
    /// The exact bytes the signature covers, line endings made CRLF.
    pub signed: Vec<u8>,
    /// The detached signature (decoded content of the signature part).
    pub signature: Vec<u8>,
    /// The signed part is the whole message; false if it is only a part of it, e.g. with an
    /// unsigned footer a mailing list added.
    pub covers_whole_message: bool,
}

/// The PGP/MIME structure of a message, as far as Hermod acts on it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PgpStructure {
    /// The armored ciphertext when the message itself (its top level) is `multipart/encrypted`;
    /// only then is it decrypted automatically (EFAIL: decrypted content is never shown
    /// together with content around it).
    pub encrypted: Option<Vec<u8>>,
    /// The first `multipart/signed` part, preferably the top level.
    pub signed: Option<SignedData>,
    /// Encrypted content that is not decrypted automatically: a nested encrypted part, inline
    /// PGP, S/MIME.
    pub encrypted_elsewhere: bool,
}

/// Finds the PGP/MIME parts of `raw` (a message or, after decryption, a MIME entity).
pub fn pgp_structure(raw: &[u8]) -> PgpStructure {
    let Some(message) = crate::parse(raw) else {
        return PgpStructure::default();
    };
    let root = message.root_part();
    if let Some(ciphertext) = encrypted_content(&root) {
        return PgpStructure {
            encrypted: Some(ciphertext),
            signed: None,
            encrypted_elsewhere: false,
        };
    }
    PgpStructure {
        encrypted: None,
        signed: find_signed(&root, 0).map(|mut found| {
            found.covers_whole_message = signed_content(&root).is_some();
            found
        }),
        encrypted_elsewhere: crate::encrypted::is_encrypted(&message),
    }
}

/// The ciphertext of a `multipart/encrypted` part (RFC 3156, section 4): a control part
/// `application/pgp-encrypted`, then the data as `application/octet-stream`.
fn encrypted_content(part: &MessagePart<'_>) -> Option<Vec<u8>> {
    if !part.is_content_type("multipart", "encrypted") || !has_protocol(part, ENCRYPTED_TYPE) {
        return None;
    }
    let children: Vec<MessagePart<'_>> = part.children().collect();
    match children.as_slice() {
        [control, data]
            if control.is_content_type("application", "pgp-encrypted")
                && data.is_content_type("application", "octet-stream") =>
        {
            Some(data.decoded().into_owned())
        }
        _ => None,
    }
}

/// The signed data of a `multipart/signed` part (RFC 3156, section 5): exactly two parts, the
/// signed one and `application/pgp-signature`.
fn signed_content(part: &MessagePart<'_>) -> Option<SignedData> {
    if !part.is_content_type("multipart", "signed") || !has_protocol(part, SIGNATURE_TYPE) {
        return None;
    }
    let children: Vec<MessagePart<'_>> = part.children().collect();
    match children.as_slice() {
        [signed, signature] if signature.is_content_type("application", "pgp-signature") => {
            Some(SignedData {
                signed: to_crlf(signed.raw()).into_owned(),
                signature: signature.decoded().into_owned(),
                covers_whole_message: false,
            })
        }
        _ => None,
    }
}

/// The first signed part in document order, not looking into attached messages (a forwarded
/// signed message says nothing about this one).
fn find_signed(part: &MessagePart<'_>, depth: usize) -> Option<SignedData> {
    if let Some(found) = signed_content(part) {
        return Some(found);
    }
    if depth >= MAX_DEPTH || !matches!(part.kind(), PartKind::Multipart) {
        return None;
    }
    part.children()
        .find_map(|child| find_signed(&child, depth + 1))
}

fn has_protocol(part: &MessagePart<'_>, protocol: &str) -> bool {
    part.content_type()
        .and_then(|content_type| content_type.attribute("protocol"))
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(protocol))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings_become_crlf_once() {
        assert_eq!(to_crlf(b"a\nb\r\nc\n").as_ref(), b"a\r\nb\r\nc\r\n");
        assert!(matches!(to_crlf(b"a\r\nb"), Cow::Borrowed(_)));
        assert_eq!(to_crlf(b"\n").as_ref(), b"\r\n");
    }

    #[test]
    fn from_lines_are_found_at_line_starts_only() {
        assert!(has_from_line(b"From me"));
        assert!(has_from_line(b"x\r\nFrom me"));
        assert!(!has_from_line(b"x From me\r\nfrom me"));
    }
}
