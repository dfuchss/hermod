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
use mail_builder::headers::message_id::MessageId;
use mail_builder::headers::raw::Raw;
use mail_builder::mime::{BodyPart, MimePart, make_boundary};
use pulldown_cmark::{Options, Parser};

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

/// Builds the message for `draft`; `Bcc` goes into [`ComposedMessage::recipients`] only.
pub fn compose(draft: &Draft) -> Result<ComposedMessage, ComposeError> {
    compose_with_body(draft, &write_part(body_part(draft)))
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
    let message_id = format!("{}@{domain}", make_boundary("."));
    compose_copy(draft, body, &message_id, recipients)
}

/// Another copy of the message `message_id` of `draft` with `body`, sent only to `recipients`
/// (S/MIME sends each Bcc recipient a copy encrypted to them alone).
pub fn compose_copy(
    draft: &Draft,
    body: &[u8],
    message_id: &str,
    recipients: Vec<String>,
) -> Result<ComposedMessage, ComposeError> {
    let from = draft.from.as_ref().ok_or(ComposeError::MissingSender)?;
    if recipients.is_empty() {
        return Err(ComposeError::NoRecipients);
    }
    let mut bytes = Vec::new();
    message_headers(draft, from, message_id)
        .body(MimePart::raw(body))
        .serialize(&mut bytes);
    Ok(ComposedMessage {
        message_id: message_id.to_owned(),
        envelope_from: from.email.clone(),
        recipients,
        bytes,
    })
}

/// The bytes of a draft as kept in a Drafts mailbox: like [`compose`], but recipients may still
/// be missing and Bcc is written (only the user's own mailbox sees it), with a stable
/// `message_id` across saves.
pub fn compose_draft(draft: &Draft, message_id: &str) -> Result<Vec<u8>, ComposeError> {
    let from = draft.from.as_ref().ok_or(ComposeError::MissingSender)?;
    let mut headers = message_headers(draft, from, message_id);
    if !draft.bcc.is_empty() {
        headers = headers.bcc(address_list(&draft.bcc));
    }
    let mut bytes = Vec::new();
    headers
        .body(MimePart::raw(write_part(body_part(draft))))
        .serialize(&mut bytes);
    Ok(bytes)
}

/// How the text parts of a body are transfer-encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextEncoding {
    /// `mail-builder` chooses: 7bit, quoted-printable or base64.
    Automatic,
    /// Every part base64, so no line of the written body can start with `From ` (RFC 3156).
    Base64,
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

fn message_headers<'x>(
    draft: &'x Draft,
    from: &'x Mailbox,
    message_id: &str,
) -> MessageBuilder<'x> {
    let mut builder = MessageBuilder::new()
        .from(address(from))
        .subject(draft.subject.as_str())
        .message_id(message_id.to_owned())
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
    if let Some(in_reply_to) = &draft.in_reply_to {
        builder = builder.in_reply_to(in_reply_to.as_str());
    }
    if !draft.references.is_empty() {
        builder = builder.references(MessageId::from(draft.references.as_slice()));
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

fn markdown_to_html(markdown: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, Parser::new_ext(markdown, options));
    html
}
