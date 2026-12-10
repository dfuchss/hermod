//! Search requests: the query the user types, parsed into filters (shown as chips) and free
//! text, plus where to search and in which order.
//!
//! The parser only splits and classifies the input; it never builds FTS syntax. The store
//! quotes every word it passes to the full-text index, so nothing typed here can inject FTS5
//! operators.

use serde::{Deserialize, Serialize};

/// Where a search looks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum SearchScope {
    /// Every account.
    #[default]
    Everywhere,
    /// One account (its id).
    Account(String),
    /// One mailbox (its id).
    Mailbox(i64),
}

/// How hits are ordered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SearchSort {
    /// Newest first (by arrival).
    #[default]
    Date,
    /// Best matches of the free text first, as one page (ranks shift whenever mail comes or
    /// goes, so they cannot be paged); without free text, newest first.
    Relevance,
}

/// One page of a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRequest {
    /// As typed; see [`ParsedQuery::parse`].
    pub query: String,
    #[serde(default)]
    pub scope: SearchScope,
    #[serde(default)]
    pub sort: SearchSort,
    /// [`SearchPage::next`] of the previous page; None for the first page.
    #[serde(default)]
    pub after: Option<String>,
    pub limit: usize,
}

/// A page of hits and where the next one starts (keyset paging: a cursor, not an offset, so
/// a page costs the same however deep it is and new mail does not shift the pages).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPage {
    pub messages: Vec<crate::MessageSummary>,
    /// Opaque cursor for [`SearchRequest::after`]; None on the last page.
    pub next: Option<String>,
}

/// A calendar date of an `after:` or `before:` filter (`YYYY-MM-DD`), in the user's time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SearchDate {
    pub year: i16,
    pub month: i8,
    pub day: i8,
}

impl SearchDate {
    /// Reads `YYYY-MM-DD`; None unless it names a real day.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '-');
        let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
        if year.len() != 4 || month.len() != 2 || day.len() != 2 {
            return None;
        }
        let all_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if !(all_digits(year) && all_digits(month) && all_digits(day)) {
            return None;
        }
        let date = Self {
            year: year.parse().ok()?,
            month: month.parse().ok()?,
            day: day.parse().ok()?,
        };
        let valid = (1..=12).contains(&date.month)
            && date.day >= 1
            && date.day <= days_in_month(date.year, date.month);
        valid.then_some(date)
    }
}

impl std::fmt::Display for SearchDate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{:04}-{:02}-{:02}",
            self.year, self.month, self.day
        )
    }
}

fn days_in_month(year: i16, month: i8) -> i8 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// One filter of a query, shown as a chip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum SearchFilter {
    /// `from:` words in the sender.
    From(String),
    /// `to:` words in the recipients (To and Cc).
    To(String),
    /// `subject:` words in the subject.
    Subject(String),
    /// `has:attachment`.
    HasAttachment,
    /// `is:unread`.
    Unread,
    /// `is:flagged`.
    Flagged,
    /// `after:YYYY-MM-DD`: arrived on that day or later.
    After(SearchDate),
    /// `before:YYYY-MM-DD`: arrived before that day.
    Before(SearchDate),
}

impl SearchFilter {
    /// The filter as it is typed, e.g. `from:ada` or `subject:"q3 report"`.
    pub fn to_query(&self) -> String {
        match self {
            Self::From(words) => format!("from:{}", quoted(words)),
            Self::To(words) => format!("to:{}", quoted(words)),
            Self::Subject(words) => format!("subject:{}", quoted(words)),
            Self::HasAttachment => "has:attachment".to_owned(),
            Self::Unread => "is:unread".to_owned(),
            Self::Flagged => "is:flagged".to_owned(),
            Self::After(date) => format!("after:{date}"),
            Self::Before(date) => format!("before:{date}"),
        }
    }

