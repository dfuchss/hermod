//! Flattens HTML nested deeper than [`MAX_NESTING_DEPTH`] before html2text and ammonia see it.
//!
//! Both build the tree with html5ever, which (like html2text's renderer) takes time growing with
//! the square of the nesting depth and has no depth limit of its own: 26 000 nested `<div>`
//! (128 KiB) took 43 s in a debug build. No maintained crate limits the depth, so this is a
//! small linear scan: tags that would open an element below the limit are dropped together
//! with their end tags, their content stays. Real mail is far less deep, so it is returned
//! unchanged.
//!
//! The scan follows html5ever where an end tag closes elements: wherever it is unsure, it keeps
//! elements open, which only overestimates the depth (and flattens more than needed).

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

/// Elements an end tag of another element does not close across (html5ever's "scope"): the end
/// tag is ignored instead.
const SCOPE_BARRIERS: [&str; 16] = [
    "applet",
    "caption",
    "html",
    "table",
    "marquee",
    "object",
    "template",
    "mi",
    "mo",
    "mn",
    "ms",
    "mtext",
    "annotation-xml",
    "foreignobject",
    "desc",
    "title",
];

/// Formatting elements: their end tag runs the adoption agency, which keeps the depth when a
/// block element is open inside them.
const FORMATTING: [&str; 14] = [
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u",
];

/// The special elements that can be open (void and `NOT_NESTING` ones left out): an end tag of
/// an ordinary element does not close across them.
const SPECIAL: [&str; 62] = [
    "annotation-xml",
    "desc",
    "address",
    "applet",
    "article",
    "aside",
    "blockquote",
    "body",
    "button",
    "caption",
    "center",
    "details",
    "dir",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "html",
    "iframe",
    "listing",
    "main",
    "marquee",
    "menu",
    "nav",
    "noembed",
    "noframes",
    "noscript",
    "object",
    "ol",
    "plaintext",
    "pre",
    "script",
    "search",
    "section",
    "select",
    "style",
    "summary",
    "table",
    "template",
    "textarea",
    "title",
    "ul",
    "xmp",
    "mi",
    "mo",
    "mn",
    "ms",
    "mtext",
    "foreignobject",
];

/// Elements whose content html5ever reads as text up to their own end tag.
const RAW_TEXT: [&str; 9] = [
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
    "script",
    "style",
    "textarea",
    "title",
    "xmp",
];

const HEADINGS: [&str; 6] = ["h1", "h2", "h3", "h4", "h5", "h6"];

