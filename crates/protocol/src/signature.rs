//! Named plain-text signatures and how they go into a message: as Markdown that renders as the
//! text itself, under the `-- ` delimiter. The backend (replies and forwards) and the compose
//! window (new mail, the picker) place them the same way, so either finds the other's block.

use crate::SignaturePosition;
use serde::{Deserialize, Serialize};

/// A named signature (`[[signature]]` of the accounts file). Plain text: it is escaped when it
/// goes into a message, never read as Markdown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    /// Stable id the identities refer to; empty for a new one (the backend gives it one).
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub text: String,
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

/// Plain text lines as Markdown that renders as those lines: [`literal_markdown`] for what is
/// inline, the markers that would start a heading, a quote, a list, a rule or a table escaped,
/// and a hard break (two spaces) ending each line followed by another, so the HTML part keeps
/// the lines apart.
pub fn plain_text_markdown(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|line| escape_block_start(&literal_markdown(line)))
        .collect();
    let mut out = String::with_capacity(text.len() + lines.len() * 3);
    for (index, line) in lines.iter().enumerate() {
        out.push_str(line);
        if let Some(next) = lines.get(index + 1) {
            if !line.trim().is_empty() && !next.trim().is_empty() {
                out.push_str("  ");
            }
            out.push('\n');
        }
    }
    out
}

/// `line` (already escaped inline) with a block marker at its start escaped.
fn escape_block_start(line: &str) -> String {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return line.to_owned();
    }
    let (lead, rest) = line.split_at(indent);
    if is_table_delimiter(rest) {
        return format!("{lead}{}", rest.replace('|', "\\|"));
    }
    match marker_at(rest) {
        Some(at) => format!("{lead}{}\\{}", &rest[..at], &rest[at..]),
        None => line.to_owned(),
    }
}

/// Where the character that makes `rest` (a line without its indent) a heading, quote, list
/// item, rule or setext underline is; None for a line that starts none.
fn marker_at(rest: &str) -> Option<usize> {
    let first = rest.chars().next()?;
    let spaced = |after: &str| after.is_empty() || after.starts_with([' ', '\t']);
    let only = |marker: char| rest.trim_end().chars().all(|c| c == marker);
    match first {
        '#' => {
            let hashes = rest.len() - rest.trim_start_matches('#').len();
            (hashes <= 6 && spaced(&rest[hashes..])).then_some(0)
        }
        '>' => Some(0),
        '-' | '+' => (spaced(&rest[1..]) || only(first)).then_some(0),
        '=' => only('=').then_some(0),
        _ if first.is_ascii_digit() => {
            let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let after = &rest[digits..];
            (digits <= 9 && after.starts_with(['.', ')']) && spaced(&after[1..])).then_some(digits)
        }
        _ => None,
    }
}

/// Whether `line` could be the delimiter row of a table (`|---|:--:|`).
fn is_table_delimiter(line: &str) -> bool {
    line.contains('|')
        && line.contains('-')
        && line
            .chars()
            .all(|c| matches!(c, '|' | ':' | '-' | ' ' | '\t'))
}

/// The block a signature makes in a message: the `-- ` delimiter line and the text, as
/// Markdown that renders as the text ([`plain_text_markdown`]).
pub fn signature_block(text: &str) -> String {
    format!("-- \n{}", plain_text_markdown(text.trim_end()))
}

/// `body` with the signature block of `old` replaced by that of `new` in place, or removed for
/// None; the user's text stays as it is. Without the old block in it, a new one goes where
/// [`SignaturePosition`] puts it: below everything, or above the quoted or forwarded mail of an
/// answer. A new message (an empty body) gets it after two empty lines for the text.
pub fn swap_signature(
    body: &str,
    old: Option<&str>,
    new: Option<&str>,
    position: SignaturePosition,
) -> String {
    let new = new
        .filter(|new| !new.trim().is_empty())
        .map(signature_block);
    if let Some(old) = old
        .filter(|old| !old.trim().is_empty())
        .map(signature_block)
        && let Some(at) = find_block(body, &old)
    {
        let end = at + old.len();
        return match new {
            Some(new) => format!("{}{new}{}", &body[..at], &body[end..]),
            None => format!("{}{}", body[..at].trim_end_matches('\n'), &body[end..]),
        };
    }
    let Some(block) = new else {
        return body.to_owned();
    };
    if body.trim().is_empty() {
        return format!("\n\n{block}\n");
    }
    match quote_start(body).filter(|_| position == SignaturePosition::AboveQuote) {
        Some(at) => {
            let text = body[..at].trim_end_matches(['\n', '\r']);
            let quote = &body[at..];
            if text.trim().is_empty() {
                format!("\n\n{block}\n\n{quote}")
            } else {
                format!("{text}\n\n{block}\n\n{quote}")
            }
        }
        None => format!("{}\n\n{block}\n", body.trim_end()),
    }
}

/// Where `block` starts in `body` as whole lines.
fn find_block(body: &str, block: &str) -> Option<usize> {
    whole_blocks(body, block).next()
}

/// Whether `body` carries the block of signature `text`, as whole lines: `Ada` is not the
/// start of `Adam`.
pub fn carries_signature(body: &str, text: &str) -> bool {
    find_block(body, &signature_block(text)).is_some()
}

/// Where `block` starts in `body` as whole lines, front to back.
fn whole_blocks<'a>(body: &'a str, block: &'a str) -> impl Iterator<Item = usize> + 'a {
    body.match_indices(block)
        .map(|(at, _)| at)
        .filter(move |&at| {
            let starts_line = at == 0 || body[..at].ends_with('\n');
            let rest = &body[at + block.len()..];
            starts_line && (rest.is_empty() || rest.starts_with(['\n', '\r']))
        })
}

