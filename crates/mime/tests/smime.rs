//! S/MIME structures (RFC 8551): what Hermod signs is what a reader finds again, byte for
//! byte; enveloped and opaque-signed messages are recognized at the top level only, also in the
//! `x-pkcs7` and `.p7m` forms other clients send.

use hermod_mime::{
    Draft, Mailbox, WrappedKind, compose_with_body, display, index_fields, security_structure,
    signable_body, smime_enveloped_body, smime_signed_body,
};
use hermod_protocol::ProtectionScheme;

/// Stand-ins for DER: any bytes, base64 in the message.
const SIGNATURE: &[u8] = b"\x30\x82\x01\x00signature\x00\xff";
const ENVELOPED: &[u8] = b"\x30\x82\x02\x00enveloped\x00\xff";

fn draft(body: &str) -> Draft {
    Draft {
        from: Some(Mailbox {
            name: Some("Owner".to_owned()),
            email: "owner@example.invalid".to_owned(),
        }),
        to: vec![Mailbox {
            name: None,
            email: "alice@example.invalid".to_owned(),
        }],
        subject: "S/MIME".to_owned(),
        body_markdown: body.to_owned(),
        ..Draft::default()
    }
}

#[test]
fn a_signed_message_gives_back_the_signed_bytes_and_the_der_signature() {
    let draft = draft("Hello Alice,\nthis is signed.\n");
    let signable = signable_body(&draft);
    let body = smime_signed_body(&signable, SIGNATURE, "sha-256");
    let message = compose_with_body(&draft, &body).unwrap().bytes;
    let text = String::from_utf8(message.clone()).unwrap();
    assert!(
        text.contains("protocol=\"application/pkcs7-signature\""),
        "{text}"
    );
    assert!(text.contains("micalg=\"sha-256\""), "{text}");
    assert!(text.contains("filename=\"smime.p7s\""), "{text}");

    let signed = security_structure(&message).signed.expect("signed");
    assert_eq!(signed.scheme, ProtectionScheme::Smime);
    assert_eq!(signed.signed, signable);
    assert_eq!(signed.signature, SIGNATURE);
    assert!(signed.covers_whole_message);
    // The signature is no attachment for the reader or the index.
    assert_eq!(display(&message).attachments.len(), 0);
    assert!(!index_fields(&message).has_attachments);
}

#[test]
fn the_x_pkcs7_and_p7s_forms_are_accepted() {
    let draft = draft("signed by another client");
    let signable = signable_body(&draft);
    let message = compose_with_body(&draft, &smime_signed_body(&signable, SIGNATURE, "sha-256"))
        .unwrap()
        .bytes;
    let text = String::from_utf8(message).unwrap();
    let x_form = text.replace(
        "application/pkcs7-signature",
        "application/x-pkcs7-signature",
    );
    let found = security_structure(x_form.as_bytes())
        .signed
        .expect("x-pkcs7");
    assert_eq!(found.signature, SIGNATURE);
    let octet_stream = text.replace(
        "Content-Type: application/pkcs7-signature",
        "Content-Type: application/octet-stream",
    );
    assert!(security_structure(octet_stream.as_bytes()).signed.is_some());
    let unrelated = text.replace("filename=\"smime.p7s\"", "filename=\"x.bin\"");
    let unrelated = unrelated.replace(
        "Content-Type: application/pkcs7-signature; name=\"smime.p7s\"",
        "Content-Type: application/octet-stream",
    );
    assert_eq!(security_structure(unrelated.as_bytes()).signed, None);
}

#[test]
fn an_enveloped_message_offers_its_der() {
    let draft = draft("secret");
    let message = compose_with_body(&draft, &smime_enveloped_body(ENVELOPED))
        .unwrap()
        .bytes;
    let text = String::from_utf8(message.clone()).unwrap();
    assert!(text.contains("smime-type=\"enveloped-data\""), "{text}");
    assert!(!text.contains("secret"));
    let structure = security_structure(&message);
    let wrapped = structure.wrapped.as_ref().expect("enveloped");
    assert_eq!(wrapped.kind, WrappedKind::SmimeEnveloped);
    assert_eq!(wrapped.data, ENVELOPED);
    assert!(structure.is_encrypted());
    assert_eq!(index_fields(&message).body_text, "");
}

fn single_part(content_type: &str, disposition: &str) -> String {
    format!(
        "From: alice@example.invalid\r\nMIME-Version: 1.0\r\nContent-Type: {content_type}\r\n\
         {disposition}Content-Transfer-Encoding: base64\r\n\r\nMIIBCg==\r\n"
    )
}

#[test]
fn recognizes_the_smime_types_clients_send() {
    let kind = |message: &str| {
        security_structure(message.as_bytes())
            .wrapped
            .map(|w| w.kind)
    };
    let cases = [
        (
            "application/x-pkcs7-mime; smime-type=enveloped-data; name=smime.p7m",
            "",
            Some(WrappedKind::SmimeEnveloped),
        ),
        (
            "application/pkcs7-mime; smime-type=authEnveloped-data",
            "",
            Some(WrappedKind::SmimeEnveloped),
        ),
        (
            "application/pkcs7-mime; smime-type=signed-data",
            "",
            Some(WrappedKind::SmimeSigned),
        ),
        (
            "application/pkcs7-mime; name=smime.p7m",
            "",
            Some(WrappedKind::SmimeUnknown),
        ),
        (
            "application/octet-stream",
            "Content-Disposition: attachment; filename=\"SMIME.P7M\"\r\n",
            Some(WrappedKind::SmimeUnknown),
        ),
        ("application/pkcs7-mime; smime-type=certs-only", "", None),
        ("application/octet-stream", "", None),
    ];
    for (content_type, disposition, expected) in cases {
        assert_eq!(
            kind(&single_part(content_type, disposition)),
            expected,
            "{content_type}"
        );
    }
}

/// An S/MIME blob inside other content is never unwrapped (EFAIL).
#[test]
fn an_enveloped_part_inside_other_content_is_not_offered() {
    let message = format!(
        "From: a@example.invalid\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n\
         --outer\r\nContent-Type: text/plain\r\n\r\nvisible\r\n\
         --outer\r\n{}\r\n--outer--\r\n",
        String::from_utf8(smime_enveloped_body(ENVELOPED)).unwrap()
    );
    let structure = security_structure(message.as_bytes());
    assert_eq!(structure.wrapped, None);
    assert!(structure.encrypted_elsewhere);
}
