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
    if let Some(old) = old.filter(|old| !old.trim().is_empty())
        && let Some(at) = find_signature(body, old, position)
    {
        let block = signature_block(old);
        if let Some((swapped, _)) = replace_signature(body, at, &block, new) {
            return swapped;
        }
    }
    match new.and_then(|new| insert_signature(body, new, position)) {
        Some((signed, _)) => signed,
        None => body.to_owned(),
    }
}

/// `body` with the block of signature `text` put in where [`SignaturePosition`] puts it, and
/// where the block starts; nothing else in `body` changes but the empty lines around it. None
/// for an empty `text`.
pub fn insert_signature(
    body: &str,
    text: &str,
    position: SignaturePosition,
) -> Option<(String, usize)> {
    if text.trim().is_empty() {
        return None;
    }
    let block = signature_block(text);
    if body.trim().is_empty() {
        return Some((format!("\n\n{block}\n"), 2));
    }
    if let Some(at) = quote_start(body).filter(|_| position == SignaturePosition::AboveQuote) {
        let text = body[..at].trim_end_matches(['\n', '\r']);
        let quote = &body[at..];
        return Some(if text.trim().is_empty() {
            (format!("\n\n{block}\n\n{quote}"), 2)
        } else {
            (format!("{text}\n\n{block}\n\n{quote}"), text.len() + 2)
        });
    }
    let text = body.trim_end_matches(['\n', '\r']);
    Some((format!("{text}\n\n{block}\n"), text.len() + 2))
}

/// `body` with `block`, the signature block starting at `at`, replaced by the block of
/// signature `new` (and where that starts), or removed with the empty lines above it for None.
/// None if `block` does not stand at `at` as whole lines.
pub fn replace_signature(
    body: &str,
    at: usize,
    block: &str,
    new: Option<&str>,
) -> Option<(String, Option<usize>)> {
    if !is_block_at(body, at, block) {
        return None;
    }
    let end = at + block.len();
    Some(match new.filter(|new| !new.trim().is_empty()) {
        Some(new) => (
            format!("{}{}{}", &body[..at], signature_block(new), &body[end..]),
            Some(at),
        ),
        None => (
            format!("{}{}", body[..at].trim_end_matches('\n'), &body[end..]),
            None,
        ),
    })
}

/// Where the block of signature `text` starts in `body` as the message's own, looked for where
/// `position` puts it ([`swap_signature`] replaces that one).
pub fn signature_start(body: &str, text: &str, position: SignaturePosition) -> Option<usize> {
    find_signature(body, text, position)
}

/// The signature delimiter line `-- ` that starts a signature block.
const DELIMITER: &str = "-- ";

/// Where the delimiter lines (`-- `) of `body` start, front to back.
fn delimiters(body: &str) -> impl Iterator<Item = usize> + '_ {
    let mut offset = 0;
    body.split_inclusive('\n').filter_map(move |line| {
        let start = offset;
        offset += line.len();
        (line.trim_end_matches(['\n', '\r']) == DELIMITER).then_some(start)
    })
}

/// How many delimiter lines (`-- `) of `body` start before `at`: the number of the one at `at`.
pub fn delimiter_number(body: &str, at: usize) -> usize {
    delimiters(body).take_while(|&start| start < at).count()
}

/// Where delimiter line (`-- `) number `number` of `body` starts, counted from 0.
pub fn delimiter_start(body: &str, number: usize) -> Option<usize> {
    delimiters(body).nth(number)
}

/// Whether `block` stands in `body` at `at` as whole lines.
pub fn is_block_at(body: &str, at: usize, block: &str) -> bool {
    body.get(at..at + block.len()) == Some(block)
        && (at == 0 || body[..at].ends_with('\n'))
        && body[at + block.len()..]
            .chars()
            .next()
            .is_none_or(|next| next == '\n' || next == '\r')
}

/// Where the block of signature `text` starts in `body`, looked for where `position` puts it:
/// in an answer, before its quoted or forwarded mail ([`SignaturePosition::AboveQuote`]) or
/// ending it ([`SignaturePosition::BelowQuote`]); the last one in mail without a quote, which
/// gets it below everything (a copy the user pasted above it is their text). Only a whole
/// block counts, as whole lines: `Ada` is not the start of `Adam`. A copy inside the quoted or
/// forwarded mail is not the message's own.
fn find_signature(body: &str, text: &str, position: SignaturePosition) -> Option<usize> {
    let block = signature_block(text);
    let found = whole_blocks(body, &block);
    let Some(quote) = quote_start(body) else {
        return found.last();
    };
    match position {
        SignaturePosition::AboveQuote => found.take_while(|&at| at + block.len() <= quote).last(),
        SignaturePosition::BelowQuote => found
            .last()
            .filter(|&at| body[at + block.len()..].trim().is_empty()),
    }
}