/// Where the quoted or forwarded mail of an answer starts: the attribution line above the
/// first quoted line, or the forward's separator line.
fn quote_start(body: &str) -> Option<usize> {
    let mut offset = 0;
    let mut previous: Option<(usize, &str)> = None;
    for line in body.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        if text.starts_with("---------- Forwarded message ----------") {
            return Some(offset);
        }
        if text.starts_with('>') {
            return Some(match previous {
                Some((start, attribution)) if attribution.trim_end().ends_with(':') => start,
                _ => offset,
            });
        }
        previous = Some((offset, text));
        offset += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The escaping keeps everyday text readable in the plain text part.
    #[test]
    fn literal_markdown_leaves_everyday_text_alone() {
        let text = "Ann <ann@example.org>, C:\\dir\\file, snake_case, Tom & Jerry, 3 < 4 > 2";
        assert_eq!(literal_markdown(text), text);
        assert_eq!(literal_markdown("[1] *x*"), "\\[1] \\*x\\*");
    }

    #[test]
    fn block_markers_are_escaped_and_lines_kept_apart() {
        let text = "# Ada\n> quote\n- item\n+ item\n1. first\n2) second\n---\n===\n|-|-|\nAda **Lovelace**";
        assert_eq!(
            plain_text_markdown(text),
            "\\# Ada  \n\\> quote  \n\\- item  \n\\+ item  \n1\\. first  \n2\\) second  \n\
             \\---  \n\\===  \n\\|-\\|-\\|  \nAda \\*\\*Lovelace\\*\\*"
        );
    }

    #[test]
    fn everyday_signature_lines_stay_as_they_are() {
        let text = "Ada Lovelace\n#analytics · 2026\n-Ada\n1984 was a year\n\nwww.example.org";
        assert_eq!(
            plain_text_markdown(text),
            "Ada Lovelace  \n#analytics · 2026  \n-Ada  \n1984 was a year\n\nwww.example.org"
        );
    }

    #[test]
    fn a_new_message_gets_the_signature_after_room_for_the_text() {
        let body = swap_signature("", None, Some("Ada\n"), SignaturePosition::BelowQuote);
        assert_eq!(body, "\n\n-- \nAda\n");
        let body = swap_signature("Hi Bob", None, Some("Ada"), SignaturePosition::AboveQuote);
        assert_eq!(body, "Hi Bob\n\n-- \nAda\n");
    }

    #[test]
    fn the_signature_is_swapped_in_place_and_the_text_kept() {
        let typed = "Hi Bob\n\n-- \nAda  \nExample Ltd\n\nP.S. see you";
        let swapped = swap_signature(
            typed,
            Some("Ada\nExample Ltd"),
            Some("Sales team"),
            SignaturePosition::BelowQuote,
        );
        assert_eq!(swapped, "Hi Bob\n\n-- \nSales team\n\nP.S. see you");
        let removed = swap_signature(
            typed,
            Some("Ada\nExample Ltd"),
            None,
            SignaturePosition::BelowQuote,
        );
        assert_eq!(removed, "Hi Bob\n\nP.S. see you");
        // A block edited by the user is not theirs to lose: the new one is added instead.
        let edited = "Hi\n\n-- \nAda (edited)\n";
        assert_eq!(
            swap_signature(edited, Some("Ada"), None, SignaturePosition::BelowQuote),
            edited
        );
    }

    #[test]
    fn answers_get_the_signature_where_the_setting_puts_it() {
        let reply = "\n\nOn Tue, Ann wrote:\n> Hi\n";
        assert_eq!(
            swap_signature(reply, None, Some("Ada"), SignaturePosition::BelowQuote),
            "\n\nOn Tue, Ann wrote:\n> Hi\n\n-- \nAda\n"
        );
        assert_eq!(
            swap_signature(reply, None, Some("Ada"), SignaturePosition::AboveQuote),
            "\n\n-- \nAda\n\nOn Tue, Ann wrote:\n> Hi\n"
        );
        let answered = "Thanks!\n\nOn Tue, Ann wrote:\n> Hi\n";
        assert_eq!(
            swap_signature(answered, None, Some("Ada"), SignaturePosition::AboveQuote),
            "Thanks!\n\n-- \nAda\n\nOn Tue, Ann wrote:\n> Hi\n"
        );
        let forward = "\n\n---------- Forwarded message ----------\nFrom: Ann\n\nHi\n";
        assert_eq!(
            swap_signature(forward, None, Some("Ada"), SignaturePosition::AboveQuote),
            "\n\n-- \nAda\n\n---------- Forwarded message ----------\nFrom: Ann\n\nHi\n"
        );
        // Swapped above the quote, the quote stays.
        let signed = swap_signature(reply, None, Some("Ada"), SignaturePosition::AboveQuote);
        assert_eq!(
            swap_signature(
                &signed,
                Some("Ada"),
                Some("Bo"),
                SignaturePosition::AboveQuote
            ),
            "\n\n-- \nBo\n\nOn Tue, Ann wrote:\n> Hi\n"
        );
    }

    #[test]
    fn only_a_whole_block_counts() {
        let body = "Hi\n\n-- \nAdam\n";
        assert_eq!(
            swap_signature(body, Some("Ada"), Some("Bo"), SignaturePosition::BelowQuote),
            "Hi\n\n-- \nAdam\n\n-- \nBo\n"
        );
        assert!(!carries_signature(body, "Ada"));
        assert!(carries_signature(body, "Adam"));
        assert!(carries_signature("-- \nAda", "Ada"));
    }
}
