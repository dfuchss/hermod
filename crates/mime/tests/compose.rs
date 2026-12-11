//! Building outgoing mail: headers, body structure, round-trips through the parser, and the
//! byte-exactness PGP/MIME signing (M3) relies on.

use hermod_mime::mail_builder::MessageBuilder;
use hermod_mime::mail_builder::headers::content_type::ContentType;
use hermod_mime::mail_builder::mime::MimePart;
use hermod_mime::{ComposeError, Draft, Mailbox, OutgoingAttachment, body_part, compose, parse};

fn mailbox(name: Option<&str>, email: &str) -> Mailbox {
    Mailbox {
        name: name.map(str::to_owned),
        email: email.to_owned(),
    }
}

fn draft() -> Draft {
    Draft {
        from: Some(mailbox(Some("Ada Lovelace"), "ada@example.org")),
        to: vec![mailbox(Some("Bob"), "bob@example.com")],
        subject: "Hello".to_owned(),
        body_markdown: "Hi Bob,\n\nsee *this*.\n".to_owned(),
        ..Draft::default()
    }
}

fn text(raw: &[u8]) -> &str {
    std::str::from_utf8(raw).expect("built mail is ASCII")
}

/// Every line ends in CRLF, every byte is 7-bit, and no line is longer than 78 characters.
fn assert_transport_safe(raw: &[u8]) {
    assert!(raw.is_ascii(), "8-bit bytes in {:?}", text(raw));
    for (index, byte) in raw.iter().enumerate() {
        if *byte == b'\n' {
            assert_eq!(raw.get(index.wrapping_sub(1)), Some(&b'\r'), "bare LF");
        }
        if *byte == b'\r' {
            assert_eq!(raw.get(index + 1), Some(&b'\n'), "bare CR");
        }
    }
    for line in text(raw).split("\r\n") {
        assert!(line.len() <= 78, "line too long: {line:?}");
    }
}

#[test]
fn plain_message_has_the_headers_and_the_markdown_source_as_body() {
    let message = compose(&draft()).unwrap();
    let raw = text(&message.bytes);
    assert!(
        raw.contains("From: \"Ada Lovelace\" <ada@example.org>\r\n"),
        "{raw}"
    );
    assert!(raw.contains("MIME-Version: 1.0\r\n"), "{raw}");
    assert!(raw.contains("Date: "), "{raw}");
    assert!(
        raw.contains(&format!(
            "User-Agent: Hermod/{}\r\n",
            env!("CARGO_PKG_VERSION")
        )),
        "{raw}"
    );
    assert!(!raw.contains("format=flowed"), "{raw}");
    assert!(message.message_id.ends_with("@example.org"));
    assert_eq!(message.envelope_from, "ada@example.org");
    assert_eq!(message.recipients, ["bob@example.com"]);
    assert_transport_safe(&message.bytes);

    let parsed = parse(&message.bytes).unwrap();
    assert_eq!(parsed.subject(), Some("Hello"));
    assert_eq!(parsed.message_id(), Some(message.message_id.as_str()));
    assert_eq!(
        parsed.content_type().map(|ct| (ct.ctype(), ct.subtype())),
        Some(("text", Some("plain")))
    );
    assert_eq!(
        parsed.body_text(0).as_deref(),
        Some("Hi Bob,\r\n\r\nsee *this*.\r\n")
    );
    assert!(
        !parsed
            .parts()
            .any(|part| part.is_content_type("text", "html"))
    );
}

#[test]
fn markdown_gets_an_html_alternative_after_the_plain_text() {
    let message = compose(&Draft {
        html_alternative: true,
        ..draft()
    })
    .unwrap();
    let parsed = parse(&message.bytes).unwrap();
    let content_type = parsed.content_type().unwrap();
    assert_eq!(content_type.subtype(), Some("alternative"));
    let children: Vec<_> = parsed.root_part().children().collect();
    assert_eq!(children.len(), 2);
    assert!(children[0].is_content_type("text", "plain"));
    assert!(children[0].text().unwrap().contains("see *this*."));
    assert!(children[1].is_content_type("text", "html"));
    let html = children[1].text().unwrap();
    assert!(html.contains("<em>this</em>"), "{html}");
    assert_transport_safe(&message.bytes);
}

#[test]
fn attachments_make_a_mixed_message() {
    let data: Vec<u8> = (0..=255).collect();
    let message = compose(&Draft {
        html_alternative: true,
        attachments: vec![OutgoingAttachment {
            filename: "bytes.bin".to_owned(),
            mime_type: "application/octet-stream".to_owned(),
            data: data.clone(),
        }],
        ..draft()
    })
    .unwrap();
    let parsed = parse(&message.bytes).unwrap();
    assert_eq!(parsed.content_type().unwrap().subtype(), Some("mixed"));
    assert_eq!(parsed.text_body().len(), 1);
    assert_eq!(parsed.html_body().len(), 1);
    let attachments: Vec<_> = parsed.attachments().collect();
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].attachment_name(), Some("bytes.bin"));
    assert_eq!(attachments[0].decoded().as_ref(), data.as_slice());
    assert_transport_safe(&message.bytes);
}

