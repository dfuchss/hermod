//! Fuzz-style tests: random and mutated bytes must never panic the parser.

use hermod_mime::{display, index_fields};
use proptest::prelude::*;

const SEEDS: [&str; 6] = [
    "plain",
    "alternative",
    "attachment",
    "pgp_mime",
    "pgp_nested",
    "broken",
];

fn seed(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/corpus/{name}.eml",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("corpus file")
}

proptest! {
    #[test]
    fn random_bytes_do_not_panic(raw in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let _ = index_fields(&raw);
        let _ = display(&raw);
    }

    #[test]
    fn mutated_corpus_does_not_panic(
        name in proptest::sample::select(SEEDS.to_vec()),
        edits in proptest::collection::vec((any::<usize>(), any::<u8>()), 0..32),
        cut in any::<usize>(),
    ) {
        let mut raw = seed(name);
        for (position, byte) in edits {
            let len = raw.len();
            raw[position % len] = byte;
        }
        raw.truncate(cut % (raw.len() + 1));
        let _ = index_fields(&raw);
        let _ = display(&raw);
    }
}

/// HTML is cut off at 128 KiB before ammonia sees it too: like html2text, its time grows with
/// the square of the nesting depth, so hostile mail must not reach it whole.
#[test]
fn html_beyond_the_cap_is_not_sanitised() {
    let filler = "<p>filler</p>".repeat(128 * 1024 / 13);
    let raw = format!(
        "From: a@example.org\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
         <p>first</p>{filler}<p>beyond the cap</p>\r\n"
    );
    let sanitized = display(raw.as_bytes())
        .sanitized_html
        .expect("an HTML body");
    assert!(sanitized.contains("first"));
    assert!(!sanitized.contains("beyond the cap"));
}

/// Hostile HTML nested as deep as the 128 KiB cap allows (with room for the text after it), in the shapes html5ever and
/// html2text handle worst: plain blocks, inline formatting, lists and tables.
fn deeply_nested_mails() -> Vec<(&'static str, String)> {
    let shapes = [
        ("div", "<div>"),
        ("bold", "<b>"),
        ("list", "<ul><li>"),
        ("table", "<table><tr><td>"),
        ("blockquote", "<blockquote>x"),
        // Markup where a naive scan sees the elements closed or hidden while html5ever nests
        // them: comment endings, end tags it ignores, end tags inside raw text.
        ("empty comment", "<!--><div>"),
        ("bang comment end", "<!-- --!><div>"),
        ("table scope", "<div><table><td></div>"),
        ("ordinary end tag", "<span><div></span>"),
        ("heading end tag", "<h1><div><h2></h1>"),
        ("formatting end tag", "<b><div></b>"),
        ("raw text", "<div><style></div></style>"),
        (
            "escaped script",
            "<div><script><!--<script></script></div></script>",
        ),
    ];
    shapes
        .into_iter()
        .map(|(name, opening)| {
            let nested = opening.repeat(120 * 1024 / opening.len());
            let raw = format!(
                "From: a@example.org\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
                 <p>first</p>{nested}deepest\r\n"
            );
            (name, raw)
        })
        .collect()
}

/// Display (text and sanitised HTML) of the deepest HTML stays fast even in a debug build.
#[test]
fn deeply_nested_html_is_displayed_quickly() {
    for (shape, raw) in deeply_nested_mails() {
        let started = std::time::Instant::now();
        let shown = display(raw.as_bytes());
        let index = index_fields(raw.as_bytes());
        let elapsed = started.elapsed();
        eprintln!("{shape}: {elapsed:?}");
        assert!(shown.body_text.contains("first"), "{shape}");
        assert!(index.body_text.contains("deepest"), "{shape}");
        assert!(
            // A quadratic walk takes far longer; slow CI machines need some room.
            elapsed < std::time::Duration::from_secs(3),
            "{shape}: {elapsed:?}"
        );
    }
}