/// `html` with every element below [`MAX_NESTING_DEPTH`] unwrapped (tags dropped, content
/// kept); borrowed unchanged when it is not that deep.
pub(crate) fn limit_nesting(html: &str) -> Cow<'_, str> {
    let mut elements = OpenElements::default();
    let mut raw_text: Option<RawText> = None;
    let mut flattened: Option<String> = None;
    let mut copied_until = 0;
    let mut position = 0;
    loop {
        let limit = raw_text.as_ref().map_or(html.len(), |raw| raw.end);
        let Some(offset) = html[position..limit].find('<') else {
            match raw_text.take() {
                // At the raw text's end tag: it closes the element and what opened inside.
                Some(raw) if raw.end < html.len() => {
                    elements = raw.elements_before_end;
                    elements.names.pop();
                    position = tag_end(html, raw.end + 2);
                    continue;
                }
                _ => break,
            }
        };
        let tag_start = position + offset;
        let Some(tag) = Tag::parse(&html[..limit], tag_start) else {
            position = tag_start + 1;
            continue;
        };
        let Some(name) = tag
            .name
            .as_deref()
            .filter(|name| !NOT_NESTING.contains(name))
        else {
            // Comments and doctypes are skipped whole; inside raw text they are text.
            position = if tag.name.is_none() && raw_text.is_some() {
                tag_start + 1
            } else {
                tag.end
            };
            continue;
        };
        position = tag.end;
        let keep = if tag.closing {
            // Inside raw text an end tag is text; one that is markup elsewhere (in SVG) is
            // ignored, which keeps elements open.
            raw_text.is_some() || elements.close(name)
        } else if raw_text.is_none() && RAW_TEXT.contains(&name) {
            raw_text = Some(RawText::open(&mut elements, html, name, tag.end));
            true
        } else {
            elements.open(name)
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

/// The element names open at a point of the scan, and how many start tags below the limit were
/// dropped.
#[derive(Clone, Default)]
struct OpenElements {
    names: Vec<String>,
    dropped: usize,
}

impl OpenElements {
    /// Opens `name`; false if it is below the limit and its tag is dropped.
    fn open(&mut self, name: &str) -> bool {
        if self.names.len() < MAX_NESTING_DEPTH {
            self.names.push(name.to_owned());
            true
        } else {
            self.dropped += 1;
            false
        }
    }

    /// Closes what the end tag of `name` closes; false if its tag is dropped (it ends a dropped
    /// start tag).
    fn close(&mut self, name: &str) -> bool {
        if self.dropped > 0 {
            self.dropped -= 1;
            return false;
        }
        if let Some(index) = self.closed_from(name) {
            self.names.truncate(index);
        }
        true
    }

    /// The index of the element the end tag of `name` closes together with all above it; None
    /// if html5ever ignores it (or keeps the depth).
    fn closed_from(&self, name: &str) -> Option<usize> {
        let is = |set: &[&str], name: &str| set.contains(&name);
        if name == "html" || name == "body" {
            return None;
        }
        let ordinary = !is(&SPECIAL, name) && !is(&FORMATTING, name);
        for (index, open) in self.names.iter().enumerate().rev() {
            let matches = open == name || (is(&HEADINGS, name) && is(&HEADINGS, open.as_str()));
            if matches {
                let keeps_depth = is(&FORMATTING, name)
                    && self.names[index + 1..]
                        .iter()
                        .any(|above| is(&SPECIAL, above.as_str()));
                return (!keeps_depth).then_some(index);
            }
            let barrier = if ordinary {
                &SPECIAL[..]
            } else {
                &SCOPE_BARRIERS[..]
            };
            if is(barrier, open.as_str()) {
                return None;
            }
        }
        None
    }
}

/// An open raw text element (e.g. `<style>`).
struct RawText {
    /// Byte index of its end tag, or the end of the input.
    end: usize,
    /// The open elements just after it opened (it on top), restored at its end tag.
    elements_before_end: OpenElements,
}

impl RawText {
    /// Opens raw text element `name` whose content starts at `from`. It is kept even below the
    /// limit: dropping its tag would turn its text into markup.
    fn open(elements: &mut OpenElements, html: &str, name: &str, from: usize) -> Self {
        elements.names.push(name.to_owned());
        Self {
            end: raw_text_end(html, from, name),
            elements_before_end: elements.clone(),
        }
    }
}

/// Byte index of the end tag closing raw text element `name` whose content starts at `from`;
/// the end of `html` if there is none.
fn raw_text_end(html: &str, from: usize, name: &str) -> usize {
    if name == "plaintext" {
        return html.len();
    }
    if name == "script" {
        return script_end(html, from);
    }
    let mut position = from;
    while let Some(offset) = html[position..].find("</") {
        let start = position + offset;
        if is_tag_named(html, start + 2, name) {
            return start;
        }
        position = start + 2;
    }
    html.len()
}

/// Byte index of the `</script>` ending script content starting at `from`, following the
/// tokenizer's (double) escaped states that `<!--` and `<script` inside it enter.
fn script_end(html: &str, from: usize) -> usize {
    #[derive(PartialEq)]
    enum State {
        Data,
        Escaped,
        DoubleEscaped,
    }
    let bytes = html.as_bytes();
    let mut state = State::Data;
    let mut index = from;
    while index < bytes.len() {
        let rest = &bytes[index..];
        if state != State::Data && rest.starts_with(b">") && bytes[..index].ends_with(b"--") {
            state = State::Data;
        } else if state == State::Data && rest.starts_with(b"<!--") {
            state = State::Escaped;
            index += 4;
            continue;
        } else if rest.starts_with(b"</") && is_tag_named(html, index + 2, "script") {
            if state == State::DoubleEscaped {
                state = State::Escaped;
            } else {
                return index;
            }
        } else if state == State::Escaped
            && rest.starts_with(b"<")
            && is_tag_named(html, index + 1, "script")
        {
            state = State::DoubleEscaped;
        }
        index += 1;
    }
    bytes.len()
}

/// Whether a tag name `name` (any case) starts at `at`, followed by what ends a tag name.
fn is_tag_named(html: &str, at: usize, name: &str) -> bool {
    let bytes = html.as_bytes();
    let after = at + name.len();
    bytes
        .get(at..after)
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name.as_bytes()))
        && bytes
            .get(after)
            .is_some_and(|&byte| byte == b'/' || byte == b'>' || byte.is_ascii_whitespace())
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
        if rest.starts_with("!--") {
            return Some(Self {
                name: None,
                closing: false,
                end: comment_end(html, start + 4),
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

/// Byte index just after the comment whose content starts at `from`: html5ever ends it at
/// `-->` or `--!>`, and an empty one already at `<!-->` or `<!--->`.
fn comment_end(html: &str, from: usize) -> usize {
    let content = &html[from..];
    if content.starts_with('>') {
        return from + 1;
    }
    if content.starts_with("->") {
        return from + 2;
    }
    content
        .match_indices("--")
        .find_map(|(offset, _)| {
            let after = &content[offset + 2..];
            if after.starts_with('>') {
                Some(from + offset + 3)
            } else if after.starts_with("!>") {
                Some(from + offset + 4)
            } else {
                None
            }
        })
        .unwrap_or(html.len())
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
    fn comments_end_where_html5ever_ends_them() {
        for unit in ["<!--><div>", "<!---><div>", "<!-- x --!><div>"] {
            let html = unit.repeat(MAX_NESTING_DEPTH * 2);
            assert!(matches!(limit_nesting(&html), Cow::Owned(_)), "{unit}");
        }
        assert!(matches!(
            limit_nesting("<!-- <div> -- --><div></div>"),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn end_tags_html5ever_ignores_keep_elements_open() {
        for unit in [
            "<div><table><td></div>",
            "<span><div></span>",
            "<h1><div><h2></h1>",
            "<b><div></b>",
            "<div><style></div></style>",
            "<div><script><!--<script></script></div></script>",
            "<textarea><!--</textarea><div>",
        ] {
            let html = unit.repeat(MAX_NESTING_DEPTH * 2);
            assert!(matches!(limit_nesting(&html), Cow::Owned(_)), "{unit}");
        }
    }

    #[test]
    fn raw_text_tags_are_never_dropped() {
        let html = format!(
            "{}<style>a{{}}</style>x",
            "<div>".repeat(MAX_NESTING_DEPTH + 1)
        );
        assert_eq!(
            limit_nesting(&html),
            format!("{}<style>a{{}}</style>x", "<div>".repeat(MAX_NESTING_DEPTH))
        );
    }

    #[test]
    fn unterminated_markup_ends_the_scan() {
        assert_eq!(limit_nesting("a <div class=\"x"), "a <div class=\"x");
        assert_eq!(limit_nesting("a <!-- b"), "a <!-- b");
    }
}