    /// What a chip says, e.g. `From: ada`.
    pub fn label(&self) -> String {
        match self {
            Self::From(words) => format!("From: {words}"),
            Self::To(words) => format!("To: {words}"),
            Self::Subject(words) => format!("Subject: {words}"),
            Self::HasAttachment => "Has attachment".to_owned(),
            Self::Unread => "Unread".to_owned(),
            Self::Flagged => "Flagged".to_owned(),
            Self::After(date) => format!("After {date}"),
            Self::Before(date) => format!("Before {date}"),
        }
    }
}

/// A word with spaces (or quotes) typed back in quotes.
fn quoted(words: &str) -> String {
    if words.is_empty() || words.contains(|c: char| c.is_whitespace() || c == '"' || c == ':') {
        format!("\"{}\"", words.replace('"', ""))
    } else {
        words.to_owned()
    }
}

/// A query split into filters and free text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedQuery {
    pub filters: Vec<SearchFilter>,
    /// The free-text terms: single words, or phrases typed in quotes.
    pub terms: Vec<String>,
}

impl ParsedQuery {
    /// Splits `input` at whitespace (quotes keep a phrase together, also after `from:` and the
    /// like). `key:value` with a known key and a valid value is a filter; everything else,
    /// unknown keys and malformed values included, is free text, so nothing typed is lost.
    pub fn parse(input: &str) -> Self {
        let mut parsed = Self::default();
        for token in tokens(input) {
            if let Some(filter) = filter(&token) {
                if !parsed.filters.contains(&filter) {
                    parsed.filters.push(filter);
                }
            } else {
                let text = token.text();
                if !text.trim().is_empty() {
                    parsed.terms.push(text);
                }
            }
        }
        parsed
    }

    /// Nothing to search for.
    pub fn is_empty(&self) -> bool {
        self.filters.is_empty() && self.terms.is_empty()
    }

    /// The query typed back, e.g. after a chip was removed.
    pub fn to_query(&self) -> String {
        self.filters
            .iter()
            .map(SearchFilter::to_query)
            .chain(self.terms.iter().map(|term| quoted(term)))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The query without the filter at `index`.
    #[must_use]
    pub fn without_filter(&self, index: usize) -> Self {
        let mut rest = self.clone();
        if index < rest.filters.len() {
            rest.filters.remove(index);
        }
        rest
    }
}

/// A piece of the input: `key:` (if any) and its value, which was quoted or not.
struct Token {
    key: Option<String>,
    value: String,
    quoted: bool,
}

impl Token {
    /// The token as free text: the key stays part of it.
    fn text(&self) -> String {
        match &self.key {
            Some(key) => format!("{key}:{}", self.value),
            None => self.value.clone(),
        }
    }
}

/// Splits the input into tokens. A quote opens a phrase up to the next quote (or the end);
/// `key:"a b"` is one token.
fn tokens(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.peek().is_none() {
            break;
        }
        let mut word = String::new();
        let mut key = None;
        let mut quoted = false;
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                break;
            }
            chars.next();
            if c == '"' {
                quoted = true;
                for inner in chars.by_ref() {
                    if inner == '"' {
                        break;
                    }
                    word.push(inner);
                }
            } else if c == ':' && key.is_none() && !quoted && !word.is_empty() {
                key = Some(std::mem::take(&mut word));
            } else {
                word.push(c);
            }
        }
        tokens.push(Token {
            key,
            value: word,
            quoted,
        });
    }
    tokens
}