#[test]
fn sent_message_gives_back_its_draft() {
    let original = Draft {
        to: vec![mailbox(Some("Bob"), "bob@example.com")],
        cc: vec![mailbox(None, "carol@example.com")],
        bcc: vec![mailbox(None, "dave@example.net")],
        subject: "Grüße".to_owned(),
        body_markdown: "Hello *Bob*\n".to_owned(),
        html_alternative: true,
        attachments: vec![OutgoingAttachment {
            filename: "plan.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            data: vec![1, 2, 3, 0, 255],
        }],
        in_reply_to: Some("q@example.org".to_owned()),
        references: vec!["p@example.org".to_owned(), "q@example.org".to_owned()],
        ..draft()
    };
    let message = compose(&original).unwrap();

    let draft = hermod_mime::draft_of_sent(&message.bytes, &message.recipients);

    assert_eq!(draft, original);
}

#[test]
fn attachment_type_and_name_cannot_inject_headers() {
    let attachment = |mime_type: &str| OutgoingAttachment {
        filename: "evil\r\nBcc: eve@example.org.txt".to_owned(),
        mime_type: mime_type.to_owned(),
        data: b"x".to_vec(),
    };
    let message = compose(&Draft {
        attachments: vec![
            attachment("text/plain\r\nBcc: eve@example.org"),
            attachment("Image/PNG; name=x"),
        ],
        ..draft()
    })
    .unwrap();
    let text = String::from_utf8(message.bytes.clone()).unwrap();
    assert!(!text.contains("\r\nBcc:"), "{text}");
    let parsed = parse(&message.bytes).unwrap();
    let types: Vec<String> = parsed
        .attachments()
        .map(|part| {
            let content_type = part.content_type().unwrap();
            format!(
                "{}/{}",
                content_type.ctype(),
                content_type.subtype().unwrap_or("")
            )
        })
        .collect();
    assert_eq!(types, ["application/octet-stream", "image/png"]);
    assert_transport_safe(&message.bytes);
}

#[test]
fn non_ascii_subject_names_and_body_are_encoded_and_round_trip() {
    let body = format!("Grüße aus Köln 🌧\n{}\nend  \n", "x".repeat(200));
    let message = compose(&Draft {
        from: Some(mailbox(Some("Dominik Fuchß"), "dominik@example.org")),
        to: vec![mailbox(Some("Zoë"), "zoe@example.com")],
        subject: "Grüße – ein sehr langer Betreff, der gefaltet werden muss, weil er lang ist"
            .to_owned(),
        body_markdown: body.clone(),
        ..draft()
    })
    .unwrap();
    assert_transport_safe(&message.bytes);
    let raw = text(&message.bytes);
    assert!(raw.contains("Subject: =?utf-8?"), "{raw}");
    let parsed = parse(&message.bytes).unwrap();
    assert_eq!(
        parsed.subject(),
        Some("Grüße – ein sehr langer Betreff, der gefaltet werden muss, weil er lang ist")
    );
    let from = parsed.from().unwrap().first().unwrap();
    assert_eq!(from.name(), Some("Dominik Fuchß"));
    assert_eq!(parsed.to().unwrap().first().unwrap().name(), Some("Zoë"));
    assert_eq!(
        parsed.body_text(0).unwrap().replace("\r\n", "\n"),
        body,
        "trailing spaces, long lines and non-ASCII survive"
    );
}

#[test]
fn reply_headers_are_written() {
    let message = compose(&Draft {
        in_reply_to: Some("parent@example.com".to_owned()),
        references: vec![
            "root@example.com".to_owned(),
            "parent@example.com".to_owned(),
        ],
        ..draft()
    })
    .unwrap();
    let raw = text(&message.bytes);
    assert!(
        raw.contains("In-Reply-To: <parent@example.com>\r\n"),
        "{raw}"
    );
    let parsed = parse(&message.bytes).unwrap();
    let references: Vec<&str> = parsed.references().unwrap().iter().collect();
    assert_eq!(references, ["root@example.com", "parent@example.com"]);
}

