//! The seeded messages, written as raw RFC 5322 text (CRLF line ends), as other mail clients
//! would send them. Every person and address is fictional.

use crate::Result;
use crate::calendar::{Event, TEAM_LUNCH, at, meeting, vcalendar};
use crate::pgp::fold;
use crate::settings::address;
use base64::Engine as _;
use jiff::{SignedDuration, Timestamp};
use std::fmt::Write as _;

/// The word in every filler message: searching for it finds more than 1000 hits.
pub(crate) const FILLER_WORD: &str = "quokka";

/// A 1x1 PNG, shown scaled as a coloured block.
const PIXEL_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkaPj/HwAFhAKAmRnL2wAAAABJRU5ErkJggg==";

/// The header of a message `days_ago` days old (and `minutes` earlier still).
pub(crate) struct Head<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub subject: &'a str,
    pub days_ago: i64,
    pub minutes: i64,
}

impl Head<'_> {
    pub(crate) fn render(&self) -> String {
        let sent = Timestamp::now()
            - SignedDuration::from_hours(24 * self.days_ago)
            - SignedDuration::from_mins(self.minutes);
        let date = jiff::fmt::rfc2822::DateTimePrinter::new()
            .timestamp_to_string(&sent)
            .unwrap_or_default();
        let id: String = self
            .subject
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(40)
            .collect();
        format!(
            "From: {}\r\nTo: {}\r\nSubject: {}\r\nDate: {date}\r\n\
             Message-ID: <{id}.{}.{}@hermod-dev.example.test>\r\nMIME-Version: 1.0\r\n",
            self.from, self.to, self.subject, self.days_ago, self.minutes
        )
    }
}

/// Base64 in lines of 76 characters.
fn base64_lines(bytes: &[u8]) -> String {
    fold(&base64::engine::general_purpose::STANDARD.encode(bytes), "")
}

