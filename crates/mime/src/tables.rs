//! The tables of the user's own Markdown.
//!
//! They carry their look as inline styles: a mail client shows no style sheet, and neither does
//! the reader's frame. The colours are plain greys that fit a light and a dark page, as the
//! recipient's client may show either. A table wider than the page scrolls in its wrapper.
//! The sanitiser keeps exactly these styles, and only in the user's own Markdown
//! ([`crate::sanitize::sanitize_own_markdown`]).

use pulldown_cmark::{Alignment, Event, Tag, TagEnd};

pub(crate) const WRAPPER_STYLE: &str = "overflow-x:auto;margin:1em 0";
/// `break-word`: the reader's `anywhere` would squeeze the columns to single letters before
/// the wrapper scrolls.
pub(crate) const TABLE_STYLE: &str = "border-collapse:collapse;overflow-wrap:break-word";
const CELL_STYLE: &str = "border:1px solid #b4bbc5;padding:6px 12px";
const HEADER_BACKGROUND: &str = "background-color:rgba(127,140,155,.16)";

const ALIGNMENTS: [Alignment; 4] = [
    Alignment::None,
    Alignment::Left,
    Alignment::Center,
    Alignment::Right,
];

/// The styles a header cell can have.
pub(crate) fn header_styles() -> [String; 4] {
    ALIGNMENTS.map(header_style)
}

/// The styles a body cell can have.
pub(crate) fn cell_styles() -> [String; 4] {
    ALIGNMENTS.map(cell_style)
}

fn header_style(alignment: Alignment) -> String {
    format!("{};{HEADER_BACKGROUND}", cell_style(alignment))
}

fn cell_style(alignment: Alignment) -> String {
    let side = match alignment {
        // Said for header cells, which browsers centre.
        Alignment::None | Alignment::Left => "left",
        Alignment::Center => "center",
        Alignment::Right => "right",
    };
    format!("{CELL_STYLE};text-align:{side}")
}

/// `events` with the tables written as styled HTML.
pub(crate) fn styled<'a>(
    events: impl Iterator<Item = Event<'a>>,
) -> impl Iterator<Item = Event<'a>> {
    let mut alignments = Vec::new();
    let mut column = 0_usize;
    let mut in_header = false;
    events.map(move |event| match event {
        Event::Start(Tag::Table(columns)) => {
            alignments = columns;
            let start = format!("<div style=\"{WRAPPER_STYLE}\"><table style=\"{TABLE_STYLE}\">\n");
            Event::Html(start.into())
        }
        Event::Start(Tag::TableHead) => {
            in_header = true;
            column = 0;
            Event::Html("<thead><tr>".into())
        }
        Event::Start(Tag::TableRow) => {
            column = 0;
            Event::Html("<tr>".into())
        }
        Event::Start(Tag::TableCell) => {
            let alignment = alignments.get(column).copied().unwrap_or(Alignment::None);
            column += 1;
            let cell = if in_header {
                format!("<th style=\"{}\">", header_style(alignment))
            } else {
                format!("<td style=\"{}\">", cell_style(alignment))
            };
            Event::Html(cell.into())
        }
        Event::End(TagEnd::TableCell) => {
            Event::Html(if in_header { "</th>" } else { "</td>" }.into())
        }
        Event::End(TagEnd::TableRow) => Event::Html("</tr>\n".into()),
        Event::End(TagEnd::TableHead) => {
            in_header = false;
            Event::Html("</tr></thead><tbody>\n".into())
        }
        Event::End(TagEnd::Table) => Event::Html("</tbody></table></div>\n".into()),
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::markdown_to_html;
    use crate::markdown::render_markdown;

    const HOURS: &str =
        "| Level | Lux | Note | Who |\n|:--|--:|:-:|---|\n| 2 | 340 | *ok* | Ada |\n";

    /// The table looks the same in the HTML part and in the reader, after the sanitiser.
    #[test]
    fn a_table_keeps_its_look_and_alignment() {
        for html in [markdown_to_html(HOURS), render_markdown(HOURS).0] {
            for part in [
                format!("<div style=\"{WRAPPER_STYLE}\"><table style=\"{TABLE_STYLE}\">"),
                format!("<th style=\"{}\">Level</th>", header_style(Alignment::Left)),
                format!("<th style=\"{}\">Lux</th>", header_style(Alignment::Right)),
                format!(
                    "<th style=\"{}\">Note</th>",
                    header_style(Alignment::Center)
                ),
                format!("<th style=\"{}\">Who</th>", header_style(Alignment::None)),
                format!("<td style=\"{}\">2</td>", cell_style(Alignment::Left)),
                format!("<td style=\"{}\">340</td>", cell_style(Alignment::Right)),
                format!(
                    "<td style=\"{}\"><em>ok</em></td>",
                    cell_style(Alignment::Center)
                ),
            ] {
                assert!(html.contains(&part), "{part} in {html}");
            }
        }
    }

    #[test]
    fn short_rows_are_filled_and_long_ones_cut() {
        let html = markdown_to_html("| a | b |\n|---|---|\n| 1 |\n| 1 | 2 | 3 |\n");
        assert_eq!(html.matches("<td ").count(), 4, "{html}");
        assert!(!html.contains(">3<"), "{html}");
    }

    #[test]
    fn scripts_and_handlers_in_a_cell_stay_text() {
        let (html, _) = render_markdown(
            "| <script>alert(1)</script> | b |\n|---|---|\n\
             | <img src=x onerror=alert(1)> | <td style=\"position:fixed\"> |\n\
             | [x](javascript:alert(1)) | <b onclick=\"alert(1)\">y</b> |\n",
        );
        for live in ["<script", "<img", "<b", "<td style=\"position", "href"] {
            assert!(!html.contains(live), "{live} in {html}");
        }
        assert!(html.contains("&lt;script&gt;alert(1)"), "{html}");
        assert_eq!(html.matches("<td ").count(), 4, "{html}");
    }

    /// Only a header with a delimiter row of as many columns starts a table (GFM).
    #[test]
    fn pipes_alone_make_no_table() {
        for text in [
            "Home | Work | Mobile\n",
            "a | b\nc | d\n",
            "ls | grep x\n\n--- | ---\n",
            "Name | Value\n------------\nx | y\n",
            "| a | b |\n|---|\n| 1 | 2 |\n",
            "```\n| a | b |\n|---|---|\n```\n",
        ] {
            let html = markdown_to_html(text);
            assert!(!html.contains("<table"), "{text}: {html}");
            assert!(html.contains('|'), "{html}");
        }
    }
}
