//! Finds web and mail links in plain text, so the reader can make them clickable.

/// A piece of a text: plain, or a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Segment {
    Text(String),
    /// An `http://` or `https://` address.
    Web(String),
    /// A `mailto:` address.
    Mail(String),
}

const SCHEMES: [&str; 3] = ["https://", "http://", "mailto:"];

/// Punctuation that usually ends the sentence around a link rather than the link.
const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '\'', '"', '>'];

/// Splits `text` into plain parts and links. A link runs to the next whitespace or `<`, `>`,
/// `"`; trailing punctuation stays text.
pub(crate) fn segments(text: &str) -> Vec<Segment> {
    let mut result = Vec::new();
    let mut rest = text;
    while let Some(start) = next_link_start(rest) {
        let candidate = &rest[start..];
        let end = candidate
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '<' | '>' | '"')
            })
            .unwrap_or(candidate.len());
        let link = candidate[..end].trim_end_matches(TRAILING);
        let scheme_length = SCHEMES
            .iter()
            .find(|scheme| starts_with_ignoring_case(candidate, scheme))
            .map_or(0, |scheme| scheme.len());
        if link.len() <= scheme_length {
            // A scheme with nothing after it is text.
            let consumed = start + scheme_length.max(1);
            push_text(&mut result, &rest[..consumed]);
            rest = &rest[consumed..];
            continue;
        }
        let consumed = start + link.len();
        push_text(&mut result, &rest[..start]);
        result.push(if starts_with_ignoring_case(link, "mailto:") {
            Segment::Mail(link.to_owned())
        } else {
            Segment::Web(link.to_owned())
        });
        rest = &rest[consumed..];
    }
    push_text(&mut result, rest);
    result
}

fn starts_with_ignoring_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// The byte offset of the first scheme in `text`, matched case-insensitively.
fn next_link_start(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    SCHEMES.iter().filter_map(|scheme| lower.find(scheme)).min()
}

fn push_text(result: &mut Vec<Segment>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Segment::Text(previous)) = result.last_mut() {
        previous.push_str(text);
    } else {
        result.push(Segment::Text(text.to_owned()));
    }
}

/// A stretch of a plain text body: text to show, or a separator line to draw as a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Block<'a> {
    Text(&'a str),
    Rule,
}

/// Whether `line` is only one repeated horizontal separator character (spaces and invisible
/// characters between them allowed, so `- - - - -` counts). Box-drawing lines such as `──`
/// count at any length, as text never uses them; ASCII and dash lines need at least five, so
/// the signature delimiter `-- ` stays text. Table borders such as `+---+---+` or `├───┼───┤`
/// mix in junctions and stay text too.
fn is_separator_line(line: &str) -> bool {
    let mut characters = line
        .chars()
        .filter(|character| !character.is_whitespace() && !is_invisible(*character));
    let Some(first) = characters.next() else {
        return false;
    };
    let minimum = match first {
        '\u{2500}' | '\u{2501}' | '\u{2550}' | '\u{2504}' | '\u{2505}' | '\u{2508}'
        | '\u{2509}' | '\u{254C}' | '\u{254D}' => 1,
        '-' | '_' | '=' | '*' | '~' | '\u{2010}'..='\u{2015}' => 5,
        _ => return false,
    };
    let mut count = 1;
    characters.all(|character| {
        count += 1;
        character == first
    }) && count >= minimum
}

/// Zero-width and other invisible characters that newsletters scatter through their text.
fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{00AD}' | '\u{034F}' | '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}'
    )
}

/// Splits a plain text body for display; the stored text is untouched. Separator lines become
/// rules, and rules with only blank lines between them merge into one. A run of blank lines
/// shows as one, and blank lines at the start, the end and around a rule go.
pub(crate) fn blocks(text: &str) -> Vec<Block<'_>> {
    let mut result = Vec::new();
    // The text lines not yet pushed, as a range of `text`.
    let mut run: Option<(usize, usize)> = None;
    // Blank lines seen since the last text line: zero, one (kept in the run) or more.
    let mut blanks = 0;
    let mut position = 0;
    for line in text.split_inclusive('\n') {
        let (start, end) = (position, position + line.len());
        position = end;
        if is_separator_line(line) {
            push_run(&mut result, text, run.take());
            if result.last() != Some(&Block::Rule) {
                result.push(Block::Rule);
            }
            blanks = 0;
        } else if is_blank(line) {
            blanks += 1;
        } else {
            run = Some(match run {
                // No or one blank line since the last text line: the run goes on as it is.
                Some((run_start, _)) if blanks <= 1 => (run_start, end),
                // More: the run ends and one blank line stands for them all.
                Some(open) => {
                    push_run(&mut result, text, Some(open));
                    result.push(Block::Text("\n"));
                    (start, end)
                }
                // At the start or after a rule, blank lines before the text go.
                None => (start, end),
            });
            blanks = 0;
        }
    }
    push_run(&mut result, text, run);
    result
}

