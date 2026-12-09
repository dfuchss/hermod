//! Flattens HTML nested deeper than [`MAX_NESTING_DEPTH`] before html2text and ammonia see it.
//!
//! Both build the tree with html5ever, which (like html2text's renderer) takes time growing with
//! the square of the nesting depth and has no depth limit of its own: 26 000 nested `<div>`
//! (128 KiB) took 43 s in a debug build. No maintained crate limits the depth, so this is a
//! small linear scan: tags that would open an element below the limit are dropped together
//! with their end tags, their content stays. Real mail is far less deep, so it is returned
//! unchanged.

use std::borrow::Cow;

/// Deeper than any real mail, shallow enough that html5ever and html2text stay fast.
const MAX_NESTING_DEPTH: usize = 64;

/// Elements that never add depth: void elements, and those whose start tag closes an open one
/// of their kind (their end tag is optional, so counting them would overestimate).
const NOT_NESTING: [&str; 28] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr", "p", "li", "dt", "dd", "option", "optgroup", "tr", "td", "th", "thead", "tbody",
    "tfoot", "colgroup", "rt", "rp",
];

/// `html` with every element below [`MAX_NESTING_DEPTH`] unwrapped (tags dropped, content
/// kept); borrowed unchanged when it is not that deep.
pub(crate) fn limit_nesting(html: &str) -> Cow<'_, str> {
    let mut open_elements: Vec<String> = Vec::new();
    let mut dropped_open_tags = 0_usize;
    let mut flattened: Option<String> = None;
    let mut copied_until = 0;
    let mut position = 0;
    while let Some(offset) = html[position..].find('<') {
        let tag_start = position + offset;
        let Some(tag) = Tag::parse(html, tag_start) else {
            position = tag_start + 1;
            continue;
        };
        position = tag.end;
        let Some(name) = tag
            .name
            .filter(|name| !NOT_NESTING.contains(&name.as_str()))
        else {
            continue;
        };
        let keep = if tag.closing {
            if dropped_open_tags > 0 {
                dropped_open_tags -= 1;
                false
            } else {
                if let Some(index) = open_elements.iter().rposition(|open| *open == name) {
                    open_elements.truncate(index);
                }
                true
            }
        } else if open_elements.len() < MAX_NESTING_DEPTH {
            open_elements.push(name);
            true
        } else {
            dropped_open_tags += 1;
            false
        };
        if !keep {
            let output = flattened.get_or_insert_with(|| String::with_capacity(html.len()));
            output.push_str(&html[copied_until..tag_start]);
            copied_until = tag.end;
        }
    }
    match flattened {
        None => Cow::Borrowed(html),
        Some(mut output) => {
            output.push_str(&html[copied_until..]);
            Cow::Owned(output)
        }
    }
}

/// A tag, comment or other markup starting at a `<`.
struct Tag {
    /// Lowercase element name; None for comments, doctypes and processing instructions.
    name: Option<String>,
    closing: bool,
    /// Byte index just after the markup.
    end: usize,
}

impl Tag {
    /// The markup at `start` (a `<`); None if the `<` is plain text.
    fn parse(html: &str, start: usize) -> Option<Self> {
        let rest = &html[start + 1..];
        if let Some(comment) = rest.strip_prefix("!--") {
            let end = comment
                .find("-->")
                .map_or(html.len(), |offset| start + 4 + offset + 3);
            return Some(Self {
                name: None,
                closing: false,
                end,
            });
        }
        if rest.starts_with(['!', '?']) {
            let end = rest
                .find('>')
                .map_or(html.len(), |offset| start + 1 + offset + 1);
            return Some(Self {
                name: None,
                closing: false,
                end,
            });
        }
        let (closing, name_start) = match rest.strip_prefix('/') {
            Some(after_slash) => (true, after_slash),
            None => (false, rest),
        };
        if !name_start.starts_with(|character: char| character.is_ascii_alphabetic()) {
            return None;
        }
        let name_length = name_start
            .find(|character: char| !(character.is_ascii_alphanumeric() || character == '-'))
            .unwrap_or(name_start.len());
        let name_offset = html.len() - name_start.len();
        let end = tag_end(html, name_offset + name_length);
        Some(Self {
            name: Some(name_start[..name_length].to_ascii_lowercase()),
            closing,
            end,
        })
    }
}

/// Byte index just after the `>` closing the tag whose attributes start at `from`; quoted
/// attribute values may contain `>`.
fn tag_end(html: &str, from: usize) -> usize {
    let bytes = html.as_bytes();
    let mut index = from;
    let mut after_equals = false;
    while index < bytes.len() {
        match bytes[index] {
            b'>' => return index + 1,
            quote @ (b'"' | b'\'') if after_equals => {
                index = bytes[index + 1..]
                    .iter()
                    .position(|&byte| byte == quote)
                    .map_or(bytes.len(), |offset| index + 1 + offset);
                after_equals = false;
            }
            b'=' => after_equals = true,
            byte if byte.is_ascii_whitespace() => {}
            _ => after_equals = false,
        }
        index += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shallow_html_is_borrowed_unchanged() {
        let html = r#"<div class="a>b"><p>one<p>two<br><!-- <div> --><ul><li>x</ul> 1 < 2</div>"#;
        assert!(matches!(limit_nesting(html), Cow::Borrowed(text) if text == html));
    }

    #[test]
    fn elements_below_the_limit_are_unwrapped_with_their_content_kept() {
        let depth = MAX_NESTING_DEPTH + 10;
        let html = format!(
            "{}deepest{}<p>after",
            "<div>".repeat(depth),
            "</div>".repeat(depth)
        );

        let flattened = limit_nesting(&html);

        assert_eq!(
            flattened,
            format!(
                "{}deepest{}<p>after",
                "<div>".repeat(MAX_NESTING_DEPTH),
                "</div>".repeat(MAX_NESTING_DEPTH)
            )
        );
    }

    #[test]
    fn end_tags_close_back_to_their_element() {
        // The unclosed <span> is closed by </div>, so the depth does not creep up.
        let html = "<div><span>x</div>".repeat(MAX_NESTING_DEPTH * 2);
        assert!(matches!(limit_nesting(&html), Cow::Borrowed(_)));
    }

    #[test]
    fn unterminated_markup_ends_the_scan() {
        assert_eq!(limit_nesting("a <div class=\"x"), "a <div class=\"x");
        assert_eq!(limit_nesting("a <!-- b"), "a <!-- b");
    }
}
