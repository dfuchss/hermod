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
    let original_text = if encrypted::is_encrypted(&message) {
        String::new()
    } else {
        body::plain_text(&message)
    };
    let subject = message.subject().unwrap_or_default().trim();
    if kind == ReplyKind::Forward {
        return Draft {
            subject: reply_subject(kind, subject),
            body_markdown: forwarded_body(&message, &original_text),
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
    let message_id = message.message_id().map(str::to_owned);
    let mut references: Vec<String> = message.references().map_or_else(Vec::new, |ids| {
        ids.iter().map(ToString::to_string).collect()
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

/// The draft a composed outgoing message was built from, to edit it again (e.g. after the SMTP
/// server refused it): recipients (Bcc from the envelope `recipients` not in To or Cc),
/// subject, the Markdown source (the `text/plain` part), the HTML choice, attachments and the
/// thread headers. Garbage in gives an empty draft out.
pub fn draft_of_sent(raw: &[u8], recipients: &[String]) -> Draft {
    let Some(message) = parse(raw) else {
        return Draft::default();
    };
    let to = mailboxes(message.to());
    let cc = mailboxes(message.cc());
    let bcc = recipients
        .iter()
        .filter(|recipient| {
            !to.iter()
                .chain(&cc)
                .any(|listed| listed.email.eq_ignore_ascii_case(recipient))
        })
        .map(|recipient| Mailbox {
            name: None,
            email: recipient.clone(),
        })
        .collect();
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
        from: None,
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

fn quoted_body(message: &Message<'_>, original_text: &str) -> String {
    let sender = crate::address::format_list(message.from()).unwrap_or_else(|| "someone".into());
    let attribution = match message.date() {
        Some(date) => format!("On {}, {sender} wrote:", date.to_rfc822()),
        None => format!("{sender} wrote:"),
    };
    let quoted: Vec<String> = original_text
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
        .filter_map(|(name, value)| value.map(|value| format!("{name}: {value}")))
        .collect();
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
