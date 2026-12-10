//! Finding the signed and encrypted data of incoming mail, for both protection schemes:
//! PGP/MIME (RFC 3156) and S/MIME (RFC 8551), including the `x-pkcs7-*` types and `.p7m` /
//! `.p7s` files real clients send.
//!
//! Own code: no maintained crate takes RFC 3156 or RFC 8551 structures apart; the parsing (with
//! the byte offsets a signature check needs) is `mail-parser`'s. CMS itself is never parsed
//! here: what an S/MIME blob without `smime-type` holds is left to gpgsm.

use hermod_protocol::ProtectionScheme;
use mail_parser::{MessagePart, PartKind};

use crate::pgp::{ENCRYPTED_TYPE, SIGNATURE_TYPE, to_crlf};

/// The `protocol` values of an S/MIME `multipart/signed` (RFC 8551 and the older `x-` form).
const SMIME_SIGNATURE_TYPES: [&str; 2] = [
    "application/pkcs7-signature",
    "application/x-pkcs7-signature",
];
/// How deep [`find_signed`] looks for a signed part below the top level.
const MAX_DEPTH: usize = 16;

/// A `multipart/signed` part found in a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedData {
    pub scheme: ProtectionScheme,
    /// The exact bytes the signature covers, line endings made CRLF.
    pub signed: Vec<u8>,
    /// The detached signature (decoded content of the signature part): ASCII armor for
    /// `OpenPGP`, DER for S/MIME.
    pub signature: Vec<u8>,
    /// The signed part is the whole message; false if it is only a part of it, e.g. with an
    /// unsigned footer a mailing list added.
    pub covers_whole_message: bool,
}

/// What a message that is protected as a whole (its top level) holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrappedKind {
    /// `multipart/encrypted` with `application/pgp-encrypted`: armored `OpenPGP`.
    OpenPgpEncrypted,
    /// `application/pkcs7-mime` `enveloped-data` or `authEnveloped-data`.
    SmimeEnveloped,
    /// `application/pkcs7-mime` `signed-data`: the content is inside the signature.
    SmimeSigned,
    /// A `.p7m` without `smime-type`: enveloped or signed, gpgsm tells.
    SmimeUnknown,
}

impl WrappedKind {
    pub fn scheme(self) -> ProtectionScheme {
        match self {
            Self::OpenPgpEncrypted => ProtectionScheme::OpenPgp,
            Self::SmimeEnveloped | Self::SmimeSigned | Self::SmimeUnknown => {
                ProtectionScheme::Smime
            }
        }
    }
}

/// The data of a message protected as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    pub kind: WrappedKind,
    /// The decoded content: the armored `OpenPGP` message, or DER CMS.
    pub data: Vec<u8>,
}

/// The protection structure of a message, as far as Hermod acts on it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecurityStructure {
    /// Set when the message itself (its top level) is encrypted or opaque-signed; only then is
    /// it decrypted or unwrapped automatically (EFAIL: decrypted content is never shown
    /// together with content around it).
    pub wrapped: Option<Wrapped>,
    /// The first `multipart/signed` part, preferably the top level.
    pub signed: Option<SignedData>,
    /// Encrypted content that is not decrypted automatically: a nested encrypted part, inline
    /// PGP.
    pub encrypted_elsewhere: bool,
}

impl SecurityStructure {
    /// The message is encrypted as a whole (or may be: an S/MIME blob without type).
    pub fn is_encrypted(&self) -> bool {
        self.wrapped
            .as_ref()
            .is_some_and(|wrapped| wrapped.kind != WrappedKind::SmimeSigned)
    }
}

/// Finds the protected parts of `raw` (a message or, after decryption, a MIME entity).
pub fn security_structure(raw: &[u8]) -> SecurityStructure {
    let Some(message) = crate::parse(raw) else {
        return SecurityStructure::default();
    };
    let root = message.root_part();
    if let Some(wrapped) = wrapped_content(&root) {
        return SecurityStructure {
            wrapped: Some(wrapped),
            signed: None,
            encrypted_elsewhere: false,
        };
    }
    SecurityStructure {
        wrapped: None,
        signed: find_signed(&root, 0).map(|mut found| {
            found.covers_whole_message = signed_content(&root).is_some();
            found
        }),
        encrypted_elsewhere: crate::encrypted::is_encrypted(&message),
    }
}