/// A one-page PDF saying `text`, with a correct cross-reference table.
fn pdf(text: &str) -> Vec<u8> {
    let content = format!("BT /F1 18 Tf 30 70 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 144] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_owned(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut file = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(file.len());
        let _ = write!(file, "{} 0 obj\n{object}\nendobj\n", index + 1);
    }
    let xref = file.len();
    let _ = write!(file, "xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        let _ = writeln!(file, "{offset:010} 00000 n ");
    }
    let _ = write!(
        file,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    file.into_bytes()
}

/// An empty (but valid) ZIP archive: only its end-of-central-directory record.
fn empty_zip() -> Vec<u8> {
    let mut zip = b"PK\x05\x06".to_vec();
    zip.extend_from_slice(&[0; 18]);
    zip
}

fn attachment(content_type: &str, name: &str, bytes: &[u8]) -> String {
    format!(
        "--mixed\r\nContent-Type: {content_type}; name=\"{name}\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"{name}\"\r\n\r\n{}\r\n",
        base64_lines(bytes)
    )
}

fn with_attachments(head: &Head<'_>, text: &str, attachments: &[String]) -> String {
    format!(
        "{}Content-Type: multipart/mixed; boundary=\"mixed\"\r\n\r\n--mixed\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\n{text}\r\n{}--mixed--\r\n",
        head.render(),
        attachments.concat()
    )
}

/// A PDF and a ZIP attachment.
pub(crate) fn report(to: &str) -> String {
    let head = Head {
        from: "Bob Example <bob@example.test>",
        to,
        subject: "Quarterly report (PDF and ZIP attached)",
        days_ago: 1,
        minutes: 30,
    };
    with_attachments(
        &head,
        "Hi Alice,\r\n\r\nthe report is attached as a PDF, the raw data as a ZIP.\r\n\r\nBob",
        &[
            attachment(
                "application/pdf",
                "quarterly-report.pdf",
                &pdf("Hermod test report"),
            ),
            attachment("application/zip", "raw-data.zip", &empty_zip()),
        ],
    )
}

/// Attachments that must only be saved, never opened, and a hostile name.
pub(crate) fn odd_attachments(to: &str) -> String {
    let head = Head {
        from: "Mallory Files <mallory@example.net>",
        to,
        subject: "Odd attachments (HTML, command, disk image, hostile names)",
        days_ago: 2,
        minutes: 0,
    };
    let long = format!("{}.txt", "very-long-name-".repeat(20));
    with_attachments(
        &head,
        "Only Save should be offered for these; names must be sanitised.",
        &[
            attachment("text/html", "invoice.html", b"<script>alert(1)</script>"),
            attachment(
                "application/octet-stream",
                "run-me.command",
                b"#!/bin/sh\necho hi\n",
            ),
            attachment(
                "application/x-apple-diskimage",
                "installer.dmg",
                b"not a disk image",
            ),
            attachment("text/plain", "../../escape.txt", b"hostile path"),
            attachment("text/plain", "bell\u{7}control.txt", b"control character"),
            attachment("text/plain", &long, b"long name"),
        ],
    )
}

const NEWSLETTER_HTML: &str = r#"<html><body style="font-family: sans-serif">
<h1 style="color:#3a7bd5">Hermod Weekly</h1>
<p>Inline logo (cid), three times:
<img src="cid:logo@hermod-dev" width="120" height="24" alt="logo 1">
<img src="cid:logo@hermod-dev" width="120" height="24" alt="logo 2">
<img src="cid:logo@hermod-dev" width="120" height="24" alt="logo 3"></p>
<p>Remote images (blocked until allowed):<br>
<img src="https://www.rust-lang.org/static/images/rust-logo-blk.svg" width="64" alt="Rust logo (internet)">
<img src="http://127.0.0.1:10080/core/img/logo/logo.png" width="64" alt="Nextcloud logo (local)">
<img src="https://tracker.example.net/open.gif?id=42" width="1" height="1" alt=""></p>
<ul>
<li><a href="https://www.rust-lang.org/">A normal https link</a></li>
<li><a href="https://evil.example.net/login">https://bank.example.org/login</a> (text shows another host)</li>
<li><a href="mailto:bob@example.test?subject=Newsletter%20reply&amp;body=Hello%20Bob">mailto: Bob with subject and body</a></li>
<li><a href="javascript:alert('x')">javascript: link</a></li>
<li><a href="file:///etc/passwd">file: link</a></li>
</ul>
<script>document.body.innerHTML = 'scripts must not run';</script>
</body></html>"#;

/// HTML with `cid:` images (one image used three times), remote images and links.
pub(crate) fn newsletter(to: &str) -> String {
    let head = Head {
        from: "Hermod Weekly <news@example.net>",
        to,
        subject: "Hermod Weekly: cid and remote images, links",
        days_ago: 0,
        minutes: 90,
    };
    format!(
        "{}Content-Type: multipart/alternative; boundary=\"alt\"\r\n\r\n--alt\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\nHermod Weekly (text version).\r\n\
         --alt\r\nContent-Type: multipart/related; boundary=\"related\"\r\n\r\n--related\r\n\
         Content-Type: text/html; charset=utf-8\r\n\r\n{}\r\n--related\r\n\
         Content-Type: image/png; name=\"logo.png\"\r\nContent-Transfer-Encoding: base64\r\n\
         Content-ID: <logo@hermod-dev>\r\nContent-Disposition: inline; filename=\"logo.png\"\r\n\r\n\
         {PIXEL_PNG}\r\n--related--\r\n--alt--\r\n",
        head.render(),
        NEWSLETTER_HTML.replace('\n', "\r\n")
    )
}

fn plain(head: &Head<'_>, body: &str) -> String {
    format!(
        "{}Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}\r\n",
        head.render()
    )
}

/// A message with a long body (2000 lines).
pub(crate) fn long_body(to: &str) -> String {
    let body: Vec<String> = (1..=2000)
        .map(|line| format!("Line {line}: the quick brown fox jumps over the lazy dog."))
        .collect();
    let head = Head {
        from: "Logbot <logbot@example.net>",
        to,
        subject: "A very long message (2000 lines)",
        days_ago: 3,
        minutes: 0,
    };
    plain(&head, &body.join("\r\n"))
}

/// Filler message `number` for the Bulk mailbox.
pub(crate) fn filler(to: &str, number: usize) -> String {
    let subject = format!("Filler {number:04}: {FILLER_WORD} sighting report");
    let head = Head {
        from: "Filler Bot <filler@example.net>",
        to,
        subject: &subject,
        days_ago: i64::try_from(number / 50).unwrap_or(0) + 30,
        minutes: i64::try_from(number % 50).unwrap_or(0),
    };
    plain(
        &head,
        &format!("Report {number}: one more {FILLER_WORD} was seen today."),
    )
}

const PEOPLE: &[&str] = &[
    "Carol Pop <carol@example.test>",
    "Dave Wrongpass <dave@example.test>",
    "Zoë Ünicode-Müller <zoe@example.net>",
    "Team Lead <lead@example.org>",
    "Pat O'Brien <pat.obrien@example.org>",
    "Newsletter <news@example.net>",
];

const TOPICS: &[&str] = &[
    "Lunch on Friday?",
    "Minutes of today's meeting",
    "Your parcel is on its way",
    "Re: holiday plans",
    "Invoice 2026-117",
    "Question about the build",
    "Photos from the trip",
    "Reminder: dentist",
];

/// About 40 everyday messages over the last weeks, for the list, triage and search.
pub(crate) fn everyday(to: &str) -> Vec<(String, &'static [&'static str])> {
    (0..40_usize)
        .map(|index| {
            let subject = format!("{} (#{})", TOPICS[index % TOPICS.len()], index + 1);
            let head = Head {
                from: PEOPLE[index % PEOPLE.len()],
                to,
                subject: &subject,
                days_ago: i64::try_from(index / 2).unwrap_or(0) + 1,
                minutes: i64::try_from(index * 7 % 60).unwrap_or(0),
            };
            let flags: &'static [&'static str] = match index % 5 {
                0 => &["\\Seen", "\\Flagged"],
                1 | 2 => &["\\Seen"],
                _ => &[],
            };
            let body = format!(
                "Message {} about {subject}.\r\n\r\nBest,\r\nsomeone",
                index + 1
            );
            (plain(&head, &body), flags)
        })
        .collect()
}

