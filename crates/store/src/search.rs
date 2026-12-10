//! Turns free user input into a safe FTS5 query.

/// Quotes every word as an FTS5 phrase with prefix match (`"word"*`), implicitly AND-ed, so
/// operators and special characters in the input are taken literally. Words without any letter or
/// digit yield no tokens and are dropped. `None` when nothing searchable remains.
pub(crate) fn fts_query(user_input: &str) -> Option<String> {
    // Control characters separate words too: a NUL would end the query string for SQLite.
    let terms: Vec<String> = user_input
        .split(|character: char| character.is_whitespace() || character.is_control())
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(|word| format!("\"{}\"*", word.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_become_quoted_prefix_phrases() {
        assert_eq!(
            fts_query(r#"foo "bar" OR"#).unwrap(),
            r#""foo"* """bar"""* "OR"*"#
        );
    }

    #[test]
    fn control_characters_separate_words() {
        assert_eq!(fts_query("a\u{0}b\u{7}").unwrap(), r#""a"* "b"*"#);
    }

    #[test]
    fn input_without_words_is_no_query() {
        assert_eq!(fts_query("  * - ^ \" "), None);
    }
}
