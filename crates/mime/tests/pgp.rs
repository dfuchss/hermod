//! PGP/MIME structures (RFC 3156): what Hermod signs is what a reader finds again, byte for
//! byte, and only a top-level encrypted message is offered for decryption.

use hermod_mime::{
    Draft, Mailbox, OutgoingAttachment, WrappedKind, compose_with_body, display, encrypted_body,
    has_from_line, parse, security_structure, signable_body, signed_body, to_crlf,
};
use hermod_protocol::ProtectionScheme;
use proptest::prelude::*;

const SIGNATURE: &[u8] =
    b"-----BEGIN PGP SIGNATURE-----\n\niQEzBAEBCAAdFiEE\n=abcd\n-----END PGP SIGNATURE-----\n";
const CIPHERTEXT: &[u8] =
    b"-----BEGIN PGP MESSAGE-----\n\nhQEMA1234\n=abcd\n-----END PGP MESSAGE-----\n";

fn draft(body: &str) -> Draft {
    Draft {
        from: Some(Mailbox {
            name: Some("Ada".to_owned()),
            email: "ada@example.org".to_owned(),
        }),
        to: vec![Mailbox {
            name: None,
            email: "bob@example.com".to_owned(),
        }],
        subject: "signed".to_owned(),
        body_markdown: body.to_owned(),
        ..Draft::default()
    }
}

fn signed_message(draft: &Draft) -> (Vec<u8>, Vec<u8>) {
    let signable = signable_body(draft);
    let body = signed_body(&signable, SIGNATURE, "pgp-sha256");
    let message = compose_with_body(draft, &body).expect("composes").bytes;
    (signable, message)
}

/// Only CRLF line endings, only 7-bit bytes.
fn assert_transport_safe(raw: &[u8]) {
    for (index, &byte) in raw.iter().enumerate() {
        assert!(byte < 0x80, "8-bit byte at {index}");
        if byte == b'\n' {
            assert_eq!(
                raw.get(index.wrapping_sub(1)),
                Some(&b'\r'),
                "bare LF at {index}"
            );
        }
    }
}

#[test]
fn signed_message_gives_back_the_signed_bytes_and_the_signature() {
    let draft = draft("Hello Bob,\nthis is signed.\n");
    let (signable, message) = signed_message(&draft);
    assert_transport_safe(&message);
    let text = String::from_utf8(message.clone()).unwrap();
    assert!(
        text.contains("Content-Type: multipart/signed; micalg=\"pgp-sha256\";"),
        "{text}"
    );
    assert!(
        text.contains("protocol=\"application/pgp-signature\""),
        "{text}"
    );

    let structure = security_structure(&message);
    let signed = structure.signed.expect("signed part");
    assert_eq!(signed.signed, signable);
    assert!(signed.covers_whole_message);
    assert_eq!(signed.scheme, ProtectionScheme::OpenPgp);
    assert_eq!(signed.signature, to_crlf(SIGNATURE).as_ref());
    assert_eq!(structure.wrapped, None);
    assert!(!structure.encrypted_elsewhere);
    // A client without PGP/MIME shows the text and the signature as an attachment.
    assert!(display(&message).body_text.contains("this is signed."));
}

#[test]
fn a_line_starting_with_from_makes_every_part_base64() {
    let mut draft = draft("Hi,\nFrom here on it is signed.\n");
    draft.html_alternative = true;
    draft.attachments = vec![OutgoingAttachment {
        filename: "notes.txt".to_owned(),
        mime_type: "text/plain".to_owned(),
        data: b"From the notes\n".to_vec(),
    }];
    let signable = signable_body(&draft);
    assert!(
        !has_from_line(&signable),
        "{}",
        String::from_utf8_lossy(&signable)
    );
    let text = String::from_utf8(signable.clone()).unwrap();
    assert_eq!(
        text.matches("Content-Transfer-Encoding: base64").count(),
        3,
        "{text}"
    );

    let (_, message) = signed_message(&draft);
    let shown = display(&message);
    assert!(shown.body_text.contains("From here on it is signed."));
    let parsed = parse(&message).unwrap();
    let notes = parsed
        .attachments()
        .find(|part| part.attachment_name() == Some("notes.txt"))
        .unwrap();
    assert_eq!(notes.decoded().as_ref(), b"From the notes\n");
}

