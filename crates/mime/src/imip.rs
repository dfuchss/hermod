//! iMIP (RFC 6047): calendar objects in mail. Finding the `text/calendar` parts of a received
//! message, and building a message that carries one (e.g. the reply to an invitation).

use crate::compose::{self, ComposeError, ComposedMessage, Draft, TextEncoding};
use mail_builder::headers::content_type::ContentType;
use mail_builder::mime::MimePart;

/// Calendar parts looked at per message.
const MAX_PARTS: usize = 4;
/// Larger calendar parts are ignored.
const MAX_PART_BYTES: usize = 512 * 1024;

/// A calendar object carried by a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarPart {
    /// The `method` parameter of the part's content type, uppercase.
    pub method: Option<String>,
    pub text: String,
}

/// The `text/calendar` (and `application/ics`) parts of the message, in order. None in an
/// encrypted message (its parts are not readable here).
pub fn calendar_parts(raw: &[u8]) -> Vec<CalendarPart> {
    let Some(message) = crate::parse(raw) else {
        return Vec::new();
    };
    if crate::encrypted::is_encrypted(&message) {
        return Vec::new();
    }
    message
        .parts()
        .filter(|part| {
            part.is_content_type("text", "calendar") || part.is_content_type("application", "ics")
        })
        .filter(|part| part.decoded_len() <= MAX_PART_BYTES)
        .filter_map(|part| {
            let text = match part.text() {
                Some(text) => text.into_owned(),
                None => String::from_utf8(part.decoded().into_owned()).ok()?,
            };
            let method = part
                .content_type()
                .and_then(|content_type| content_type.attribute("method"))
                .map(|method| method.trim().to_ascii_uppercase());
            Some(CalendarPart { method, text })
        })
        .take(MAX_PARTS)
        .collect()
}

/// Builds the message for `draft` with a calendar object (`method` e.g. `REPLY`) next to its
/// text: `multipart/alternative` of the text and `text/calendar; method=…` (RFC 6047, 2.4).
/// The draft's attachments and HTML alternative are left out.
pub fn compose_with_calendar(
    draft: &Draft,
    method: &str,
    calendar: &str,
) -> Result<ComposedMessage, ComposeError> {
    let text = compose::unix_line_endings(&draft.body_markdown);
    let plain = compose::text_part("text/plain", text, TextEncoding::Automatic);
    let calendar = MimePart::new(
        ContentType::new("text/calendar")
            .attribute("method", method.to_owned())
            .attribute("charset", "utf-8"),
        calendar,
    );
    let body = compose::multipart("multipart/alternative", vec![plain, calendar]);
    compose::compose_with_body(draft, &compose::write_part(body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::Mailbox;

    const INVITATION: &str = "From: Org <org@example.invalid>\r\nTo: ada@example.invalid\r\n\
        Subject: Invitation\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
        --b\r\nContent-Type: text/plain\r\n\r\nYou are invited.\r\n\
        --b\r\nContent-Type: text/calendar; method=request; charset=utf-8\r\n\
        Content-Transfer-Encoding: base64\r\n\r\n\
        QkVHSU46VkNBTEVOREFSDQpNRVRIT0Q6UkVRVUVTVA0KRU5EOlZDQUxFTkRBUg0K\r\n\
        --b--\r\n";

    #[test]
    fn the_calendar_part_is_found_decoded_with_its_method() {
        let parts = calendar_parts(INVITATION.as_bytes());
        assert_eq!(
            parts,
            vec![CalendarPart {
                method: Some("REQUEST".to_owned()),
                text: "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n".to_owned(),
            }]
        );
        assert_eq!(
            calendar_parts(b"Subject: plain\r\n\r\nNo calendar."),
            Vec::new()
        );
    }

    #[test]
    fn a_reply_carries_its_calendar_with_the_method() {
        let draft = Draft {
            from: Some(Mailbox {
                name: None,
                email: "ada@example.invalid".to_owned(),
            }),
            to: vec![Mailbox {
                name: None,
                email: "org@example.invalid".to_owned(),
            }],
            subject: "Accepted: Planning".to_owned(),
            body_markdown: "Ada accepted.".to_owned(),
            ..Draft::default()
        };
        let composed =
            compose_with_calendar(&draft, "REPLY", "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n")
                .expect("compose");
        let parts = calendar_parts(&composed.bytes);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].method.as_deref(), Some("REPLY"));
        assert_eq!(parts[0].text, "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n");
        assert_eq!(composed.recipients, vec!["org@example.invalid"]);
    }
}
