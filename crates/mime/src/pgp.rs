//! PGP/MIME (RFC 3156): the `multipart/signed` and `multipart/encrypted` wrappers of outgoing
//! mail; [`crate::security`] finds them in incoming mail.
//!
//! Own code: no maintained crate builds RFC 3156 structures; the MIME writing is
//! `mail-builder`'s. The `OpenPGP` work itself is hermod-gpg's.

use std::borrow::Cow;

use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::text::Text;
use mail_builder::mime::{BodyPart, MimePart, make_boundary};

use crate::compose::{Draft, TextEncoding, body_part_with, write_part};

pub(crate) const SIGNATURE_TYPE: &str = "application/pgp-signature";
pub(crate) const ENCRYPTED_TYPE: &str = "application/pgp-encrypted";

/// The body of `draft` as the bytes a signature covers (its `Content-*` headers included), for
/// both schemes. A line starting with `From ` is changed by some transports (mbox `>From `
/// quoting), which would break the signature, so then every part is base64-encoded (RFC 3156,
/// section 3; RFC 8551, section 3.1.1).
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