fn wrapped_content(part: &MessagePart<'_>) -> Option<Wrapped> {
    if let Some(ciphertext) = pgp_encrypted_content(part) {
        return Some(Wrapped {
            kind: WrappedKind::OpenPgpEncrypted,
            data: ciphertext,
        });
    }
    let kind = smime_kind(part)?;
    Some(Wrapped {
        kind,
        data: part.decoded().into_owned(),
    })
}

/// The ciphertext of a `multipart/encrypted` part (RFC 3156, section 4): a control part
/// `application/pgp-encrypted`, then the data as `application/octet-stream`.
fn pgp_encrypted_content(part: &MessagePart<'_>) -> Option<Vec<u8>> {
    if !part.is_content_type("multipart", "encrypted") || !has_protocol(part, &[ENCRYPTED_TYPE]) {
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

/// What an S/MIME part holds by its type: `application/(x-)pkcs7-mime` with `smime-type`, or
/// a `.p7m` file sent as `application/octet-stream`. Certificates only (`certs-only`, `.p7c`)
/// are no message.
fn smime_kind(part: &MessagePart<'_>) -> Option<WrappedKind> {
    let pkcs7_mime = part.is_content_type("application", "pkcs7-mime")
        || part.is_content_type("application", "x-pkcs7-mime");
    let p7m_file =
        part.is_content_type("application", "octet-stream") && has_extension(part, "p7m");
    if !(pkcs7_mime || p7m_file) {
        return None;
    }
    let smime_type = part
        .content_type()
        .and_then(|content_type| content_type.attribute("smime-type"))
        .map(|value| value.trim().to_ascii_lowercase());
    match smime_type.as_deref() {
        Some("enveloped-data" | "authenveloped-data") => Some(WrappedKind::SmimeEnveloped),
        Some("signed-data") => Some(WrappedKind::SmimeSigned),
        Some(_) => None,
        None if has_extension(part, "p7c") => None,
        None => Some(WrappedKind::SmimeUnknown),
    }
}

/// The part's file name (`Content-Disposition` filename or `Content-Type` name) ends in
/// `.extension`, in any case.
fn has_extension(part: &MessagePart<'_>, extension: &str) -> bool {
    part.attachment_name().is_some_and(|name| {
        std::path::Path::new(name.trim())
            .extension()
            .is_some_and(|found| found.eq_ignore_ascii_case(extension))
    })
}

/// The signed data of a `multipart/signed` part: exactly two parts, the signed one and the
/// signature of the scheme the `protocol` parameter names.
fn signed_content(part: &MessagePart<'_>) -> Option<SignedData> {
    if !part.is_content_type("multipart", "signed") {
        return None;
    }
    let scheme = if has_protocol(part, &[SIGNATURE_TYPE]) {
        ProtectionScheme::OpenPgp
    } else if has_protocol(part, &SMIME_SIGNATURE_TYPES) {
        ProtectionScheme::Smime
    } else {
        return None;
    };
    let children: Vec<MessagePart<'_>> = part.children().collect();
    match children.as_slice() {
        [signed, signature] if is_signature_part(signature, scheme) => Some(SignedData {
            scheme,
            signed: to_crlf(signed.raw()).into_owned(),
            signature: signature.decoded().into_owned(),
            covers_whole_message: false,
        }),
        _ => None,
    }
}

fn is_signature_part(part: &MessagePart<'_>, scheme: ProtectionScheme) -> bool {
    match scheme {
        ProtectionScheme::OpenPgp => part.is_content_type("application", "pgp-signature"),
        ProtectionScheme::Smime => {
            part.is_content_type("application", "pkcs7-signature")
                || part.is_content_type("application", "x-pkcs7-signature")
                || (part.is_content_type("application", "octet-stream")
                    && has_extension(part, "p7s"))
        }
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

fn has_protocol(part: &MessagePart<'_>, protocols: &[&str]) -> bool {
    part.content_type()
        .and_then(|content_type| content_type.attribute("protocol"))
        .is_some_and(|value| {
            protocols
                .iter()
                .any(|protocol| value.trim().eq_ignore_ascii_case(protocol))
        })
}
