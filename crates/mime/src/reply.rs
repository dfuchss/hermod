//! Drafts prefilled from a received message: reply, reply to all and forward, plus the address
//! lists the compose form shows and reads back.

use crate::compose::{Draft, Mailbox, OutgoingAttachment};
use crate::{body, encrypted, parse};
use mail_parser::{AddressList, Message, PartKind};

/// How a draft refers to the message it is based on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    /// To the sender (or `Reply-To`).
    Reply,
    /// To the sender and every recipient except the user.
    ReplyAll,
    /// The message text below a header block, to new recipients.
    Forward,
}

/// The draft answering `raw` (or forwarding it). Replies quote the body with `> ` and set
/// `In-Reply-To` and `References`; the user's own addresses (`own_addresses`) are left out of
/// the recipients. Encrypted bodies are not quoted. Garbage in gives an empty draft out.
pub fn reply_draft(raw: &[u8], kind: ReplyKind, own_addresses: &[String]) -> Draft {
    let Some(message) = parse(raw) else {
        return Draft::default();
    };
    let encrypted = encrypted::is_encrypted(&message);
    let original_text = if encrypted {
        String::new()
    } else {
        body::plain_text(&message)
    };
    let subject = message.subject().unwrap_or_default().trim();
    if kind == ReplyKind::Forward {
        // The parts of encrypted mail are ciphertext: see [`forward_decrypted`].
        let attachments = if encrypted {
            Vec::new()
        } else {
            crate::attachments::outgoing(&message)
        };
        return Draft {
            subject: reply_subject(kind, subject),
            body_markdown: forwarded_body(&message, &original_text),
            attachments,
            ..Draft::default()
        };
    }
    let mut to = mailboxes(message.reply_to().or_else(|| message.from()));
    let mut cc = Vec::new();
    if kind == ReplyKind::ReplyAll {
        to.extend(mailboxes(message.to()));
        cc = mailboxes(message.cc());
    }
    let to = distinct_recipients(to, own_addresses, &[]);
    let cc = distinct_recipients(cc, own_addresses, &to);
    // The sender wrote these: only well-formed ids go into the answer's headers.
    let message_id = message
        .message_id()
        .filter(|id| is_message_id(id))
        .map(str::to_owned);
    let mut references: Vec<String> = message.references().map_or_else(Vec::new, |ids| {
        ids.iter()
            .map(ToString::to_string)
            .filter(|id| is_message_id(id))
            .collect()
    });
    references.extend(message_id.clone());
    Draft {
        to,
        cc,
        subject: reply_subject(kind, subject),
        body_markdown: quoted_body(&message, &original_text),
        in_reply_to: message_id,
        references,
        ..Draft::default()
    }
}

/// The longest message id taken over into `In-Reply-To` or `References`.
const MAX_MESSAGE_ID: usize = 250;

/// Whether `id` (without angle brackets) is a message id fit for the headers of a reply:
/// `left@right`, both sides non-empty, of visible ASCII without `<`, `>` or a second `@`,
/// at most [`MAX_MESSAGE_ID`] long. Control characters (a bare CR), whitespace and anything
/// else malformed would otherwise travel from someone else's message into ours.
pub(crate) fn is_message_id(id: &str) -> bool {
    let Some((left, right)) = id.split_once('@') else {
        return false;
    };
    id.len() <= MAX_MESSAGE_ID
        && !left.is_empty()
        && !right.is_empty()
        && !right.contains('@')
        && id
            .chars()
            .all(|character| character.is_ascii_graphic() && !matches!(character, '<' | '>'))
}

/// The forward of the encrypted message `raw` whose decrypted content is `content`: the header
/// block of `raw` above the text of `content`, with the attachments of `content`. It holds
/// plaintext of encrypted mail, so it must go out encrypted unless the user decides otherwise
/// (see [`crate::is_encrypted`]). Garbage in gives an empty draft out.
pub fn forward_decrypted(raw: &[u8], content: &[u8]) -> Draft {
    let (Some(message), Some(inner)) = (parse(raw), parse(content)) else {
        return Draft::default();
    };
    let subject = message.subject().unwrap_or_default().trim();
    Draft {
        subject: reply_subject(ReplyKind::Forward, subject),
        body_markdown: forwarded_body(&message, &body::plain_text(&inner)),
        attachments: crate::attachments::outgoing(&inner),
        ..Draft::default()
    }
}

