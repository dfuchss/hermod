//! Header protection (RFC 9788), one layer for both schemes: outgoing signed or encrypted mail
//! carries copies of its header fields on the root of the part that is signed and/or encrypted
//! (the Cryptographic Payload), marked `hp="clear"` (signed only) or `hp="cipher"`
//! (encrypted); an encrypted message's outer `Subject` is `[...]` and the payload records what
//! went outside in `HP-Outer` fields (`hcp_baseline`). Incoming, [`protected_headers`] reads
//! them back from a payload; the engine decides when they may be shown.
//!
//! Own code: no maintained crate implements RFC 9788; the MIME writing is `mail-builder`'s,
//! the parsing `mail-parser`'s. Legacy display parts are not written: clients without header
//! protection show `[...]` as the subject of encrypted mail.
//!
//! Thunderbird reads no RFC 9788 yet (bug 1991625), only its predecessor, which marks the same
//! part with `protected-headers="v1"`: outgoing payloads carry that parameter too (an encrypted
//! text in a `multipart/mixed`, as Thunderbird ignores it on a text: bug 1835803), and
//! [`older_protected_subject`] reads the subject of mail that has nothing else.

use std::borrow::Cow;

use mail_builder::headers::HeaderType;
use mail_builder::headers::raw::Raw;
use mail_builder::mime::{BodyPart, MimePart};

use crate::compose::{
    Draft, MessageIdentity, TextEncoding, body_part_with, message_headers, multipart, write_part,
};
use crate::pgp::has_from_line;

/// The outer `Subject` of an encrypted message with protected headers (RFC 9788, 3.2.1).
pub use hermod_protocol::OBSCURED_SUBJECT;

/// The `hp` parameter of a Cryptographic Payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderProtection {
    /// `hp="clear"`: signed, not confidential.
    Clear,
    /// `hp="cipher"`: encrypted; the outer header is obscured.
    Cipher,
}

impl HeaderProtection {
    fn value(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Cipher => "cipher",
        }
    }
}

/// The protected header fields found in a Cryptographic Payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedHeaders {
    pub protection: HeaderProtection,
    /// The protected fields (`Subject`, `From`, `To`, `Cc`, ...).
    pub envelope: crate::Envelope,
    /// The protected `From` addresses (see [`crate::sender_addresses`]).
    pub senders: Vec<String>,
    /// The protected `To` and `Cc` addresses.
    pub recipients: Vec<String>,
}

/// The body of `draft` as the Cryptographic Payload (the bytes a signature covers or that are
/// encrypted): its root carries the message's header fields and `hp`. Like
/// [`crate::signable_body`], every part is base64 if a line would start with `From `.
pub fn protected_body(
    draft: &Draft,
    identity: &MessageIdentity,
    protection: HeaderProtection,
) -> Vec<u8> {
    let write = |encoding| {
        let mut part = body_part_with(draft, encoding);
        let is_multipart = matches!(part.contents, BodyPart::Multipart(_));
        if protection == HeaderProtection::Cipher && !is_multipart {
            part = multipart("multipart/mixed", vec![part]);
        }
        protect_part(&mut part, draft, identity, protection);
        write_part(part)
    };
    let automatic = write(TextEncoding::Automatic);
    if has_from_line(&automatic) {
        write(TextEncoding::Base64)
    } else {
        automatic
    }
}

/// Adds `hp` to the part's `Content-Type`, the header fields before it and, for an encrypted
/// payload, an `HP-Outer` field per field that is also outside (with what it says there).
fn protect_part<'x>(
    part: &mut MimePart<'x>,
    draft: &'x Draft,
    identity: &MessageIdentity,
    protection: HeaderProtection,
) {
    for (name, value) in &mut part.headers {
        if let ("Content-Type", HeaderType::ContentType(content_type)) = (name.as_ref(), value) {
            content_type.attributes.extend([
                (Cow::Borrowed("hp"), Cow::Borrowed(protection.value())),
                (Cow::Borrowed("protected-headers"), Cow::Borrowed("v1")),
            ]);
        }
    }
    let Some(from) = draft.from.as_ref() else {
        return;
    };
    let mut fields: Vec<(Cow<'x, str>, HeaderType<'x>)> =
        message_headers(draft, from, identity, &draft.subject)
            .headers
            .into_iter()
            .filter(|(name, _)| name != "User-Agent")
            .collect();
    if protection == HeaderProtection::Cipher {
        let outer: Vec<(Cow<'x, str>, HeaderType<'x>)> = fields
            .iter()
            .map(|(name, value)| {
                let shown = if name == "Subject" {
                    OBSCURED_SUBJECT.to_owned()
                } else {
                    written_value(name, value)
                };
                (
                    Cow::Borrowed("HP-Outer"),
                    HeaderType::Raw(Raw::new(format!("{name}: {shown}"))),
                )
            })
            .collect();
        fields.extend(outer);
    }
    part.headers.splice(0..0, fields);
}

/// A header value as `mail-builder` writes it, unfolded.
fn written_value(name: &str, value: &HeaderType<'_>) -> String {
    use mail_builder::headers::Header;
    let mut written = Vec::new();
    value.write_header(&mut written, name.len() + 2);
    String::from_utf8_lossy(&written)
        .replace("\r\n", "")
        .trim()
        .to_owned()
}

