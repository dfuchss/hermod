//! Building outgoing messages with `mail-builder`.
//!
//! The `text/plain` body is the Markdown source exactly as written (no `format=flowed`); the
//! optional HTML alternative is rendered from it by `pulldown-cmark`. Every body part comes out
//! 7-bit and CRLF-only: `mail-builder` picks quoted-printable or base64 for non-ASCII text, long
//! lines and trailing whitespace, so a part survives transport unchanged and can be signed
//! (PGP/MIME, M3). [`body_part`] gives that part; multipart boundaries are fixed when the part is
//! built, so writing it (or a clone of it) always gives the same bytes. [`compose_with_body`]
//! puts an already written body (e.g. a PGP/MIME wrapper from [`crate::pgp`]) under the headers.

use std::borrow::Cow;

use base64::Engine as _;
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;
use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::date::Date;
use mail_builder::headers::message_id::MessageId;
use mail_builder::headers::raw::Raw;
use mail_builder::mime::{BodyPart, MimePart, make_boundary};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

/// A name and an address, as written in `From`, `To`, `Cc` and `Bcc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mailbox {
    pub name: Option<String>,
    pub email: String,
}

/// A file attached to an outgoing message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingAttachment {
    pub filename: String,
    /// `type/subtype`, e.g. `application/pdf`.
    pub mime_type: String,
    pub data: Vec<u8>,
}

/// Everything the user wrote, ready to be built into a message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub from: Option<Mailbox>,
    pub to: Vec<Mailbox>,
    pub cc: Vec<Mailbox>,
    /// Only in the SMTP envelope, never written into the message.
    pub bcc: Vec<Mailbox>,
    pub subject: String,
    /// Markdown source; sent as it is as `text/plain`.
    pub body_markdown: String,
    /// Adds a `text/html` alternative rendered from the Markdown.
    pub html_alternative: bool,
    pub attachments: Vec<OutgoingAttachment>,
    /// Message-ID of the message replied to, without angle brackets.
    pub in_reply_to: Option<String>,
    /// Message-IDs of the thread, oldest first, without angle brackets.
    pub references: Vec<String>,
}

/// A built message and the SMTP envelope it is sent with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposedMessage {
    /// Without angle brackets.
    pub message_id: String,
    /// The `Date` header, Unix seconds.
    pub date: i64,
    pub envelope_from: String,
    /// To, Cc and Bcc addresses, each once.
    pub recipients: Vec<String>,
    /// The RFC 5322 message, CRLF line endings.
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ComposeError {
    #[error("the message has no sender")]
    MissingSender,
    #[error("the sender address {0:?} has no domain")]
    InvalidSender(String),
    #[error("the message has no recipients")]
    NoRecipients,
}

/// The identity of one message, the same in its outer header and in its protected headers
/// (RFC 9788): every copy of a message carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageIdentity {
    /// Without angle brackets.
    pub message_id: String,
    /// Unix seconds.
    pub date: i64,
}

/// What the outer header of a copy carries besides the draft's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OuterHeaders<'a> {
    pub identity: &'a MessageIdentity,
    /// The body carries protected headers of this kind; with [`HeaderProtection::Cipher`] the
    /// outer `Subject` is obscured (`[...]`, RFC 9788 `hcp_baseline`).
    pub protection: Option<crate::HeaderProtection>,
    /// The value of an `Autocrypt` header (see [`crate::autocrypt_header_value`]).
    pub autocrypt: Option<&'a str>,
}

/// Builds the message for `draft`; `Bcc` goes into [`ComposedMessage::recipients`] only.
pub fn compose(draft: &Draft) -> Result<ComposedMessage, ComposeError> {
    compose_with_body(draft, &plain_body(draft))
}

/// Builds the message for `draft` with `body` (a complete MIME entity: its `Content-*` headers,
/// a blank line and the content, CRLF line endings) instead of the draft's own body. The body
/// is written unchanged, so a signed or encrypted body keeps its bytes.
pub fn compose_with_body(draft: &Draft, body: &[u8]) -> Result<ComposedMessage, ComposeError> {
    let from = draft.from.as_ref().ok_or(ComposeError::MissingSender)?;
    let domain = sender_domain(&from.email)?;
    let recipients = envelope_recipients(draft);
    if recipients.is_empty() {
        return Err(ComposeError::NoRecipients);
    }
    let identity = MessageIdentity {
        message_id: format!("{}@{domain}", make_boundary(".")),
        date: unix_now(),
    };
    let headers = OuterHeaders {
        identity: &identity,
        protection: None,
        autocrypt: None,
    };
    compose_copy(draft, body, &headers, recipients)
}

