//! MIME for Hermod: parsing what the store indexes and the reader displays, and building
//! outgoing mail ([`compose`]).
//!
//! Parsing is done by `mail-parser`; this crate only picks fields and bodies out of it. It
//! never panics on malformed input and is independent of `hermod-store` (the engine maps
//! [`Envelope`] onto the store's type). For signature work use [`parse`], which exposes
//! the `mail-parser` message including every part's byte offsets.

mod address;
mod attachments;
mod auth_results;
mod autocrypt;
mod body;
mod compose;
mod encrypted;
mod imip;
mod inline_images;
mod links;
mod markdown;
mod mbox;
mod nesting;
mod pgp;
mod protected;
mod remote_images;
mod reply;
mod sanitize;
mod security;
mod smime;
mod tables;

use mail_parser::{Message, MessageParser, MessagePart};

pub use attachments::{Attachment, attachment, attachments, is_encrypted, visible_file_name};
pub use auth_results::{AuthResults, parse_auth_results, topmost_authentication_results};
pub use autocrypt::{
    AutocryptHeader, AutocryptSighting, ascii_domain_address, autocrypt_gossip,
    autocrypt_header_value, autocrypt_sighting, canonical_address, parse_autocrypt_header,
};
pub use compose::{
    ComposeError, ComposedMessage, Draft, Mailbox, MessageIdentity, OuterHeaders,
    OutgoingAttachment, body_part, compose, compose_copy, compose_draft, compose_sealed_draft,
    compose_with_body, literal_markdown, plain_body,
};
pub use imip::{CalendarPart, calendar_parts, compose_with_calendar};
pub use inline_images::raster_type;
pub use links::route_links;
pub use mail_builder;
pub use mail_parser;
pub use markdown::{markdown_source, render_markdown};
pub use mbox::{MboxFlags, MboxMessage, MboxReader, asctime, mbox_flags, write_mbox_message};
pub use pgp::{encrypted_body, has_from_line, signable_body, signed_body, to_crlf};
pub use protected::{
    HeaderProtection, OBSCURED_SUBJECT, ProtectedHeaders, older_protected_subject, payload_of,
    protected_body, protected_headers,
};
pub use remote_images::{MAX_REMOTE_IMAGES, fill_remote_images};
pub use reply::{
    ReplyKind, draft_of_sent, format_mailboxes, forward_decrypted, parse_mailboxes, reply_draft,
    reply_subject,
};
pub use security::{SecurityStructure, SignedData, Wrapped, WrappedKind, security_structure};
pub use smime::{smime_enveloped_body, smime_signed_body};

/// Header fields of one message; the same shape as the store's envelope.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Envelope {
    pub subject: Option<String>,
    /// `Name <address>` entries, comma-separated.
    pub from: Option<String>,
    pub to: Option<String>,
    pub cc: Option<String>,
    /// `Date` header as Unix seconds.
    pub date: Option<i64>,
    /// Identifiers without angle brackets.
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    /// Space-separated identifiers.
    pub references: Option<String>,
}

/// The entries of the address headers the reader shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mailboxes {
    pub from: Vec<hermod_protocol::HeaderMailbox>,
    pub to: Vec<hermod_protocol::HeaderMailbox>,
    pub cc: Vec<hermod_protocol::HeaderMailbox>,
}

/// What the store needs to index a message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexFields {
    pub envelope: Envelope,
    /// Empty for encrypted mail: decrypted text must never be indexed.
    pub body_text: String,
    /// The message has attachments a reader would open; signatures and the parts of encrypted
    /// mail do not count.
    pub has_attachments: bool,
}

/// An attachment as listed in the reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentInfo {
    /// The part's id in document order: the same for the same bytes, to fetch it with
    /// [`attachment`].
    pub part: u32,
    pub filename: Option<String>,
    /// Lowercase `type/subtype`.
    pub mime_type: String,
    /// Decoded size in bytes.
    pub size: usize,
}

/// A message prepared for the reader.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayMessage {
    pub headers: Envelope,
    /// The From, To and Cc entries, split (the reader must not parse the joined text).
    pub mailboxes: Mailboxes,
    /// Plain-text body: `text/plain` preferred, HTML converted to text otherwise.
    pub body_text: String,
    /// HTML body with scripts, handlers and every remote load removed, for a sandboxed iframe;
    /// its inline (`cid:`) images are `data:` URLs, its links still need
    /// [`route_links`].
    pub sanitized_html: Option<String>,
    /// The remote images of the HTML, by [`display_with_remote_images`] only: its placeholder
    /// `hermod-remote:<n>` stands for the `n`th address here (see [`fill_remote_images`]).
    pub remote_images: Vec<String>,
    pub attachments: Vec<AttachmentInfo>,
    /// The message (or a part of it) is encrypted; the body is not readable yet.
    pub encrypted: bool,
    /// The Markdown of a message Hermod wrote ([`markdown_source`]): [`render_markdown`] shows
    /// it formatted once the engine knows it is the user's own (anyone can claim the rest).
    pub markdown: Option<String>,
}

/// Parses raw RFC 5322 bytes; `None` if nothing message-like is found.
pub fn parse(raw: &[u8]) -> Option<Message<'_>> {
    MessageParser::new().parse(raw)
}

/// The header fields of `raw` the list shows, without looking at its body (unlike
/// [`index_fields`]).
pub fn envelope_of(raw: &[u8]) -> Envelope {
    parse(raw).map_or_else(Envelope::default, |message| envelope(&message))
}

