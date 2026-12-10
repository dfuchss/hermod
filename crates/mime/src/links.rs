//! Routing the links of sanitised HTML: the app turns every `href` into an address of its own
//! that asks the user before anything opens, and needs the text the link shows for that (a
//! link whose text is one address and whose target another is a phishing sign).
//!
//! This works on the output of [`crate::DisplayMessage::sanitized_html`] only, which html5ever
//! serialised: tags and attribute names in lowercase, every attribute value in double quotes
//! with `"` and `&` escaped, `<` and `>` escaped in text, comments and scripts gone, and links
//! never nested.

/// The longest link text handed to the router, in characters.
const MAX_TEXT_CHARS: usize = 300;

/// `html` with the `href` of each link replaced by `route(href, text)`, `text` being what the
/// link shows (entities decoded, tags left out, whitespace collapsed); a link `route` refuses
/// (None) loses its `href`.
pub fn route_links(html: &str, route: impl Fn(&str, &str) -> Option<String>) -> String {
    let mut routed = String::with_capacity(html.len() + html.len() / 4);
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        routed.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = tag_end(rest) else {
            break;
        };
        let (tag, after) = rest.split_at(end);
        rest = after;
        match anchor_attributes(tag) {
            Some(attributes) => {
                let text = link_text(rest);
                routed.push_str(&anchor_tag(attributes, |href| route(href, &text)));
            }
            None => routed.push_str(tag),
        }
    }
    routed.push_str(rest);
    routed
}

/// The length of the tag (or comment) `text` starts with, up to and including its `>`.
pub(crate) fn tag_end(text: &str) -> Option<usize> {
    if text.starts_with("<!--") {
        return text.find("-->").map(|end| end + 3);
    }
    let mut quoted = false;
    for (index, character) in text.char_indices().skip(1) {
        match character {
            '"' => quoted = !quoted,
            '>' if !quoted => return Some(index + 1),
            _ => {}
        }
    }
    None
}

/// The attributes (name and raw value) of `tag` if it is an `<a>` start tag.
fn anchor_attributes(tag: &str) -> Option<Vec<(&str, &str)>> {
    let inner = tag.strip_prefix("<a")?.strip_suffix('>')?;
    let inner = inner.strip_suffix('/').unwrap_or(inner);
    if !(inner.is_empty() || inner.starts_with(' ')) {
        return None;
    }
    let mut attributes = Vec::new();
    let mut rest = inner.trim_start();
    while !rest.is_empty() {
        let name_end = rest.find(['=', ' ']).unwrap_or(rest.len());
        let name = &rest[..name_end];
        rest = &rest[name_end..];
        let value = match rest.strip_prefix("=\"") {
            Some(quoted) => {
                let value_end = quoted.find('"')?;
                rest = &quoted[value_end + 1..];
                &quoted[..value_end]
            }
            None => "",
        };
        attributes.push((name, value));
        rest = rest.trim_start();
    }
    Some(attributes)
}

/// The start tag of a link with `attributes`, its `href` routed.
fn anchor_tag(attributes: Vec<(&str, &str)>, route: impl Fn(&str) -> Option<String>) -> String {
    let mut tag = String::from("<a");
    for (name, value) in attributes {
        let routed;
        let value = if name == "href" {
            match route(&unescape(value)) {
                Some(target) => {
                    routed = escape_attribute(&target);
                    routed.as_str()
                }
                None => continue,
            }
        } else {
            value
        };
        tag.push(' ');
        tag.push_str(name);
        tag.push_str("=\"");
        tag.push_str(value);
        tag.push('"');
    }
    tag.push('>');
    tag
}

/// The text of the link whose content `html` starts with: up to its `</a>`, tags left out.
fn link_text(html: &str) -> String {
    let mut text = String::new();
    let mut rest = html;
    loop {
        let start = rest.find('<').unwrap_or(rest.len());
        text.push_str(&rest[..start]);
        rest = &rest[start..];
        if rest.is_empty() || rest.starts_with("</a>") || text.len() > MAX_TEXT_CHARS * 8 {
            break;
        }
        match tag_end(rest) {
            Some(end) => rest = &rest[end..],
            None => break,
        }
    }
    let text = unescape(&text);
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(MAX_TEXT_CHARS).collect()
}

/// Text or an attribute value as html5ever escapes them, back as written.
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&nbsp;", "\u{a0}")
        .replace("&amp;", "&")
}

fn escape_attribute(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routed(html: &str) -> String {
        route_links(html, |href, text| {
            (!href.starts_with("mailto:")).then(|| format!("route:{href}|{text}"))
        })
    }

    #[test]
    fn each_link_is_routed_with_its_text() {
        assert_eq!(
            routed(
                r#"<p>See <a href="https://a.example/?x=1&amp;y=2" rel="noopener noreferrer">the <b>A&amp;B</b>
                 site</a> now</p>"#
            ),
            r#"<p>See <a href="route:https://a.example/?x=1&amp;y=2|the A&amp;B site" rel="noopener noreferrer">the <b>A&amp;B</b>
                 site</a> now</p>"#
        );
        // Refused: the link stays, without a target.
        assert_eq!(
            routed(r#"<a href="mailto:a@example.org">mail</a>"#),
            "<a>mail</a>"
        );
        assert_eq!(
            routed("<abbr>x</abbr><a>no href</a>"),
            "<abbr>x</abbr><a>no href</a>"
        );
    }

    #[test]
    fn markup_inside_attribute_values_is_not_a_link() {
        let html = r#"<span title="<a href=&quot;https://evil.example/&quot;>">x</span><a title="x href=" href="https://real.example/">y</a>"#;
        assert_eq!(
            routed(html),
            r#"<span title="<a href=&quot;https://evil.example/&quot;>">x</span><a title="x href=" href="route:https://real.example/|y">y</a>"#
        );
    }

    #[test]
    fn a_quote_in_the_target_cannot_break_out() {
        let html = r#"<a href="https://a.example/">x</a>"#;
        let out = route_links(html, |_, _| Some(r#"x" onclick="alert(1)"#.to_owned()));
        assert_eq!(out, r#"<a href="x&quot; onclick=&quot;alert(1)">x</a>"#);
    }

    #[test]
    fn the_text_is_bounded() {
        let long = "w".repeat(MAX_TEXT_CHARS * 20);
        let html = format!(r#"<a href="https://a.example/">{long}</a>"#);
        let out = route_links(&html, |_, text| Some(text.len().to_string()));
        assert!(
            out.starts_with(&format!(r#"<a href="{MAX_TEXT_CHARS}">"#)),
            "{out:.80}"
        );
    }

    #[test]
    fn broken_input_is_kept_as_it_is() {
        assert_eq!(routed("a < b"), "a < b");
        assert_eq!(routed(r#"<a href="x"#), r#"<a href="x"#);
    }
}