/// The filter a token names; None for free text.
fn filter(token: &Token) -> Option<SearchFilter> {
    let key = token.key.as_deref()?.to_ascii_lowercase();
    let value = token.value.trim();
    if value.is_empty() {
        return None;
    }
    let words = || value.split_whitespace().collect::<Vec<_>>().join(" ");
    let flag = |expected: &[&str]| {
        (!token.quoted
            && expected
                .iter()
                .any(|known| value.eq_ignore_ascii_case(known)))
        .then_some(())
    };
    match key.as_str() {
        "from" => Some(SearchFilter::From(words())),
        "to" => Some(SearchFilter::To(words())),
        "subject" => Some(SearchFilter::Subject(words())),
        "has" => flag(&["attachment", "attachments"]).map(|()| SearchFilter::HasAttachment),
        "is" if flag(&["unread"]).is_some() => Some(SearchFilter::Unread),
        "is" => flag(&["flagged", "starred"]).map(|()| SearchFilter::Flagged),
        "after" => SearchDate::parse(value).map(SearchFilter::After),
        "before" => SearchDate::parse(value).map(SearchFilter::Before),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i16, month: i8, day: i8) -> SearchDate {
        SearchDate { year, month, day }
    }

    #[test]
    fn filters_become_chips_and_the_rest_free_text() {
        let parsed = ParsedQuery::parse(
            "invoice from:ada TO:bob@example.org subject:\"q3 report\" has:attachment \
             is:unread is:flagged after:2026-01-31 before:2026-03-01 march",
        );
        assert_eq!(
            parsed.filters,
            [
                SearchFilter::From("ada".to_owned()),
                SearchFilter::To("bob@example.org".to_owned()),
                SearchFilter::Subject("q3 report".to_owned()),
                SearchFilter::HasAttachment,
                SearchFilter::Unread,
                SearchFilter::Flagged,
                SearchFilter::After(date(2026, 1, 31)),
                SearchFilter::Before(date(2026, 3, 1)),
            ]
        );
        assert_eq!(parsed.terms, ["invoice", "march"]);
    }

    #[test]
    fn unknown_keys_and_bad_values_stay_free_text() {
        let parsed = ParsedQuery::parse(
            "https://example.org is:maybe after:2026-02-30 before:yesterday has:dog x: :y",
        );
        assert!(parsed.filters.is_empty(), "{parsed:?}");
        assert_eq!(
            parsed.terms,
            [
                "https://example.org",
                "is:maybe",
                "after:2026-02-30",
                "before:yesterday",
                "has:dog",
                "x:",
                ":y"
            ]
        );
    }

    #[test]
    fn quotes_keep_phrases_and_an_unclosed_quote_runs_to_the_end() {
        let parsed = ParsedQuery::parse("\"annual budget\" from:\"Ada Lovelace\" \"open end");
        assert_eq!(
            parsed.filters,
            [SearchFilter::From("Ada Lovelace".to_owned())]
        );
        assert_eq!(parsed.terms, ["annual budget", "open end"]);
    }

    #[test]
    fn fts_syntax_is_just_text_here() {
        let parsed =
            ParsedQuery::parse("NEAR(a b) OR body:x {subject}:y \"\" * ^c from:\"a\" OR \"b\"");
        assert_eq!(parsed.filters, [SearchFilter::From("a".to_owned())]);
        assert_eq!(
            parsed.terms,
            [
                "NEAR(a",
                "b)",
                "OR",
                "body:x",
                "{subject}:y",
                "*",
                "^c",
                "OR",
                "b"
            ]
        );
    }

    #[test]
    fn the_query_types_back_and_a_chip_can_be_removed() {
        let parsed = ParsedQuery::parse("from:\"Ada L\" is:unread \"two words\" plain");
        let typed = parsed.to_query();
        assert_eq!(typed, "from:\"Ada L\" is:unread \"two words\" plain");
        assert_eq!(ParsedQuery::parse(&typed), parsed);
        assert_eq!(
            parsed.without_filter(0).to_query(),
            "is:unread \"two words\" plain"
        );
        assert_eq!(parsed.without_filter(9), parsed);
    }

    #[test]
    fn dates_must_name_real_days() {
        assert_eq!(SearchDate::parse("2024-02-29"), Some(date(2024, 2, 29)));
        assert_eq!(SearchDate::parse("2023-02-29"), None);
        assert_eq!(SearchDate::parse("2026-1-31"), None);
        assert_eq!(SearchDate::parse("2026-13-01"), None);
        assert_eq!(SearchDate::parse("+026-01-01"), None);
        assert_eq!(date(2026, 1, 5).to_string(), "2026-01-05");
    }

    #[test]
    fn repeated_filters_count_once_and_empty_input_is_empty() {
        assert!(ParsedQuery::parse("  \t ").is_empty());
        assert_eq!(
            ParsedQuery::parse("is:unread is:UNREAD").filters,
            [SearchFilter::Unread]
        );
    }
}
