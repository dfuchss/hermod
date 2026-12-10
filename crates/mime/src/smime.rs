//! S/MIME (RFC 8551): the `multipart/signed` and `application/pkcs7-mime` wrappers of outgoing
//! mail; [`crate::security`] finds them in incoming mail.
//!
//! Own code: no maintained crate builds RFC 8551 structures; the MIME writing is
//! `mail-builder`'s, the CMS (DER) comes from gpgsm through hermod-gpg.

use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::text::Text;
use mail_builder::mime::{BodyPart, MimePart, make_boundary};

use crate::compose::{base64_lines, write_part};

const SIGNATURE_TYPE: &str = "application/pkcs7-signature";
const ENVELOPED_TYPE: &str = "application/pkcs7-mime";

/// The `multipart/signed` entity of `signed` (the exact bytes the signature was made over) and
/// its DER detached `signature`; `micalg` is the hash, e.g. `sha-256`.
pub fn smime_signed_body(signed: &[u8], signature: &[u8], micalg: &str) -> Vec<u8> {
    let signature_part = MimePart::new(
        ContentType::new(SIGNATURE_TYPE).attribute("name", "smime.p7s"),
        BodyPart::Binary(base64_lines(signature).into_bytes().into()),
    )
    .header(
        "Content-Description",
        Text::new("S/MIME Cryptographic Signature"),
    )
    .transfer_encoding("base64")
    .attachment("smime.p7s");
    write_part(MimePart::new(
        ContentType::new("multipart/signed")
            .attribute("protocol", SIGNATURE_TYPE)
            .attribute("micalg", micalg.to_owned())
            .attribute("boundary", make_boundary("_")),
        vec![MimePart::raw(signed), signature_part],
    ))
}

/// The `application/pkcs7-mime; smime-type=enveloped-data` entity around DER `enveloped`.
pub fn smime_enveloped_body(enveloped: &[u8]) -> Vec<u8> {
    write_part(
        MimePart::new(
            ContentType::new(ENVELOPED_TYPE)
                .attribute("smime-type", "enveloped-data")
                .attribute("name", "smime.p7m"),
            BodyPart::Binary(base64_lines(enveloped).into_bytes().into()),
        )
        .header("Content-Description", Text::new("S/MIME Encrypted Message"))
        .transfer_encoding("base64")
        .attachment("smime.p7m"),
    )
}