#[test]
fn bcc_is_only_in_the_envelope() {
    let message = compose(&Draft {
        cc: vec![
            mailbox(None, "carol@example.com"),
            mailbox(None, "BOB@example.com"),
        ],
        bcc: vec![mailbox(Some("Secret"), "dave@example.net")],
        ..draft()
    })
    .unwrap();
    let raw = text(&message.bytes);
    assert!(!raw.contains("dave@example.net"), "{raw}");
    // A header only: the random Message-ID may contain the letters.
    assert!(!raw.to_ascii_lowercase().contains("\nbcc:"), "{raw}");
    assert!(
        raw.contains("Cc: <carol@example.com>, <BOB@example.com>\r\n"),
        "{raw}"
    );
    assert_eq!(
        message.recipients,
        ["bob@example.com", "carol@example.com", "dave@example.net"]
    );
}

#[test]
fn line_breaks_in_the_subject_cannot_inject_headers() {
    let message = compose(&Draft {
        subject: "Hi\r\nBcc: eve@example.com\nX-Evil: 1".to_owned(),
        ..draft()
    })
    .unwrap();
    let parsed = parse(&message.bytes).unwrap();
    assert!(parsed.bcc().is_none());
    assert!(!parsed.headers().contains("X-Evil"));
    assert_transport_safe(&message.bytes);
}

#[test]
fn missing_sender_or_recipients_is_an_error() {
    assert_eq!(
        compose(&Draft {
            from: None,
            ..draft()
        }),
        Err(ComposeError::MissingSender)
    );
    assert_eq!(
        compose(&Draft {
            from: Some(mailbox(None, "nodomain")),
            ..draft()
        }),
        Err(ComposeError::InvalidSender("nodomain".to_owned()))
    );
    assert_eq!(
        compose(&Draft {
            to: Vec::new(),
            ..draft()
        }),
        Err(ComposeError::NoRecipients)
    );
}

fn write(part: MimePart<'_>) -> Vec<u8> {
    let mut bytes = Vec::new();
    part.write_part(&mut bytes);
    bytes
}

/// The M3 question: can the part to be signed be written as bytes, signed, and placed unchanged
/// into a multipart/signed? Yes: `body_part` fixes its boundaries when built, so writing it twice
/// gives the same bytes; those bytes are already CRLF-canonical and 7-bit (QP or base64 for
/// non-ASCII, long lines and trailing whitespace); and `MimePart::raw` with no headers writes
/// them verbatim inside a multipart we build with `mail-builder`.
#[test]
fn signed_part_bytes_are_stable_and_embed_unchanged() {
    let signed_draft = Draft {
        html_alternative: true,
        body_markdown: format!("Grüße,  \n{}\n.\nFrom here\n", "long ".repeat(40)),
        attachments: vec![OutgoingAttachment {
            filename: "notes.txt".to_owned(),
            mime_type: "text/plain".to_owned(),
            data: b"no newline at the end ".to_vec(),
        }],
        ..draft()
    };
    let part = body_part(&signed_draft);
    let signed_bytes = write(part.clone());
    assert_eq!(write(part.clone()), signed_bytes, "same part, same bytes");
    assert_transport_safe(&signed_bytes);

    let signature = "-----BEGIN PGP SIGNATURE-----\r\n\r\nAAAA\r\n-----END PGP SIGNATURE-----\r\n";
    let signed = MimePart::new(
        ContentType::new("multipart/signed")
            .attribute("protocol", "application/pgp-signature")
            .attribute("micalg", "pgp-sha256")
            .attribute("boundary", "signed-boundary"),
        vec![
            MimePart::raw(signed_bytes.as_slice()),
            MimePart::new("application/pgp-signature", signature),
        ],
    );
    let mut message = Vec::new();
    MessageBuilder::new()
        .from("ada@example.org")
        .to("bob@example.com")
        .subject("signed")
        .body(signed)
        .serialize(&mut message);
    assert_transport_safe(&message);

    let parsed = parse(&message).unwrap();
    let first_child = parsed
        .root_part()
        .children()
        .next()
        .expect("multipart/signed has a first part");
    assert_eq!(text(first_child.raw()), text(&signed_bytes));
}

/// Text attachments with NUL or a bare CR are base64 (mail-builder would send them as 7bit,
/// which RFC 5322 forbids and relays rewrite), also inside the signed body, byte-exact.
#[test]
fn text_attachments_with_control_characters_are_base64() {
    for data in [b"a\0b\n".to_vec(), b"old\rmac\r".to_vec()] {
        let draft = Draft {
            attachments: vec![OutgoingAttachment {
                filename: "notes.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                data: data.clone(),
            }],
            ..draft()
        };
        let message = compose(&draft).unwrap();
        assert_transport_safe(&message.bytes);
        let parsed = parse(&message.bytes).unwrap();
        let attachments: Vec<_> = parsed.attachments().collect();
        assert_eq!(attachments[0].decoded().as_ref(), data.as_slice());
        let part = body_part(&draft);
        let signed = write(part.clone());
        assert_transport_safe(&signed);
        assert!(text(&signed).contains("Content-Transfer-Encoding: base64"));
        assert_eq!(write(part), signed, "the signed bytes are stable");
        assert_transport_safe(&hermod_mime::signable_body(&draft));
    }
}

