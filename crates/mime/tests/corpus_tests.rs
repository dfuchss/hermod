use hermod_mime::{display, envelope_of, index_fields};

fn corpus(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/corpus/{name}.eml",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("corpus file")
}

#[test]
fn plain_message_fields() {
    let fields = index_fields(&corpus("plain"));
    let envelope = fields.envelope;
    assert_eq!(envelope.subject.as_deref(), Some("Hello plain"));
    assert_eq!(
        envelope.from.as_deref(),
        Some("Alice Example <alice@example.com>")
    );
    assert_eq!(
        envelope.to.as_deref(),
        Some("Bob <bob@example.com>, carol@example.com")
    );
    assert_eq!(
        envelope.cc.as_deref(),
        Some("\"Doe, John\" <john@example.com>")
    );
    assert_eq!(envelope.date, Some(1_709_629_200));
    assert_eq!(envelope.message_id.as_deref(), Some("plain-1@example.com"));
    assert_eq!(envelope.in_reply_to.as_deref(), Some("parent@example.com"));
    assert_eq!(
        envelope.references.as_deref(),
        Some("root@example.com parent@example.com")
    );
    assert_eq!(fields.body_text.trim(), "Hello Bob,\r\nsee you soon.");
    // The header alone gives the same envelope.
    assert_eq!(envelope_of(&corpus("plain")), envelope);
}

#[test]
fn alternative_prefers_text_plain() {
    let fields = index_fields(&corpus("alternative"));
    assert_eq!(fields.body_text.trim(), "Plain version");
    let shown = display(&corpus("alternative"));
    assert_eq!(shown.body_text.trim(), "Plain version");
    assert!(
        shown
            .sanitized_html
            .expect("html")
            .contains("<b>version</b>")
    );
}

#[test]
fn html_only_is_converted_to_text() {
    let fields = index_fields(&corpus("html_only"));
    assert!(fields.body_text.contains("Title"));
    assert!(fields.body_text.contains("link"));
    assert!(!fields.body_text.contains("<p>"));
}

#[test]
fn attachment_is_listed_and_not_indexed() {
    let raw = corpus("attachment");
    let fields = index_fields(&raw);
    assert_eq!(fields.body_text.trim(), "See attached.");
    assert!(fields.has_attachments);
    let shown = display(&raw);
    assert_eq!(shown.attachments.len(), 1);
    let attachment = &shown.attachments[0];
    assert_eq!(attachment.filename.as_deref(), Some("report.pdf"));
    assert_eq!(attachment.mime_type, "application/pdf");
    assert_eq!(attachment.size, "Hello world!".len());
}

#[test]
fn rfc2047_subjects_are_decoded() {
    for name in ["subject_utf8", "subject_latin1"] {
        let subject = index_fields(&corpus(name)).envelope.subject;
        let expected = if name == "subject_utf8" {
            "Über Grüße"
        } else {
            "Grüße aus Köln"
        };
        assert_eq!(subject.as_deref(), Some(expected), "{name}");
    }
    assert_eq!(
        index_fields(&corpus("subject_latin1")).body_text.trim(),
        "Grüße"
    );
}

#[test]
fn encrypted_mail_is_never_indexed() {
    for name in ["pgp_mime", "pgp_inline", "pgp_nested", "smime"] {
        let raw = corpus(name);
        let fields = index_fields(&raw);
        assert!(fields.body_text.is_empty(), "{name} body indexed");
        assert!(
            fields.envelope.subject.is_some() || name == "smime",
            "{name}"
        );
        let shown = display(&raw);
        assert!(shown.encrypted, "{name}");
        assert!(shown.sanitized_html.is_none(), "{name}");
    }
}

#[test]
fn unencrypted_mail_is_not_flagged() {
    for name in ["plain", "alternative", "html_only", "attachment"] {
        assert!(!display(&corpus(name)).encrypted, "{name}");
    }
}

#[test]
fn broken_message_does_not_panic() {
    let raw = corpus("broken");
    let _ = index_fields(&raw);
    let _ = display(&raw);
    assert_eq!(index_fields(b""), hermod_mime::IndexFields::default());
}

#[test]
fn sanitizer_removes_active_and_remote_content() {
    let html = concat!(
        "<html><head><style>body{background:url(https://evil.example/s.png)}</style></head>",
        "<body onload=\"steal()\"><script>alert(1)</script>",
        "<p onclick=\"x()\" style=\"background:url(https://evil.example/b.png)\">Hi</p>",
        "<img src=\"https://tracker.example/p.gif\">",
        "<a href=\"https://example.com/x\">link text</a></body></html>",
    );
    let raw = format!("Subject: x\r\nContent-Type: text/html\r\n\r\n{html}");
    let cleaned = display(raw.as_bytes()).sanitized_html.expect("html");
    for forbidden in [
        "script",
        "alert",
        "onload",
        "onclick",
        "url(",
        "src=",
        "evil.example",
        "tracker.example",
        "<style",
    ] {
        assert!(!cleaned.contains(forbidden), "{forbidden} in {cleaned}");
    }
    assert!(cleaned.contains("Hi"));
    // The link stays for the app to route through its confirmation; the remote image loses its
    // address.
    assert!(cleaned.contains("<a href=\"https://example.com/x\""));
    assert!(cleaned.contains("link text"));
}

/// The list's paperclip: real attachments only, not signatures or the parts of encrypted mail.
#[test]
fn only_real_attachments_count_for_the_list() {
    for name in [
        "plain",
        "alternative",
        "html_only",
        "pgp_mime",
        "pgp_nested",
        "smime",
    ] {
        assert!(!index_fields(&corpus(name)).has_attachments, "{name}");
    }
    assert!(index_fields(&corpus("attachment")).has_attachments);
    let signed = "From: a@example.org\r\nContent-Type: multipart/signed; \
                  protocol=\"application/pgp-signature\"; boundary=b\r\n\r\n\
                  --b\r\nContent-Type: text/plain\r\n\r\nHello\r\n\
                  --b\r\nContent-Type: application/pgp-signature; name=signature.asc\r\n\
                  Content-Disposition: attachment; filename=signature.asc\r\n\r\n\
                  -----BEGIN PGP SIGNATURE-----\r\n\r\n--b--\r\n";
    assert!(!index_fields(signed.as_bytes()).has_attachments);
}