/// A copy of the message `headers.identity` of `draft` with `body` (built for these
/// `headers`), sent only to `recipients` (S/MIME sends each Bcc recipient a copy encrypted to
/// them alone).
pub fn compose_copy(
    draft: &Draft,
    body: &[u8],
    headers: &OuterHeaders<'_>,
    recipients: Vec<String>,
) -> Result<ComposedMessage, ComposeError> {
    let from = draft.from.as_ref().ok_or(ComposeError::MissingSender)?;
    if recipients.is_empty() {
        return Err(ComposeError::NoRecipients);
    }
    let subject = match headers.protection {
        Some(crate::HeaderProtection::Cipher) => crate::protected::OBSCURED_SUBJECT,
        _ => draft.subject.as_str(),
    };
    let mut builder = message_headers(draft, from, headers.identity, subject);
    if let Some(autocrypt) = headers.autocrypt {
        builder = builder.header("Autocrypt", Raw::new(autocrypt));
    }
    let mut bytes = Vec::new();
    builder.body(MimePart::raw(body)).serialize(&mut bytes);
    Ok(ComposedMessage {
        message_id: headers.identity.message_id.clone(),
        date: headers.identity.date,
        envelope_from: from.email.clone(),
        recipients,
        bytes,
    })
}

/// Now, Unix seconds.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// The bytes of a draft as kept in a Drafts mailbox: like [`compose`], but recipients may still
/// be missing and Bcc is written (only the user's own mailbox sees it), with a stable
/// `message_id` across saves.
pub fn compose_draft(draft: &Draft, message_id: &str) -> Result<Vec<u8>, ComposeError> {
    let from = draft.from.as_ref().ok_or(ComposeError::MissingSender)?;
    let identity = MessageIdentity {
        message_id: message_id.to_owned(),
        date: unix_now(),
    };
    let mut headers = message_headers(draft, from, &identity, &draft.subject);
    if !draft.bcc.is_empty() {
        headers = headers.bcc(address_list(&draft.bcc));
    }
    let mut bytes = Vec::new();
    headers
        .body(MimePart::raw(write_part(body_part(draft))))
        .serialize(&mut bytes);
    Ok(bytes)
}

/// A draft of mail that will be encrypted, as kept on disk and in the Drafts mailbox: the
/// encrypted `body` (a `multipart/encrypted` or S/MIME entity around the bytes of
/// [`compose_draft`]) under a header that names only the sender, the date and the stable
/// `message_id`; the subject is `[...]` as in encrypted mail (RFC 9788), and recipients, Bcc
/// above all, stay inside.
pub fn compose_sealed_draft(from: &Mailbox, message_id: &str, body: &[u8]) -> Vec<u8> {
    let outside = Draft {
        from: Some(from.clone()),
        ..Draft::default()
    };
    let identity = MessageIdentity {
        message_id: message_id.to_owned(),
        date: unix_now(),
    };
    let mut bytes = Vec::new();
    message_headers(
        &outside,
        from,
        &identity,
        crate::protected::OBSCURED_SUBJECT,
    )
    .body(MimePart::raw(body))
    .serialize(&mut bytes);
    bytes
}

/// How the text parts of a body are transfer-encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextEncoding {
    /// `mail-builder` chooses: 7bit, quoted-printable or base64.
    Automatic,
    /// Every part base64, so no line of the written body can start with `From ` (RFC 3156).
    Base64,
}

/// The written body of an unprotected message from `draft` (for [`compose_copy`]).
pub fn plain_body(draft: &Draft) -> Vec<u8> {
    write_part(body_part(draft))
}

/// The MIME body of `draft` with its `Content-*` headers: the part a PGP/MIME signature covers.
pub fn body_part(draft: &Draft) -> MimePart<'_> {
    body_part_with(draft, TextEncoding::Automatic)
}