/// A short thread (three messages that reference each other).
pub(crate) fn thread(to: &str) -> Vec<String> {
    let root = "<planning-root@hermod-dev.example.test>";
    let subjects = [
        "Planning the release",
        "Re: Planning the release",
        "Re: Re: Planning the release",
    ];
    subjects
        .iter()
        .enumerate()
        .map(|(index, subject)| {
            let head = Head {
                from: if index % 2 == 0 {
                    "Bob Example <bob@example.test>"
                } else {
                    "Team Lead <lead@example.org>"
                },
                to,
                subject,
                days_ago: 0,
                minutes: i64::try_from(300 - index * 60).unwrap_or(0),
            };
            let references = if index == 0 {
                format!("Message-ID: {root}\r\n")
            } else {
                format!("In-Reply-To: {root}\r\nReferences: {root}\r\n")
            };
            let rendered =
                head.render()
                    .replacen("Message-ID:", "X-Seed-ID:", usize::from(index == 0));
            format!(
                "{rendered}{references}Content-Type: text/plain; charset=utf-8\r\n\r\n\
                 Part {} of the planning thread.\r\n",
                index + 1
            )
        })
        .collect()
}

/// An invitation from Bob to Alice (`method` REQUEST).
pub(crate) fn invitation(subject: &str, event: &Event<'_>, method: &str) -> String {
    let head = Head {
        from: "Bob Example <bob@example.test>",
        to: "Alice Example <alice@example.test>",
        subject,
        days_ago: 0,
        minutes: 10,
    };
    let calendar = vcalendar(Some(method), &event.vevent());
    format!(
        "{}Content-Type: multipart/alternative; boundary=\"imip\"\r\n\r\n--imip\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\n{subject}: {}\r\n--imip\r\n\
         Content-Type: text/calendar; charset=utf-8; method={method}\r\n\r\n{calendar}\
         --imip--\r\n",
        head.render(),
        event.summary
    )
}

/// The three iMIP messages: an invitation, a recurring one, and the cancellation of the
/// team lunch in Alice's calendar.
pub(crate) fn invitations() -> Result<Vec<String>> {
    let request = meeting("NEEDS-ACTION");
    let review = Event {
        uid: "design-review@hermod-dev",
        summary: "Design review",
        start: at(1, 10)?,
        minutes: 60,
        extra: &format!("SEQUENCE:0\r\nLOCATION:Room 1\r\n{request}"),
    };
    let weekly = Event {
        uid: "weekly-sync@hermod-dev",
        summary: "Weekly sync",
        start: at(2, 15)?,
        minutes: 30,
        extra: &format!("SEQUENCE:0\r\nRRULE:FREQ=WEEKLY;COUNT=10\r\n{request}"),
    };
    let cancelled = Event {
        uid: TEAM_LUNCH,
        summary: "Team lunch (cancelled by mail)",
        start: at(2, 12)?,
        minutes: 60,
        extra: &format!("SEQUENCE:1\r\nSTATUS:CANCELLED\r\n{}", meeting("ACCEPTED")),
    };
    Ok(vec![
        invitation("Invitation: Design review", &review, "REQUEST"),
        invitation("Invitation: Weekly sync (recurring)", &weekly, "REQUEST"),
        invitation("Cancelled: Team lunch", &cancelled, "CANCEL"),
    ])
}