/// The draft a composed outgoing message was built from, to edit it again (e.g. after the SMTP
/// server refused it) or a saved draft: recipients (Bcc from a `Bcc` header and the envelope
/// `recipients` not in To or Cc),
/// subject, the Markdown source (the `text/plain` part), the HTML choice, attachments, the
/// thread headers and the sender (so the identity it is from is kept). Garbage in gives an
/// empty draft out.
pub fn draft_of_sent(raw: &[u8], recipients: &[String]) -> Draft {
    let Some(message) = parse(raw) else {
        return Draft::default();
    };
    let to = mailboxes(message.to());
    let cc = mailboxes(message.cc());
    // A saved draft writes its Bcc header; a sent copy has only the envelope's recipients.
    let mut bcc = mailboxes(message.bcc());
    for recipient in recipients {
        let listed = to
            .iter()
            .chain(&cc)
            .chain(&bcc)
            .any(|listed| listed.email.eq_ignore_ascii_case(recipient));
        if !listed {
            bcc.push(Mailbox {
                name: None,
                email: recipient.clone(),
            });
        }
    }
    let body_markdown = message
        .text_body()
        .next()
        .and_then(|part| part.text().map(|text| text.replace("\r\n", "\n")))
        .unwrap_or_default();
    let attachments = message
        .attachments()
        // The signature of signed mail is made again when it is sent.
        .filter(|part| !crate::is_signature(&crate::attachment_info(*part).mime_type))
        .map(|part| {
            let data = part.decoded().to_vec();
            let filename = part.attachment_name().unwrap_or("attachment").to_owned();
            OutgoingAttachment {
                filename,
                mime_type: crate::attachment_info(part).mime_type,
                data,
            }
        })
        .collect();
    Draft {
        from: mailboxes(message.from()).into_iter().next(),
        to,
        cc,
        bcc,
        subject: message.subject().unwrap_or_default().to_owned(),
        body_markdown,
        html_alternative: message
            .html_body()
            .any(|part| matches!(part.kind(), PartKind::Html)),
        attachments,
        in_reply_to: message
            .in_reply_to()
            .and_then(|ids| ids.iter().next().map(ToString::to_string)),
        references: message.references().map_or_else(Vec::new, |ids| {
            ids.iter().map(ToString::to_string).collect()
        }),
    }
}