pub(crate) fn body_part_with(draft: &Draft, encoding: TextEncoding) -> MimePart<'_> {
    let body = unix_line_endings(&draft.body_markdown);
    let html = draft.html_alternative.then(|| markdown_to_html(&body));
    let plain = text_part("text/plain", body, encoding);
    let text = if let Some(html) = html {
        let html = text_part("text/html", html.into(), encoding);
        multipart("multipart/alternative", vec![plain, html])
    } else {
        plain
    };
    if draft.attachments.is_empty() {
        return text;
    }
    let mut parts = vec![text];
    parts.extend(draft.attachments.iter().map(|attachment| {
        let mime_type = attachment_type(&attachment.mime_type);
        let content_type = ContentType::new(mime_type.clone());
        let base64 = encoding == TextEncoding::Base64
            || (mime_type.starts_with("text/") && bytes_have_controls(&attachment.data));
        let part = if base64 {
            MimePart::new(
                content_type,
                BodyPart::Binary(Cow::Owned(base64_lines(&attachment.data).into_bytes())),
            )
            .transfer_encoding("base64")
        } else {
            MimePart::new(content_type, attachment.data.as_slice())
        };
        part.attachment(attachment.filename.as_str())
    }));
    multipart("multipart/mixed", parts)
}

/// Whether text attachment data cannot travel as 7bit or 8bit text: NUL, bare CR and other
/// control characters (a CR before LF is a line end), or bytes that are no UTF-8.
fn bytes_have_controls(data: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(data) else {
        return true;
    };
    has_controls(&text.replace("\r\n", "\n"))
}

/// Whether `text` has control characters other than line feed and tab.
fn has_controls(text: &str) -> bool {
    text.chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
}

/// A `text/*` part in UTF-8.
pub(crate) fn text_part<'x>(
    content_type: &'x str,
    text: Cow<'x, str>,
    encoding: TextEncoding,
) -> MimePart<'x> {
    // Control characters do not travel as 7bit or 8bit text (RFC 5322 forbids NUL and bare
    // CR, relays drop or rewrite them), which would also break a signature over them.
    let has_controls = has_controls(&text);
    match encoding {
        TextEncoding::Automatic if !has_controls => MimePart::new(content_type, text),
        TextEncoding::Automatic | TextEncoding::Base64 => MimePart::new(
            content_type,
            BodyPart::Text(base64_lines(text.as_bytes()).into()),
        )
        .transfer_encoding("base64"),
    }
}

/// `text` with LF line endings only: CRLF and a bare CR (old Mac files, pasted text) both
/// become one LF, which is written as CRLF.
pub(crate) fn unix_line_endings(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n").into()
    } else {
        text.into()
    }
}

/// Base64 in lines of 76 characters, CRLF between them (RFC 2045).
pub(crate) fn base64_lines(data: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    let lines: Vec<&str> = encoded
        .as_bytes()
        .chunks(76)
        .filter_map(|line| std::str::from_utf8(line).ok())
        .collect();
    lines.join("\r\n")
}

/// The bytes of a written part.
pub(crate) fn write_part(part: MimePart<'_>) -> Vec<u8> {
    let mut bytes = Vec::new();
    part.write_part(&mut bytes);
    bytes
}

/// The attachment's `type/subtype` if it is one (parameters dropped, lowercase), else
/// `application/octet-stream`: the type comes from the webview and is written into a header,
/// so nothing else (e.g. a line break starting a new header) may pass.
fn attachment_type(mime_type: &str) -> String {
    mime_type.parse::<mime::Mime>().map_or_else(
        |_| "application/octet-stream".to_owned(),
        |parsed| parsed.essence_str().to_ascii_lowercase(),
    )
}

/// A multipart part whose boundary is chosen now, not when it is written, so every write of it
/// gives the same bytes.
pub(crate) fn multipart<'x>(content_type: &'x str, parts: Vec<MimePart<'x>>) -> MimePart<'x> {
    MimePart::new(
        ContentType::new(content_type).attribute("boundary", make_boundary("_")),
        parts,
    )
}