fn push_run<'a>(result: &mut Vec<Block<'a>>, text: &'a str, run: Option<(usize, usize)>) {
    if let Some((start, end)) = run {
        result.push(Block::Text(&text[start..end]));
    }
}

/// Whether `line` shows nothing: only whitespace and invisible characters.
fn is_blank(line: &str) -> bool {
    line.chars()
        .all(|character| character.is_whitespace() || is_invisible(character))
}

/// The address of a `mailto:` link, without the scheme and any `?subject=…` part.
pub(crate) fn mail_address(link: &str) -> &str {
    let address = link.get(7..).unwrap_or_default();
    address.split('?').next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Segment {
        Segment::Text(value.to_owned())
    }

    #[test]
    fn separator_lines_become_rules() {
        assert_eq!(
            blocks("Hi\n\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\nBye\n  =====  \n"),
            [
                Block::Text("Hi\n"),
                Block::Rule,
                Block::Text("Bye\n"),
                Block::Rule
            ]
        );
        assert_eq!(blocks("-----"), [Block::Rule]);
        assert_eq!(blocks("- - - - -\n* * * * *"), [Block::Rule]);
    }

    #[test]
    fn rules_with_only_blank_lines_between_merge() {
        assert_eq!(
            blocks("Hi\n-----\n\n  \n=====\nBye\n-----\nText\n-----\n"),
            [
                Block::Text("Hi\n"),
                Block::Rule,
                Block::Text("Bye\n"),
                Block::Rule,
                Block::Text("Text\n"),
                Block::Rule,
            ]
        );
    }

    #[test]
    fn short_box_drawing_lines_become_one_rule() {
        let text = "Hi\n\u{2500}\u{2500}\n\u{2500}\u{2500}\n\n\u{2500}\u{2500}\u{200B}\n \u{2500}\u{2500}\nBye\n";
        assert_eq!(
            blocks(text),
            [Block::Text("Hi\n"), Block::Rule, Block::Text("Bye\n")]
        );
        assert_eq!(blocks("--\n==\n"), [Block::Text("--\n==\n")]);
    }

    #[test]
    fn blank_line_runs_show_as_one() {
        assert_eq!(
            blocks("\n \nHi\n\nthere\n\n  \n\u{200B}\nBye\n\n\n"),
            [
                Block::Text("Hi\n\nthere\n"),
                Block::Text("\n"),
                Block::Text("Bye\n")
            ]
        );
        assert_eq!(
            blocks("Hi\n\n\n-----\n\n\nBye"),
            [Block::Text("Hi\n"), Block::Rule, Block::Text("Bye")]
        );
    }

    #[test]
    fn short_or_mixed_lines_stay_text() {
        for text in [
            "-- \nSignature",
            "----",
            "--- hello ---",
            "a-----",
            "+------+------+",
            "\u{251C}\u{2500}\u{2500}\u{2500}\u{2500}\u{253C}\u{2500}\u{2500}\u{2500}\u{2500}\u{2524}",
            "|-----|-----|",
            "=====+=====",
        ] {
            assert_eq!(blocks(text), [Block::Text(text)]);
        }
    }

    #[test]
    fn links_are_found_between_text() {
        assert_eq!(
            segments("See https://example.org/a?b=1, or (http://x.org).\nBye"),
            [
                text("See "),
                Segment::Web("https://example.org/a?b=1".to_owned()),
                text(", or ("),
                Segment::Web("http://x.org".to_owned()),
                text(").\nBye"),
            ]
        );
    }

    #[test]
    fn mail_links_and_footnotes() {
        assert_eq!(
            segments("[1]: <HTTPS://Example.org/x> mailto:ann@example.org?subject=Hi"),
            [
                text("[1]: <"),
                Segment::Web("HTTPS://Example.org/x".to_owned()),
                text("> "),
                Segment::Mail("mailto:ann@example.org?subject=Hi".to_owned()),
            ]
        );
        assert_eq!(
            mail_address("mailto:ann@example.org?subject=Hi"),
            "ann@example.org"
        );
    }

    #[test]
    fn plain_text_and_bare_schemes_stay_text() {
        assert_eq!(segments("no links here"), [text("no links here")]);
        assert_eq!(segments("try https:// later"), [text("try https:// later")]);
        assert_eq!(segments("mailto: nobody"), [text("mailto: nobody")]);
        assert_eq!(segments(""), []);
    }
}