/// The protected headers of the Cryptographic Payload `payload` (a MIME entity): `None` unless
/// its root has `hp="clear"` or `hp="cipher"`. Whether they may be shown (the payload was
/// decrypted, or its signature holds) is the caller's decision.
pub fn protected_headers(payload: &[u8]) -> Option<ProtectedHeaders> {
    let message = crate::parse(payload)?;
    let hp = message
        .root_part()
        .content_type()
        .and_then(|content_type| content_type.attribute("hp"))
        .map(|value| value.trim().to_ascii_lowercase())?;
    let protection = match hp.as_str() {
        "clear" => HeaderProtection::Clear,
        "cipher" => HeaderProtection::Cipher,
        _ => return None,
    };
    let envelope = crate::envelope(&message);
    // A payload without a protected From has nothing to vouch for.
    envelope.from.as_ref()?;
    Some(ProtectedHeaders {
        protection,
        envelope,
        senders: crate::from_addresses(&message),
        recipients: crate::to_and_cc(&message),
    })
}

/// The subject in the decrypted `payload` if its root is marked `protected-headers="v1"`, as
/// clients from before RFC 9788 do. The marker does not say which fields were hidden, so only
/// the subject is taken.
pub fn older_protected_subject(payload: &[u8]) -> Option<String> {
    let message = crate::parse(payload)?;
    let version = message
        .root_part()
        .content_type()?
        .attribute("protected-headers")?;
    (version.trim() == "v1")
        .then(|| crate::envelope(&message).subject)
        .flatten()
}

/// The Cryptographic Payload of decrypted or unwrapped content: the signed part of a
/// `multipart/signed` at its top, else the content itself.
pub fn payload_of(content: &[u8]) -> Cow<'_, [u8]> {
    match crate::security_structure(content).signed {
        Some(signed) if signed.covers_whole_message => Cow::Owned(signed.signed),
        _ => Cow::Borrowed(content),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mailbox;

    fn draft() -> Draft {
        Draft {
            from: Some(Mailbox {
                name: Some("Ada".to_owned()),
                email: "ada@example.org".to_owned(),
            }),
            to: vec![Mailbox {
                name: None,
                email: "bob@example.com".to_owned(),
            }],
            subject: "Secret plans".to_owned(),
            body_markdown: "Hello\n".to_owned(),
            ..Draft::default()
        }
    }

    fn identity() -> MessageIdentity {
        MessageIdentity {
            message_id: "1@example.org".to_owned(),
            date: 1_700_000_000,
        }
    }

    #[test]
    fn an_encrypted_payload_carries_the_fields_and_what_went_outside() {
        let body = protected_body(&draft(), &identity(), HeaderProtection::Cipher);
        let text = String::from_utf8(body.clone()).unwrap();
        assert!(
            text.contains("hp=\"cipher\"") || text.contains("hp=cipher"),
            "{text}"
        );
        assert!(text.contains("HP-Outer: Subject: [...]"), "{text}");
        // For Thunderbird, which reads only the older marker, and only on a multipart.
        let message = crate::parse(&body).expect("parsed");
        assert!(matches!(
            message.root_part().kind(),
            mail_parser::PartKind::Multipart
        ));
        assert_eq!(
            older_protected_subject(&body).as_deref(),
            Some("Secret plans")
        );
        assert!(
            text.contains("HP-Outer: From: \"Ada\" <ada@example.org>"),
            "{text}"
        );
        let found = protected_headers(&body).expect("protected headers");
        assert_eq!(found.protection, HeaderProtection::Cipher);
        assert_eq!(found.envelope.subject.as_deref(), Some("Secret plans"));
        assert_eq!(found.envelope.message_id.as_deref(), Some("1@example.org"));
        assert_eq!(found.envelope.date, Some(1_700_000_000));
        assert_eq!(found.senders, ["ada@example.org"]);
    }

    #[test]
    fn a_signed_payload_has_no_outer_record() {
        let body = protected_body(&draft(), &identity(), HeaderProtection::Clear);
        let text = String::from_utf8(body.clone()).unwrap();
        assert!(!text.contains("HP-Outer"), "{text}");
        assert_eq!(
            protected_headers(&body).map(|found| found.protection),
            Some(HeaderProtection::Clear)
        );
    }

    #[test]
    fn a_payload_without_hp_has_no_protected_headers() {
        let body = crate::signable_body(&draft());
        assert_eq!(protected_headers(&body), None);
        let other = b"Content-Type: text/plain; hp=\"other\"\r\nFrom: a@b.c\r\n\r\nx\r\n";
        assert_eq!(protected_headers(other), None);
        assert_eq!(older_protected_subject(&body), None);
    }

    #[test]
    fn the_older_marker_gives_only_the_subject() {
        let payload = b"Subject: Secret plans\r\nFrom: a@b.c\r\n\
            Content-Type: multipart/mixed; boundary=\"x\"; protected-headers=\"v1\"\r\n\r\n\
            --x\r\nContent-Type: text/plain\r\n\r\nHello\r\n--x--\r\n";
        assert_eq!(protected_headers(payload), None);
        assert_eq!(
            older_protected_subject(payload).as_deref(),
            Some("Secret plans")
        );
    }
}