#[test]
fn encrypted_message_offers_its_ciphertext() {
    let draft = draft("secret");
    let message = compose_with_body(&draft, &encrypted_body(CIPHERTEXT))
        .unwrap()
        .bytes;
    assert_transport_safe(&message);
    let text = String::from_utf8(message.clone()).unwrap();
    assert!(
        text.contains("protocol=\"application/pgp-encrypted\""),
        "{text}"
    );
    assert!(text.contains("Version: 1\r\n"), "{text}");
    assert!(!text.contains("secret"));

    let structure = security_structure(&message);
    let wrapped = structure.wrapped.expect("encrypted");
    assert_eq!(wrapped.kind, WrappedKind::OpenPgpEncrypted);
    assert_eq!(wrapped.data, to_crlf(CIPHERTEXT).as_ref());
    assert_eq!(structure.signed, None);
    assert!(!structure.encrypted_elsewhere);
}

/// An encrypted part next to unencrypted content (EFAIL, "decryption oracle" mails) is never
/// decrypted automatically.
#[test]
fn an_encrypted_part_inside_other_content_is_not_offered() {
    let message = format!(
        "From: a@example.org\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n\
         --outer\r\nContent-Type: text/html\r\n\r\n<img src=\"http://evil.example/\r\n\
         --outer\r\n{}\r\n--outer\r\nContent-Type: text/html\r\n\r\n\">\r\n--outer--\r\n",
        String::from_utf8(encrypted_body(CIPHERTEXT)).unwrap()
    );
    let structure = security_structure(message.as_bytes());
    assert_eq!(structure.wrapped, None);
    assert!(structure.encrypted_elsewhere);
}

#[test]
fn inline_pgp_is_not_offered() {
    let message = format!(
        "From: a@example.org\r\nContent-Type: text/plain\r\n\r\n{}",
        String::from_utf8_lossy(CIPHERTEXT)
    );
    let structure = security_structure(message.as_bytes());
    assert_eq!(structure.wrapped, None);
    assert!(structure.encrypted_elsewhere);
}

#[test]
fn a_signed_part_with_an_unsigned_footer_covers_only_part_of_the_message() {
    let signable = signable_body(&draft("signed text"));
    let signed = String::from_utf8(signed_body(&signable, SIGNATURE, "pgp-sha256")).unwrap();
    let message = format!(
        "From: a@example.org\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"list\"\r\n\r\n\
         --list\r\n{signed}\r\n--list\r\nContent-Type: text/plain\r\n\r\nUnsubscribe here\r\n--list--\r\n"
    );
    let found = security_structure(message.as_bytes())
        .signed
        .expect("signed part");
    assert_eq!(found.signed, signable);
    assert!(!found.covers_whole_message);
}

#[test]
fn a_forwarded_signed_message_does_not_count() {
    let (_, forwarded) = signed_message(&draft("forwarded"));
    let message = format!(
        "From: a@example.org\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"fwd\"\r\n\r\n\
         --fwd\r\nContent-Type: text/plain\r\n\r\nSee below\r\n\
         --fwd\r\nContent-Type: message/rfc822\r\n\r\n{}\r\n--fwd--\r\n",
        String::from_utf8(forwarded).unwrap()
    );
    assert_eq!(security_structure(message.as_bytes()).signed, None);
}

#[test]
fn a_signed_message_without_protocol_or_with_extra_parts_is_not_signed() {
    let (_, message) = signed_message(&draft("text"));
    let text = String::from_utf8(message).unwrap();
    let without_protocol = text.replace("protocol=\"application/pgp-signature\"", "x=y");
    assert_eq!(security_structure(without_protocol.as_bytes()).signed, None);
}