#[test]
fn plain_text_attachments_stay_unencoded() {
    let draft = Draft {
        attachments: vec![OutgoingAttachment {
            filename: "notes.txt".to_owned(),
            mime_type: "text/plain".to_owned(),
            data: b"line one\r\nline two\n".to_vec(),
        }],
        ..draft()
    };
    let signed = write(body_part(&draft));
    assert!(!text(&signed).contains("base64"), "{}", text(&signed));
}

/// A draft is kept even without recipients, with its Bcc and the Message-ID it keeps across
/// saves, and reads back as the same draft.
#[test]
fn drafts_need_no_recipients_and_read_back() {
    let unfinished = Draft {
        to: Vec::new(),
        ..draft()
    };
    let raw = hermod_mime::compose_draft(&unfinished, "d1@example.org").unwrap();
    assert_transport_safe(&raw);
    assert!(
        text(&raw).contains("Message-ID: <d1@example.org>"),
        "{}",
        text(&raw)
    );
    assert_eq!(hermod_mime::draft_of_sent(&raw, &[]), unfinished);

    let with_bcc = Draft {
        bcc: vec![mailbox(None, "carol@example.org")],
        ..draft()
    };
    let raw = hermod_mime::compose_draft(&with_bcc, "d1@example.org").unwrap();
    assert!(
        text(&raw).contains("Bcc: <carol@example.org>")
            || text(&raw).contains("Bcc: carol@example.org"),
        "{}",
        text(&raw)
    );
    assert!(matches!(
        hermod_mime::compose_draft(
            &Draft {
                from: None,
                ..draft()
            },
            "x@y"
        ),
        Err(ComposeError::MissingSender)
    ));
}

/// A saved draft keeps every field, Bcc with names too, without the envelope's help.
#[test]
fn a_saved_draft_reads_back_with_every_field() {
    let full = Draft {
        to: vec![mailbox(Some("Bob"), "bob@example.com")],
        cc: vec![mailbox(None, "carol@example.com")],
        bcc: vec![mailbox(Some("Dave D."), "dave@example.net")],
        subject: "Grüße".to_owned(),
        body_markdown: "Hello *Bob*\n".to_owned(),
        html_alternative: true,
        attachments: vec![OutgoingAttachment {
            filename: "plan.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            data: vec![1, 2, 3, 0, 255],
        }],
        in_reply_to: Some("q@example.org".to_owned()),
        references: vec!["p@example.org".to_owned(), "q@example.org".to_owned()],
        ..draft()
    };
    let raw = hermod_mime::compose_draft(&full, "d2@example.org").unwrap();

    assert_eq!(
        hermod_mime::draft_of_sent(&raw, &["dave@example.net".to_owned()]),
        full
    );
}

/// The header of a sealed draft names only the sender: recipients and subject stay inside.
#[test]
fn a_sealed_draft_shows_nothing_but_its_sender() {
    let raw = hermod_mime::compose_sealed_draft(
        &mailbox(Some("Ada Lovelace"), "ada@example.org"),
        "d3@example.org",
        b"Content-Type: text/plain\r\n\r\nciphertext\r\n",
    );
    let message = text(&raw);
    assert!(
        message.contains("Message-ID: <d3@example.org>"),
        "{message}"
    );
    assert!(message.contains("Subject: [...]"), "{message}");
    assert!(message.contains("ada@example.org"), "{message}");
    for hidden in ["To:", "Cc:", "Bcc:", "In-Reply-To:", "References:"] {
        assert!(!message.contains(hidden), "{hidden} in {message}");
    }
    assert!(message.ends_with("ciphertext\r\n"), "{message}");
}

/// Thread ids come from someone else's message or a stored draft: one with a line break (or
/// otherwise malformed) is left out instead of starting a header of its own.
#[test]
fn malformed_thread_ids_cannot_inject_headers() {
    let message = compose(&Draft {
        in_reply_to: Some("q@example.org\rBcc: eve@example.org".to_owned()),
        references: vec![
            "p@example.org".to_owned(),
            "x@example.org\r\nBcc: eve@example.org".to_owned(),
            "no id".to_owned(),
        ],
        ..draft()
    })
    .unwrap();
    let text = String::from_utf8(message.bytes.clone()).unwrap();
    assert!(!text.contains("Bcc:"), "{text}");
    assert!(!text.contains("In-Reply-To:"), "{text}");
    assert!(text.contains("References: <p@example.org>\r\n"), "{text}");
}