/// Extracts the fields the store indexes. Garbage in gives empty fields out.
pub fn index_fields(raw: &[u8]) -> IndexFields {
    let Some(message) = parse(raw) else {
        return IndexFields::default();
    };
    let encrypted = encrypted::is_encrypted(&message);
    let body_text = if encrypted {
        String::new()
    } else {
        body::plain_text(&message)
    };
    let has_attachments = !encrypted
        && message
            .attachments()
            .any(|part| !is_signature(&attachment_info(part).mime_type));
    IndexFields {
        envelope: envelope(&message),
        body_text,
        has_attachments,
    }
}

/// A detached PGP or S/MIME signature, which mail clients do not show as an attachment.
fn is_signature(mime_type: &str) -> bool {
    matches!(
        mime_type,
        "application/pgp-signature"
            | "application/pkcs7-signature"
            | "application/x-pkcs7-signature"
    )
}

/// One entry per mailbox in every `From` header field (normally one in all), to match a
/// signer against: its address, or an empty string for a mailbox without one. Group members
/// count too. A signature can vouch for the sender only if there is exactly one.
pub fn sender_addresses(raw: &[u8]) -> Vec<String> {
    parse(raw).map_or_else(Vec::new, |message| from_addresses(&message))
}

/// The `To` and `Cc` addresses of `raw`.
pub fn recipient_addresses(raw: &[u8]) -> Vec<String> {
    parse(raw).map_or_else(Vec::new, |message| to_and_cc(&message))
}

/// The address the receiving server recorded `raw` as delivered to: the topmost of the
/// `Delivered-To`, `X-Original-To` and `Envelope-To` headers (the one our own server added; the
/// lower ones can be planted by the sender). It names an own address that was only in Bcc or
/// behind a list or forward.
pub fn delivered_to(raw: &[u8]) -> Vec<String> {
    let Some(message) = parse(raw) else {
        return Vec::new();
    };
    let topmost = message.headers().iter().find(|header| {
        ["Delivered-To", "X-Original-To", "Envelope-To"]
            .iter()
            .any(|name| header.name().as_str().eq_ignore_ascii_case(name))
    });
    let Some(header) = topmost else {
        return Vec::new();
    };
    String::from_utf8_lossy(header.raw_value())
        .split(',')
        .map(|part| part.trim().trim_start_matches('<').trim_end_matches('>'))
        .filter(|address| address.contains('@'))
        .map(str::to_owned)
        .collect()
}

fn to_and_cc(message: &Message<'_>) -> Vec<String> {
    let headers = message.headers();
    headers
        .all_to()
        .chain(headers.all_cc())
        .flat_map(|list| list.mailboxes().collect::<Vec<_>>())
        .filter_map(|mailbox| mailbox.address().map(|address| address.trim().to_owned()))
        .filter(|address| !address.is_empty())
        .collect()
}

fn from_addresses(message: &Message<'_>) -> Vec<String> {
    message
        .headers()
        .all_from()
        .flat_map(|list| list.mailboxes().collect::<Vec<_>>())
        .map(|mailbox| mailbox.address().unwrap_or_default().trim().to_owned())
        .collect()
}

/// Builds the reader's view of a message. Garbage in gives an empty message out.
pub fn display(raw: &[u8]) -> DisplayMessage {
    display_message(raw, false)
}

/// [`display`] with placeholders for the remote images of the HTML, listed in
/// [`DisplayMessage::remote_images`]: the HTML must go through [`fill_remote_images`] before
/// it is shown.
pub fn display_with_remote_images(raw: &[u8]) -> DisplayMessage {
    display_message(raw, true)
}

fn display_message(raw: &[u8], remote: bool) -> DisplayMessage {
    let Some(message) = parse(raw) else {
        return DisplayMessage::default();
    };
    let encrypted = encrypted::is_encrypted(&message);
    let (sanitized_html, remote_images) = match body::html(&message) {
        Some(html) if !encrypted => {
            let images = inline_images::inline_images(&message);
            let (cleaned, urls) = markdown::clean_html(&html, images, remote);
            (Some(cleaned), urls)
        }
        _ => (None, Vec::new()),
    };
    DisplayMessage {
        headers: envelope(&message),
        mailboxes: Mailboxes {
            from: address::mailboxes(message.from()),
            to: address::mailboxes(message.to()),
            cc: address::mailboxes(message.cc()),
        },
        body_text: body::plain_text(&message),
        sanitized_html,
        remote_images,
        // A PGP/MIME signature is shown as the verdict, not as a file.
        attachments: attachments::listed(&message).map(attachment_info).collect(),
        encrypted,
        markdown: if encrypted {
            None
        } else {
            markdown::source(&message)
        },
    }
}

fn envelope(message: &Message<'_>) -> Envelope {
    Envelope {
        subject: non_empty(message.subject().map(str::to_owned)),
        from: address::format_list(message.from()),
        to: address::format_list(message.to()),
        cc: address::format_list(message.cc()),
        date: message.date().map(|date| date.to_timestamp()),
        message_id: non_empty(message.message_id().map(str::to_owned)),
        in_reply_to: message
            .in_reply_to()
            .and_then(|ids| non_empty(Some(ids.iter().collect::<Vec<_>>().join(" ")))),
        references: message
            .references()
            .and_then(|ids| non_empty(Some(ids.iter().collect::<Vec<_>>().join(" ")))),
    }
}

pub(crate) fn attachment_info(part: MessagePart<'_>) -> AttachmentInfo {
    let mime_type = part.content_type().map_or_else(
        || "application/octet-stream".to_owned(),
        |content_type| {
            format!(
                "{}/{}",
                content_type.ctype(),
                content_type.subtype().unwrap_or("octet-stream")
            )
            .to_ascii_lowercase()
        },
    );
    AttachmentInfo {
        part: part.id(),
        filename: part.attachment_name().map(visible_file_name),
        mime_type,
        size: part.decoded_len(),
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}