/// `Name <address>` entries, comma-separated, as the compose form shows them.
pub fn format_mailboxes(mailboxes: &[Mailbox]) -> String {
    mailboxes
        .iter()
        .map(|mailbox| match mailbox.name.as_deref() {
            Some(name) if name.contains([',', '"', '<']) => {
                format!("\"{}\" <{}>", name.replace(['"', '\\'], ""), mailbox.email)
            }
            Some(name) => format!("{name} <{}>", mailbox.email),
            None => mailbox.email.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Reads an address list as typed into the compose form (`Ann <ann@x.org>, bob@y.org`), with
/// the RFC 5322 parser of `mail-parser`. Entries without an address are dropped.
pub fn parse_mailboxes(text: &str) -> Vec<Mailbox> {
    let single_line = text.replace(['\r', '\n'], " ");
    let header = format!("To: {single_line}\r\n\r\n");
    parse(header.as_bytes()).map_or_else(Vec::new, |message| mailboxes(message.to()))
}

fn mailboxes(list: Option<AddressList<'_>>) -> Vec<Mailbox> {
    let Some(list) = list else {
        return Vec::new();
    };
    list.mailboxes()
        .filter_map(|mailbox| {
            let email = mailbox.address()?.trim();
            (!email.is_empty()).then(|| Mailbox {
                name: mailbox
                    .name()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
                email: email.to_owned(),
            })
        })
        .collect()
}

/// `candidates` without the user's own addresses, the ones in `already_listed` and duplicates.
fn distinct_recipients(
    candidates: Vec<Mailbox>,
    own_addresses: &[String],
    already_listed: &[Mailbox],
) -> Vec<Mailbox> {
    let mut kept: Vec<Mailbox> = Vec::new();
    for candidate in candidates {
        let same = |email: &str| email.eq_ignore_ascii_case(&candidate.email);
        let skip = own_addresses.iter().any(|own| same(own))
            || already_listed.iter().any(|listed| same(&listed.email))
            || kept.iter().any(|listed| same(&listed.email));
        if !skip {
            kept.push(candidate);
        }
    }
    kept
}

/// `Re: subject`, unless the subject already starts with that prefix.
/// The subject of a `kind` answer to a message with the subject `subject` (`Re:` or `Fwd:`,
/// not doubled).
pub fn reply_subject(kind: ReplyKind, subject: &str) -> String {
    let prefix = match kind {
        ReplyKind::Forward => "Fwd",
        ReplyKind::Reply | ReplyKind::ReplyAll => "Re",
    };
    prefixed(prefix, subject.trim())
}

fn prefixed(prefix: &str, subject: &str) -> String {
    let marker = format!("{prefix}:");
    let already = subject
        .get(..marker.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(&marker));
    if already {
        subject.to_owned()
    } else {
        format!("{marker} {subject}")
    }
}

/// The quoted original of a reply, as Markdown that shows the sender's text as it is
/// ([`literal_markdown`](crate::compose::literal_markdown)).
fn quoted_body(message: &Message<'_>, original_text: &str) -> String {
    let sender = crate::address::format_list(message.from()).unwrap_or_else(|| "someone".into());
    let sender = crate::compose::literal_markdown(&sender);
    let attribution = match message.date() {
        Some(date) => format!("On {}, {sender} wrote:", date.to_rfc822()),
        None => format!("{sender} wrote:"),
    };
    let quoted: Vec<String> = crate::compose::literal_markdown(original_text)
        .lines()
        .map(|line| {
            if line.is_empty() {
                ">".to_owned()
            } else {
                format!("> {line}")
            }
        })
        .collect();
    format!("\n\n{attribution}\n{}\n", quoted.join("\n"))
}

/// The forwarded original, as Markdown that shows its headers and text as they are
/// ([`literal_markdown`](crate::compose::literal_markdown)).
fn forwarded_body(message: &Message<'_>, original_text: &str) -> String {
    let header_lines = [
        ("From", crate::address::format_list(message.from())),
        ("Date", message.date().map(|date| date.to_rfc822())),
        ("Subject", message.subject().map(str::to_owned)),
        ("To", crate::address::format_list(message.to())),
        ("Cc", crate::address::format_list(message.cc())),
    ];
    let headers: Vec<String> = header_lines
        .into_iter()
        .filter_map(|(name, value)| {
            value.map(|value| format!("{name}: {}", crate::compose::literal_markdown(&value)))
        })
        .collect();
    let original_text = crate::compose::literal_markdown(original_text);
    let text: Vec<&str> = original_text.lines().collect();
    format!(
        "\n\n---------- Forwarded message ----------\n{}\n\n{}\n",
        headers.join("\n"),
        text.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: &[u8] = b"From: Alice <alice@example.org>\r\n\
        To: me@example.org, Bob <bob@example.org>\r\n\
        Cc: carol@example.org, me@example.org\r\n\
        Subject: Plans\r\n\
        Date: Tue, 1 Dec 2026 10:00:00 +0100\r\n\
        Message-ID: <plans@example.org>\r\n\
        References: <start@example.org>\r\n\r\n\
        First line\r\n\r\nSecond line\r\n";

    fn own() -> Vec<String> {
        vec!["ME@example.org".to_owned()]
    }

    fn emails(mailboxes: &[Mailbox]) -> Vec<&str> {
        mailboxes
            .iter()
            .map(|mailbox| mailbox.email.as_str())
            .collect()
    }

    #[test]
    fn malformed_message_ids_stay_out_of_the_reply() {
        let original = b"From: Alice <alice@example.org>\r\n\
            Subject: Plans\r\n\
            Message-ID: <plans\r@example.org>\r\n\
            References: <start@example.org> <bad id@example.org> <no-at-sign>\r\n\r\n\
            Hi\r\n";
        let draft = reply_draft(original, ReplyKind::Reply, &own());
        assert_eq!(draft.in_reply_to, None);
        assert_eq!(draft.references, ["start@example.org"]);
        for valid in ["a@b", "plans.1+x@example.org", "$!%@[127.0.0.1]"] {
            assert!(is_message_id(valid), "{valid}");
        }
        let long = format!("{}@example.org", "a".repeat(MAX_MESSAGE_ID));
        for invalid in [
            "",
            "plans",
            "@example.org",
            "plans@",
            "a@b@c",
            "a\r@b",
            "a\n@b",
            "a b@c",
            "a\t@b",
            "a>@b",
            "<a@b",
            "ä@example.org",
            long.as_str(),
        ] {
            assert!(!is_message_id(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn reply_quotes_and_threads() {
        let draft = reply_draft(ORIGINAL, ReplyKind::Reply, &own());
        assert_eq!(emails(&draft.to), ["alice@example.org"]);
        assert_eq!(draft.cc, []);
        assert_eq!(draft.subject, "Re: Plans");
        assert_eq!(draft.in_reply_to.as_deref(), Some("plans@example.org"));
        assert_eq!(draft.references, ["start@example.org", "plans@example.org"]);
        assert!(
            draft
                .body_markdown
                .contains("Alice <alice@example.org> wrote:\n> First line\n>\n> Second line"),
            "{}",
            draft.body_markdown
        );
    }

    #[test]
    fn reply_all_leaves_out_own_address_and_duplicates() {
        let draft = reply_draft(ORIGINAL, ReplyKind::ReplyAll, &own());
        assert_eq!(emails(&draft.to), ["alice@example.org", "bob@example.org"]);
        assert_eq!(emails(&draft.cc), ["carol@example.org"]);
    }

    #[test]
    fn reply_to_header_wins_over_from() {
        let raw = [b"Reply-To: list@example.org\r\n".as_slice(), ORIGINAL].concat();
        let draft = reply_draft(&raw, ReplyKind::Reply, &own());
        assert_eq!(emails(&draft.to), ["list@example.org"]);
    }

    #[test]
    fn forward_has_header_block_and_no_threading() {
        let draft = reply_draft(ORIGINAL, ReplyKind::Forward, &own());
        assert_eq!(draft.to, []);
        assert_eq!(draft.subject, "Fwd: Plans");
        assert_eq!(draft.in_reply_to, None);
        assert!(draft.body_markdown.contains("Subject: Plans\n"));
        assert!(draft.body_markdown.contains("\nFirst line\n"));
    }

    /// A sender's text that is Markdown stays text in a reply or forward: no link of theirs
    /// goes out as a live link in the user's mail.
    #[test]
    fn quoted_and_forwarded_markdown_stays_text() {
        let raw = b"From: \"[Bank](https://evil.example)\" <a@example.org>\r\n\
            Subject: *Urgent* [bank](https://evil.example)\r\n\r\n\
            Log in at [https://bank.example](https://evil.example)\r\n";
        let reply = reply_draft(raw, ReplyKind::Reply, &own()).body_markdown;
        assert!(
            reply.contains("> Log in at \\[https://bank.example](https://evil.example)"),
            "{reply}"
        );
        assert!(reply.contains("\\[Bank](https://evil.example)"), "{reply}");
        let forward = reply_draft(raw, ReplyKind::Forward, &own()).body_markdown;
        assert!(
            forward.contains("Subject: \\*Urgent\\* \\[bank](https://evil.example)\n"),
            "{forward}"
        );
        assert!(
            forward.contains("\nLog in at \\[https://bank.example](https://evil.example)\n"),
            "{forward}"
        );
        assert!(
            !forward.contains(" [B") && !reply.contains(" [B"),
            "{forward}"
        );
    }

    const WITH_FILES: &[u8] = b"From: Alice <alice@example.org>\r\n\
        Subject: Plans\r\n\
        Content-Type: multipart/mixed; boundary=b\r\n\r\n\
        --b\r\nContent-Type: text/plain\r\n\r\nSee attached\r\n\
        --b\r\nContent-Type: application/pdf\r\n\
        Content-Disposition: attachment; filename=plan.pdf\r\n\
        Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQ=\r\n\
        --b\r\nContent-Type: image/png\r\n\
        Content-Disposition: attachment; filename=photo.png\r\n\r\nPNG\r\n\
        --b--\r\n";

    #[test]
    fn forward_keeps_the_attachments() {
        let draft = reply_draft(WITH_FILES, ReplyKind::Forward, &own());
        let files: Vec<(&str, &str, &[u8])> = draft
            .attachments
            .iter()
            .map(|file| {
                (
                    file.filename.as_str(),
                    file.mime_type.as_str(),
                    file.data.as_slice(),
                )
            })
            .collect();
        assert_eq!(
            files,
            [
                ("plan.pdf", "application/pdf", b"%PDF-1.4".as_slice()),
                ("photo.png", "image/png", b"PNG".as_slice()),
            ]
        );
        assert!(draft.body_markdown.contains("See attached"));
        // A reply does not send the files back.
        assert_eq!(
            reply_draft(WITH_FILES, ReplyKind::Reply, &own()).attachments,
            []
        );
    }

    #[test]
    fn a_forward_of_encrypted_mail_takes_the_decrypted_content() {
        let encrypted = b"From: Alice <alice@example.org>\r\n\
            Subject: Secret\r\n\
            Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=e\r\n\r\n\
            --e\r\nContent-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n\
            --e\r\nContent-Type: application/octet-stream\r\n\r\n\
            -----BEGIN PGP MESSAGE-----\r\nxyz\r\n-----END PGP MESSAGE-----\r\n--e--\r\n";
        let plain = reply_draft(encrypted, ReplyKind::Forward, &own());
        assert_eq!(plain.attachments, []);
        assert!(!plain.body_markdown.contains("BEGIN PGP"));
        assert!(crate::is_encrypted(encrypted));
        assert!(!crate::is_encrypted(WITH_FILES));

        let decrypted = forward_decrypted(encrypted, WITH_FILES);
        assert_eq!(decrypted.subject, "Fwd: Secret");
        assert!(
            decrypted
                .body_markdown
                .contains("From: Alice <alice@example.org>")
        );
        assert!(decrypted.body_markdown.contains("See attached"));
        assert_eq!(decrypted.attachments.len(), 2);
    }

    #[test]
    fn prefix_is_not_repeated() {
        assert_eq!(prefixed("Re", "RE: Plans"), "RE: Plans");
        assert_eq!(prefixed("Re", "Ready"), "Re: Ready");
        assert_eq!(prefixed("Fwd", ""), "Fwd: ");
    }

    #[test]
    fn address_lists_round_trip() {
        let parsed =
            parse_mailboxes("Ann Lee <ann@example.org>, bob@example.org,\n\"Doe, Jo\" <jo@x.org>");
        assert_eq!(
            emails(&parsed),
            ["ann@example.org", "bob@example.org", "jo@x.org"]
        );
        assert_eq!(parsed[0].name.as_deref(), Some("Ann Lee"));
        assert_eq!(
            format_mailboxes(&parsed),
            "Ann Lee <ann@example.org>, bob@example.org, \"Doe, Jo\" <jo@x.org>"
        );
        assert_eq!(parse_mailboxes("  "), []);
    }

    #[test]
    fn garbage_gives_an_empty_draft() {
        assert_eq!(reply_draft(b"", ReplyKind::Reply, &own()), Draft::default());
    }
}