/// Whether `body`, a draft opened again, surely carries the block of signature `text` as its
/// own ([`find_signature`]). Below a forward the block that ends the body may as well be the
/// forwarded mail's own, which is not to be touched: it counts only if the forwarded mail
/// ends with the same block right above it (the signature was added under it).
pub fn carries_signature(body: &str, text: &str, position: SignaturePosition) -> bool {
    let Some(at) = find_signature(body, text, position) else {
        return false;
    };
    match forward_start(body) {
        Some(forward) if at >= forward => {
            let above = body[..at].trim_end();
            let block = signature_block(text);
            above.len() >= forward
                && whole_blocks(above, &block).any(|start| start + block.len() == above.len())
        }
        _ => true,
    }
}

/// Where `block` starts in `body` as whole lines, front to back.
fn whole_blocks<'a>(body: &'a str, block: &'a str) -> impl Iterator<Item = usize> + 'a {
    body.match_indices(block)
        .map(|(at, _)| at)
        .filter(move |&at| is_block_at(body, at, block))
}

/// The forward's separator line.
const FORWARD_SEPARATOR: &str = "---------- Forwarded message ----------";

/// Where the forward's separator line starts.
fn forward_start(body: &str) -> Option<usize> {
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        if line.starts_with(FORWARD_SEPARATOR) {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// Where the quoted or forwarded mail of an answer starts: the attribution line above the
/// first quoted line, or the forward's separator line.
fn quote_start(body: &str) -> Option<usize> {
    let mut offset = 0;
    let mut previous: Option<(usize, &str)> = None;
    for line in body.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        if text.starts_with(FORWARD_SEPARATOR) {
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

    /// A forward carries the forwarded mail unquoted, the user's own signature included: that
    /// copy is the forwarded mail's, never the one to swap.
    #[test]
    fn a_forwarded_copy_of_the_signature_is_left_alone() {
        let forward = "\n\n---------- Forwarded message ----------\nFrom: Ada\n\nHi\n\n-- \nAda\n";
        let below = SignaturePosition::BelowQuote;
        let above = SignaturePosition::AboveQuote;
        // Signed below the forward: the block ending the body is swapped, not the copy.
        let signed = swap_signature(forward, None, Some("Ada"), below);
        assert_eq!(signed, format!("{forward}\n-- \nAda\n"));
        assert_eq!(
            swap_signature(&signed, Some("Ada"), Some("Bo"), below),
            format!("{forward}\n-- \nBo\n")
        );
        assert_eq!(swap_signature(&signed, Some("Ada"), None, below), forward);
        // Signed above it: the block before the separator is the one.
        let signed = swap_signature(forward, None, Some("Ada"), above);
        assert_eq!(
            swap_signature(&signed, Some("Ada"), Some("Bo"), above),
            format!("\n\n-- \nBo\n\n{}", forward.trim_start())
        );
        // Unsigned above, the copy below the separator is not the signature.
        assert_eq!(swap_signature(forward, Some("Ada"), None, above), forward);
        // Signed above, text typed under the forwarded copy does not move it.
        let typed = format!("{forward}\nP.S.\n");
        assert_eq!(swap_signature(&typed, Some("Ada"), None, below), typed);
    }

    #[test]
    fn an_opened_forward_carries_only_a_signature_that_is_surely_its_own() {
        let forward = "\n\n---------- Forwarded message ----------\nFrom: Ada\n\nHi\n\n-- \nAda\n";
        let below = SignaturePosition::BelowQuote;
        let above = SignaturePosition::AboveQuote;
        // The block ending an unsigned forward may be the forwarded mail's own.
        assert!(!carries_signature(forward, "Ada", below));
        assert!(!carries_signature(forward, "Ada", above));
        // Added under the forwarded copy, it is surely the draft's own.
        let signed = swap_signature(forward, None, Some("Ada"), below);
        assert!(carries_signature(&signed, "Ada", below));
        let signed = swap_signature(forward, None, Some("Ada"), above);
        assert!(carries_signature(&signed, "Ada", above));
        // In a reply the quote is marked, so a block under it is the reply's own.
        let reply = "\n\nOn Tue, Ann wrote:\n> Hi\n\n-- \nAda\n";
        assert!(carries_signature(reply, "Ada", below));
        assert!(!carries_signature(reply, "Ada", above));
        assert!(carries_signature("Hi\n\n-- \nAda\n", "Ada", above));
        assert!(!carries_signature("Hi\n\n-- \nAdam\n", "Ada", below));
    }

    #[test]
    fn only_a_whole_block_counts() {
        let body = "Hi\n\n-- \nAdam\n";
        assert_eq!(
            swap_signature(body, Some("Ada"), Some("Bo"), SignaturePosition::BelowQuote),
            "Hi\n\n-- \nAdam\n\n-- \nBo\n"
        );
        let below = SignaturePosition::BelowQuote;
        assert!(!carries_signature(body, "Ada", below));
        assert!(carries_signature(body, "Adam", below));
        assert!(carries_signature("-- \nAda", "Ada", below));
    }

    /// In mail without a quote the signature goes below everything: a copy of it the user
    /// pasted above is their text, not the one to swap.
    #[test]
    fn a_pasted_copy_above_the_signature_is_the_users_text() {
        let pasted = "My old mail:\n\n-- \nAda\n\nas you see";
        for position in [SignaturePosition::BelowQuote, SignaturePosition::AboveQuote] {
            let signed = swap_signature(pasted, None, Some("Ada"), position);
            assert_eq!(
                swap_signature(&signed, Some("Ada"), Some("Bo"), position),
                format!("{pasted}\n\n-- \nBo\n")
            );
            assert_eq!(
                swap_signature(&signed, Some("Ada"), None, position),
                format!("{pasted}\n")
            );
        }
    }

    /// Placing and replacing a block report where it starts; delimiter lines are numbered
    /// front to back, as a saved draft keeps the user's own block.
    #[test]
    fn blocks_are_placed_and_numbered() {
        let forward = "\n\n---------- Forwarded message ----------\nFrom: Ada\n\nHi\n\n-- \nAda\n";
        let below = SignaturePosition::BelowQuote;
        let (signed, at) = insert_signature(forward, "Bo", below).expect("placed");
        assert_eq!(signed, format!("{forward}\n-- \nBo\n"));
        assert!(is_block_at(&signed, at, "-- \nBo"));
        assert_eq!(delimiter_number(&signed, at), 1);
        assert_eq!(delimiter_start(&signed, 1), Some(at));
        assert_eq!(delimiter_start(&signed, 2), None);
        assert_eq!(insert_signature(forward, " \n", below), None);
        // Trailing spaces of the text stay; only line breaks make room for the block.
        assert_eq!(
            insert_signature("Hi  \n", "Bo", below),
            Some(("Hi  \n\n-- \nBo\n".to_owned(), 6))
        );
        let (above, at) =
            insert_signature(forward, "Bo", SignaturePosition::AboveQuote).expect("placed");
        assert_eq!(at, 2);
        assert_eq!(delimiter_number(&above, at), 0);
    }

    /// A block is replaced where it stands as whole lines, never elsewhere.
    #[test]
    fn blocks_are_replaced_only_where_they_stand() {
        let forward = "\n\n---------- Forwarded message ----------\nFrom: Ada\n\nHi\n\n-- \nAda\n";
        let signed = format!("{forward}\n-- \nBo\n");
        let at = 2;
        assert_eq!(
            replace_signature(&signed, at, "-- \nBo", Some("Cy")),
            None,
            "not there"
        );
        let at = delimiter_start(&signed, 1).expect("block");
        assert_eq!(
            replace_signature(&signed, at, "-- \nBo", Some("Cy")),
            Some((format!("{forward}\n-- \nCy\n"), Some(at)))
        );
        assert_eq!(
            replace_signature(&signed, at, "-- \nBo", None),
            Some((forward.to_owned(), None))
        );
        assert!(!is_block_at("-- \nBob", 0, "-- \nBo"));
        assert!(!is_block_at("x-- \nBo", 1, "-- \nBo"));
        assert!(is_block_at("-- \nBo\r\n", 0, "-- \nBo"));
    }
}