/// The header of a message (or the protected headers of its body, RFC 9788) with `subject`.
pub(crate) fn message_headers<'x>(
    draft: &'x Draft,
    from: &'x Mailbox,
    identity: &MessageIdentity,
    subject: &'x str,
) -> MessageBuilder<'x> {
    let mut builder = MessageBuilder::new()
        .from(address(from))
        .subject(subject)
        .date(Date::new(identity.date))
        .message_id(identity.message_id.clone())
        .header(
            "User-Agent",
            Raw::new(concat!("Hermod/", env!("CARGO_PKG_VERSION"))),
        );
    if !draft.to.is_empty() {
        builder = builder.to(address_list(&draft.to));
    }
    if !draft.cc.is_empty() {
        builder = builder.cc(address_list(&draft.cc));
    }
    // Ids from someone else's message (or a stored draft): malformed ones stay out.
    if let Some(in_reply_to) = draft
        .in_reply_to
        .as_deref()
        .filter(|id| crate::reply::is_message_id(id))
    {
        builder = builder.in_reply_to(in_reply_to);
    }
    let references: Vec<&str> = draft
        .references
        .iter()
        .map(String::as_str)
        .filter(|id| crate::reply::is_message_id(id))
        .collect();
    if !references.is_empty() {
        builder = builder.references(MessageId::from(references));
    }
    builder
}

fn address(mailbox: &Mailbox) -> Address<'_> {
    Address::new_address(mailbox.name.as_deref(), mailbox.email.as_str())
}

fn address_list(mailboxes: &[Mailbox]) -> Address<'_> {
    Address::new_list(mailboxes.iter().map(address).collect())
}

fn sender_domain(email: &str) -> Result<&str, ComposeError> {
    email
        .rsplit_once('@')
        .map(|(_, domain)| domain)
        .filter(|domain| !domain.is_empty())
        .ok_or_else(|| ComposeError::InvalidSender(email.to_owned()))
}

/// To, Cc and Bcc addresses in that order, without duplicates (compared case-insensitively).
fn envelope_recipients(draft: &Draft) -> Vec<String> {
    let mut recipients: Vec<String> = Vec::new();
    for mailbox in draft.to.iter().chain(&draft.cc).chain(&draft.bcc) {
        let email = mailbox.email.trim();
        if !email.is_empty()
            && !recipients
                .iter()
                .any(|known| known.eq_ignore_ascii_case(email))
        {
            recipients.push(email.to_owned());
        }
    }
    recipients
}

/// The HTML part of `markdown`. Raw HTML in it is shown as text, never passed through: quoted
/// or pasted text could otherwise turn into a live link or form in a mail from the user.
fn markdown_to_html(markdown: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let markdown = separate_signature_delimiter(markdown);
    let events = Parser::new_ext(&markdown, options).map(|event| match event {
        Event::Html(html) | Event::InlineHtml(html) => Event::Text(html),
        Event::Start(Tag::HtmlBlock) => Event::Start(Tag::Paragraph),
        Event::End(TagEnd::HtmlBlock) => Event::End(TagEnd::Paragraph),
        other => other,
    });
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events);
    html
}

/// `text`, someone else's plain text, as Markdown that renders as that text: the characters
/// that would make a link, an image, emphasis, code, strikethrough, an entity or a URL
/// autolink are backslash-escaped. Only those, so the Markdown (the plain text part) stays
/// readable: `C:\dir`, `snake_case`, `Tom & Jerry` and `Ann <ann@example.org>` stay as they
/// are.
pub fn literal_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut previous = None;
    for (index, character) in text.char_indices() {
        let after = &text[index + character.len_utf8()..];
        if needs_escape(previous, character, after) {
            out.push('\\');
        }
        out.push(character);
        previous = Some(character);
    }
    out
}

/// Whether `character`, after `previous` and before `after`, must be escaped to show as itself.
fn needs_escape(previous: Option<char>, character: char, after: &str) -> bool {
    let next = after.chars().next();
    match character {
        '`' | '*' | '[' | '~' => true,
        // A backslash escapes punctuation and makes a line break before a newline only.
        '\\' => next.is_some_and(|next| next.is_ascii_punctuation() || next == '\n'),
        // Inside a word an underscore never emphasises.
        '_' => {
            !(previous.is_some_and(char::is_alphanumeric)
                && next.is_some_and(char::is_alphanumeric))
        }
        '&' => starts_entity(after),
        '<' => starts_uri_autolink(after),
        _ => false,
    }
}