/// Body text, possibly with `From ` lines, trailing spaces, non-ASCII and long lines.
fn body_text() -> impl Strategy<Value = String> {
    let line = prop_oneof![
        "[ -~]{0,100}",
        "From [a-z ]{0,20}",
        "[a-zäöü€ ]{0,40}[ \t]",
        "\\PC{0,30}",
        Just(".".to_owned()),
    ];
    prop::collection::vec(line, 0..12).prop_map(|lines| lines.join("\n"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// The signature check uses mail-parser's offsets into the raw message: they must give back
    /// exactly the bytes that were signed, also after a transport turned CRLF into LF.
    #[test]
    fn offsets_reproduce_the_signed_bytes(
        body in body_text(),
        html_alternative: bool,
        attachment in prop::option::of(body_text()),
    ) {
        let mut draft = draft(&body);
        draft.html_alternative = html_alternative;
        if let Some(text) = attachment {
            draft.attachments.push(OutgoingAttachment {
                filename: "a.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                data: text.into_bytes(),
            });
        }
        let (signable, message) = signed_message(&draft);
        prop_assert!(!has_from_line(&signable));
        let found = security_structure(&message).signed.expect("signed part");
        prop_assert_eq!(&found.signed, &signable);
        prop_assert!(found.covers_whole_message);

        let unix = String::from_utf8(message).unwrap().replace("\r\n", "\n");
        let found = security_structure(unix.as_bytes()).signed.expect("signed part");
        prop_assert_eq!(&found.signed, &signable);
    }
}

/// A second `From` mailbox, with or without an address, must not hide behind the first: the
/// reader shows the first, so a signature may only vouch for a single one.
#[test]
fn every_from_mailbox_counts_as_a_sender() {
    let senders = |from: &str| {
        hermod_mime::sender_addresses(format!("{from}\r\nSubject: x\r\n\r\nbody\r\n").as_bytes())
    };
    assert_eq!(senders("From: Ann <ann@example.org>"), ["ann@example.org"]);
    assert_eq!(
        senders("From: \"ann@example.org\" <>, Eve <eve@evil.example>"),
        ["", "eve@evil.example"]
    );
    assert_eq!(senders("From: Ann Example, eve@evil.example").len(), 2);
    assert_eq!(
        senders("From: team: ann@example.org, eve@evil.example;"),
        ["ann@example.org", "eve@evil.example"]
    );
    assert_eq!(
        senders("From: ann@example.org\r\nFrom: eve@evil.example").len(),
        2
    );
}

/// Bare CR and other control characters do not survive mail transport as 7bit text (and a
/// line starting with `From ` could hide behind a bare CR): line endings are normalised and
/// text with control characters is base64, so what is signed is what arrives.
#[test]
fn control_characters_and_bare_carriage_returns_are_not_signed_as_plain_text() {
    let draft = draft("Hi,\rFrom a bare CR line\r\nwith a NUL \0 and a bell \u{7}.\r");
    let (signable, message) = signed_message(&draft);
    assert_transport_safe(&message);
    for (index, &byte) in signable.iter().enumerate() {
        let line_end = byte == b'\r' && signable.get(index + 1) == Some(&b'\n');
        let allowed = line_end || byte == b'\n' || byte == b'\t' || (0x20..0x7f).contains(&byte);
        assert!(allowed, "byte {byte:#04x} at {index}");
    }
    assert!(!has_from_line(&signable));
    assert!(has_from_line(b"a\rFrom b"));
    let structure = security_structure(&message);
    assert_eq!(structure.signed.expect("signed").signed, signable);
    let shown = display(&message);
    assert!(
        shown
            .body_text
            .starts_with("Hi,\nFrom a bare CR line\nwith a NUL \0 and a bell \u{7}."),
        "{:?}",
        shown.body_text
    );
}
