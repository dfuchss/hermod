use std::borrow::Cow;

use mail_parser::{Message, MessagePart, PartKind};

/// Wide enough that the converter never wraps; the reader and the index wrap themselves.
const TEXT_WIDTH: usize = 10_000;

/// The most HTML (in bytes) converted to text or sanitised. Neither html2text nor ammonia has a
/// size limit, so hostile mail is cut off here (and flattened, see [`crate::nesting`]). Real
/// mail stays far below.
const MAX_HTML_BYTES: usize = 128 * 1024;

/// The most body text (in bytes) shown or indexed. Mail is downloaded by hand up to gigabytes:
/// all of its text in the reader (or the index) would freeze it, so it is cut off here.
const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// The readable body as plain text: `text/plain` parts, HTML converted when there is no text;
/// at most [`MAX_TEXT_BYTES`].
pub(crate) fn plain_text(message: &Message<'_>) -> String {
    let mut text = String::new();
    for part in message.text_body().filter_map(|part| part_as_text(&part)) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        let room = MAX_TEXT_BYTES.saturating_sub(text.len());
        text.push_str(truncate_at_char_boundary(&part, room));
        if text.len() >= MAX_TEXT_BYTES {
            break;
        }
    }
    text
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

/// Without table borders: mail uses tables for its layout, and their frames only clutter the text.
fn html_to_text(html: &str) -> String {
    html2text::config::plain()
        .no_table_borders()
        .string_from_read(bounded(html).as_bytes(), TEXT_WIDTH)
        .unwrap_or_default()
}

/// `html` cut off after [`MAX_HTML_BYTES`] (the HTML parsers repair the cut) and flattened
/// below the nesting limit, so converting or sanitising it stays fast.
pub(crate) fn bounded(html: &str) -> Cow<'_, str> {
    crate::nesting::limit_nesting(truncate_at_char_boundary(html, MAX_HTML_BYTES))
}

/// `text` cut off after as many bytes as the reader shows ([`MAX_TEXT_BYTES`]).
pub(crate) fn truncate_text(text: &str) -> &str {
    truncate_at_char_boundary(text, MAX_TEXT_BYTES)
}

fn truncate_at_char_boundary(text: &str, max_bytes: usize) -> &str {
    let end = (0..=max_bytes.min(text.len()))
        .rev()
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(0);
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_beyond_the_cap_is_not_converted() {
        let filler = "<p>filler</p>".repeat(MAX_HTML_BYTES / 13);
        let html = format!("<p>first</p>{filler}<p>beyond the cap</p>");

        let text = html_to_text(&html);

        assert!(text.contains("first"));
        assert!(!text.contains("beyond the cap"));
    }

    #[test]
    fn tables_are_converted_without_borders() {
        let empty = "<table><tr><td>&nbsp;</td><td><p>&nbsp;</p></td></tr></table>";
        let html = format!(
            "<p>Hi</p>{empty}<table><tr><td>Name</td><td>Price</td></tr>\
             <tr><td>Tea</td><td>3</td></tr></table><p>Bye</p>"
        );

        let text = html_to_text(&html);

        assert!(
            !text.contains(|character| ('\u{2500}'..='\u{257F}').contains(&character)),
            "{text}"
        );
        for row in [["Name", "Price"], ["Tea", "3"]] {
            assert!(
                text.lines().any(|line| line.split_whitespace().eq(row)),
                "{text}"
            );
        }
    }

    #[test]
    fn truncation_keeps_multibyte_characters_whole() {
        assert_eq!(truncate_at_char_boundary("aé", 2), "a");
        assert_eq!(truncate_at_char_boundary("aé", 3), "aé");
        assert_eq!(truncate_at_char_boundary("abc", 10), "abc");
    }

    #[test]
    fn a_huge_text_body_is_cut_off() {
        let body = "word ".repeat(MAX_TEXT_BYTES / 5 * 3);
        let raw = format!("Subject: big\r\nContent-Type: text/plain\r\n\r\n{body}\r\nTHE END\r\n");
        let message = mail_parser::MessageParser::default()
            .parse(raw.as_bytes())
            .expect("parsed");
        let text = plain_text(&message);
        assert!(text.len() <= MAX_TEXT_BYTES && text.len() > MAX_TEXT_BYTES / 2);
        assert!(text.starts_with("word word") && !text.contains("THE END"));
    }
}
