use std::borrow::Cow;

use mail_parser::{Message, MessagePart, PartKind};

/// Wide enough that the converter never wraps; the reader and the index wrap themselves.
const TEXT_WIDTH: usize = 10_000;

/// The readable body as plain text: `text/plain` parts, HTML converted when there is no text.
pub(crate) fn plain_text(message: &Message<'_>) -> String {
    let parts: Vec<String> = message
        .text_body()
        .filter_map(|part| part_as_text(&part))
        .collect();
    parts.join("\n\n")
}

/// The HTML body parts joined; `None` when the message has no HTML.
pub(crate) fn html(message: &Message<'_>) -> Option<String> {
    let parts: Vec<Cow<'_, str>> = message
        .html_body()
        .filter(|part| matches!(part.kind(), PartKind::Html))
        .filter_map(|part| part.html_utf8())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn part_as_text(part: &MessagePart<'_>) -> Option<String> {
    match part.kind() {
        PartKind::Html => part.html_utf8().map(|html| html_to_text(&html)),
        _ => part.text().map(Cow::into_owned),
    }
}

fn html_to_text(html: &str) -> String {
    html2text::from_read(html.as_bytes(), TEXT_WIDTH).unwrap_or_default()
}