/// Whether `after` (the text after a `&`) makes it an entity or character reference.
fn starts_entity(after: &str) -> bool {
    after.split_once(';').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.len() <= 32
            && name.chars().all(|c| c == '#' || c.is_ascii_alphanumeric())
    })
}

/// Whether `after` (the text after a `<`) starts a URI autolink: a scheme and a colon.
fn starts_uri_autolink(after: &str) -> bool {
    after.split_once(':').is_some_and(|(scheme, _)| {
        (2..=32).contains(&scheme.len())
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    })
}

/// `markdown` with every signature delimiter line (`-- `) made a paragraph of its own, so the
/// HTML shows it on its own line above the signature instead of running both together, or
/// turning the line above into a heading (the plain text part keeps the plain delimiter).
/// Lines in fenced code stay as they are.
fn separate_signature_delimiter(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len() + 8);
    let mut fence: Option<&str> = None;
    for line in markdown.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        if fence.is_none() && text == "-- " {
            if !out.is_empty() && !out.ends_with("\n\n") {
                out.push('\n');
            }
            out.push_str("\\-\\-\n\n");
            continue;
        }
        out.push_str(line);
        let opening = text.trim_start();
        match fence {
            Some(marker) if opening.starts_with(marker) => fence = None,
            Some(_) => {}
            None => fence = ["```", "~~~"].into_iter().find(|m| opening.starts_with(m)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{literal_markdown, markdown_to_html};

    /// Raw HTML, typed or quoted, is shown as text: no live link reaches the HTML part.
    #[test]
    fn raw_html_is_shown_as_text() {
        let html = markdown_to_html("Pay <a href=\"https://evil.example\">bank</a> now\n");
        assert!(!html.contains("<a"), "{html}");
        assert!(
            html.contains("&lt;a href=\"https://evil.example\"&gt;bank&lt;/a&gt;"),
            "{html}"
        );
        let html =
            markdown_to_html("<form action=\"https://evil.example\">\n<input>\n</form>\n\nHi\n");
        assert!(
            !html.contains("<form") && !html.contains("<input"),
            "{html}"
        );
        assert!(html.contains("<p>&lt;form"), "{html}");
        assert!(html.contains("<p>Hi</p>"), "{html}");
    }

    /// Someone else's text renders as itself: no link, image, emphasis or entity.
    #[test]
    fn literal_text_renders_as_itself() {
        let text = "[https://bank.example](https://evil.example) ![x](https://track.example) \
                    *b* _i_ `c` ~s~ &#8238; <https://evil.example> \\[";
        let html = markdown_to_html(&literal_markdown(text));
        for live in [
            "<a", "<img", "<em>", "<strong>", "<code>", "<del>", "\u{202e}",
        ] {
            assert!(!html.contains(live), "{live} in {html}");
        }
        assert!(
            html.contains("[https://bank.example](https://evil.example)"),
            "{html}"
        );
        assert!(html.contains("\\["), "{html}");
    }

    /// The escaping keeps everyday text readable in the plain text part.
    #[test]
    fn literal_markdown_leaves_everyday_text_alone() {
        let text = "Ann <ann@example.org>, C:\\dir\\file, snake_case, Tom & Jerry, 3 < 4 > 2";
        assert_eq!(literal_markdown(text), text);
        assert_eq!(literal_markdown("[1] *x*"), "\\[1] \\*x\\*");
    }

    #[test]
    fn html_signature_delimiter_is_its_own_block() {
        let html = markdown_to_html("Hi\n\n-- \nAda\nExample Ltd\n");
        assert!(
            html.contains("<p>--</p>\n<p>Ada\nExample Ltd</p>"),
            "{html}"
        );
    }

    #[test]
    fn a_delimiter_right_under_text_is_still_its_own_block() {
        let html = markdown_to_html("Hi\n-- \nAda\n");
        assert!(html.contains("<p>Hi</p>\n<p>--</p>\n<p>Ada</p>"), "{html}");
    }

    #[test]
    fn a_delimiter_line_in_fenced_code_stays_as_it_is() {
        let html = markdown_to_html("```\nSELECT 1;\n-- \n```\n");
        assert!(html.contains("SELECT 1;\n-- \n</code>"), "{html}");
    }
}