/// Frank's first message, with his key in an `Autocrypt` header.
pub(crate) fn autocrypt(to: &str, keydata: &str) -> String {
    let head = Head {
        from: "Frank Autocrypt <frank@example.test>",
        to,
        subject: "Hello with an Autocrypt header",
        days_ago: 0,
        minutes: 45,
    };
    let header = format!(
        "Autocrypt: addr={}; prefer-encrypt=mutual; keydata=\r\n {keydata}\r\n",
        address("frank")
    );
    plain(
        &head,
        "My client sends my key along; reply encrypted if you like.",
    )
    .replacen("MIME-Version", &format!("{header}MIME-Version"), 1)
}

/// Drafts as Thunderbird and Apple Mail store them.
pub(crate) fn other_clients_drafts() -> Vec<String> {
    let thunderbird = Head {
        from: "Alice Example <alice@example.test>",
        to: "Bob Example <bob@example.test>",
        subject: "Draft from Thunderbird",
        days_ago: 1,
        minutes: 0,
    };
    let apple = Head {
        from: "Alice Example <alice@example.test>",
        to: "Carol Pop <carol@example.test>",
        subject: "Draft from Apple Mail",
        days_ago: 1,
        minutes: 20,
    };
    vec![
        plain(&thunderbird, "Unfinished text written in Thunderbird.").replacen(
            "MIME-Version",
            "Cc: Team Lead <lead@example.org>\r\nX-Mozilla-Draft-Info: internal/draft; vcard=0; \
             receipt=0; DSN=0; uuencode=0; attachmentreminder=0; deliveryformat=0\r\n\
             User-Agent: Mozilla Thunderbird\r\nMIME-Version",
            1,
        ),
        plain(&apple, "Unfinished text written in Apple Mail.").replacen(
            "MIME-Version",
            "X-Uniform-Type-Identifier: com.apple.mail-draft\r\n\
             X-Apple-Mail-Remote-Attachments: NO\r\nX-Apple-Base-Url: x-msg://1/\r\nMIME-Version",
            1,
        ),
    ]
}

/// The header of Thunderbird's encrypted draft: recipients and subject stay outside.
pub(crate) fn sealed_draft_head() -> String {
    let head = Head {
        from: "Alice Example <alice@example.test>",
        to: "Bob Example <bob@example.test>",
        subject: "Encrypted draft from Thunderbird",
        days_ago: 1,
        minutes: 40,
    };
    head.render().replacen(
        "MIME-Version",
        "X-Mozilla-Draft-Info: internal/draft; vcard=0; receipt=0; DSN=0; uuencode=0; \
         attachmentreminder=0; deliveryformat=0\r\nUser-Agent: Mozilla Thunderbird\r\nMIME-Version",
        1,
    )
}

/// Mail Alice sent earlier (her Sent mailbox).
pub(crate) fn sent() -> Vec<String> {
    ["Re: Lunch on Friday? (#1)", "Notes for the review"]
        .iter()
        .enumerate()
        .map(|(index, subject)| {
            let head = Head {
                from: "Alice Example <alice@example.test>",
                to: "Bob Example <bob@example.test>",
                subject,
                days_ago: i64::try_from(index).unwrap_or(0) + 2,
                minutes: 0,
            };
            plain(&head, "Sent from Alice's other client.")
        })
        .collect()
}

/// A spam message for the Junk mailbox.
pub(crate) fn spam(to: &str) -> String {
    let head = Head {
        from: "Prize Office <winner@lottery.example.net>",
        to,
        subject: "You have WON 1,000,000 quokkas!!!",
        days_ago: 4,
        minutes: 0,
    };
    plain(&head, "Send us your bank details to claim the prize.")
}

/// The PGP-signed and PGP-encrypted messages from Bob, given the PGP/MIME bodies.
pub(crate) fn from_bob(subject: &str, minutes: i64, body: &str) -> String {
    let head = Head {
        from: "Bob Example <bob@example.test>",
        to: "Alice Example <alice@example.test>",
        subject,
        days_ago: 0,
        minutes,
    };
    format!("{}{body}", head.render())
}

/// A message sent through Postfix (SMTP submission).
pub(crate) fn submitted(from: &str, to: &str, subject: &str) -> String {
    let head = Head {
        from,
        to,
        subject,
        days_ago: 0,
        minutes: 0,
    };
    plain(
        &head,
        &format!("{subject}\r\n\r\nThis came through SMTP submission (Postfix)."),
    )
}

/// S/MIME mail made by OpenSSL with the fictional test PKI of `hermod-gpg` (its README).
pub(crate) fn smime() -> Vec<&'static [u8]> {
    vec![
        include_bytes!("../../../../gpg/tests/fixtures/smime/alice-signed.eml"),
        include_bytes!("../../../../gpg/tests/fixtures/smime/untrusted-ca.eml"),
    ]
}
