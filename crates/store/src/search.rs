//! Turns free user input into a safe FTS5 query.

/// Quotes every word as an FTS5 phrase with prefix match (`"word"*`), implicitly AND-ed, so
/// operators and special characters in the input are taken literally. Words without any letter or
/// digit yield no tokens and are dropped. `None` when nothing searchable remains.
pub(crate) fn fts_query(user_input: &str) -> Option<String> {
    let terms: Vec<String> = user_input
        .split_whitespace()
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
    fn input_without_words_is_no_query() {
        assert_eq!(fts_query("  * - ^ \" "), None);
    }
}
