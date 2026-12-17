//! Search requests: the query the user types, parsed into filters (shown as chips) and free
//! text, plus where to search and in which order.
//!
//! The parser only splits and classifies the input; it never builds FTS syntax. The store
//! quotes every word it passes to the full-text index, so nothing typed here can inject FTS5
//! operators: `OR` between two words and a leading `-` are understood here and reach the
//! store as [`ParsedQuery::alternatives`] and [`ParsedQuery::excluded`], never as text.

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

/// How much of a date was typed: `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum DatePrecision {
    Year,
    Month,
    #[default]
    Day,
}

/// A calendar date of an `after:` or `before:` filter, in the user's time zone. A year or a
/// month stands for its first day, so `after:2026` is from New Year's Day on and
/// `before:2026-03` up to the end of February; the precision keeps how it was typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SearchDate {
    pub year: i16,
    pub month: i8,
    pub day: i8,
    #[serde(default)]
    pub precision: DatePrecision,
}

impl SearchDate {
    /// Reads `YYYY-MM-DD`, `YYYY-MM` or `YYYY`; None unless it names a real day (month, year).
    pub fn parse(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.split('-').collect();
        let (year, month, day, precision) = match parts.as_slice() {
            [year] => (*year, "01", "01", DatePrecision::Year),
            [year, month] => (*year, *month, "01", DatePrecision::Month),
            [year, month, day] => (*year, *month, *day, DatePrecision::Day),
            _ => return None,
        };
        let digits = |part: &str, length: usize| {
            part.len() == length && part.bytes().all(|byte| byte.is_ascii_digit())
        };
        if !(digits(year, 4) && digits(month, 2) && digits(day, 2)) {
            return None;
        }
        let date = Self {
            year: year.parse().ok()?,
            month: month.parse().ok()?,
            day: day.parse().ok()?,
            precision,
        };
        let valid = (1..=12).contains(&date.month)
            && date.day >= 1
            && date.day <= days_in_month(date.year, date.month);
        valid.then_some(date)
    }
}

impl std::fmt::Display for SearchDate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.precision {
            DatePrecision::Year => write!(formatter, "{:04}", self.year),
            DatePrecision::Month => write!(formatter, "{:04}-{:02}", self.year, self.month),
            DatePrecision::Day => write!(
                formatter,
                "{:04}-{:02}-{:02}",
                self.year, self.month, self.day
            ),
        }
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

/// The unit of a [`SearchAge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgeUnit {
    Day,
    Week,
    Month,
    Year,
}

impl AgeUnit {
    /// The letter it is typed with (`d`, `w`, `m`, `y`).
    fn letter(self) -> char {
        match self {
            Self::Day => 'd',
            Self::Week => 'w',
            Self::Month => 'm',
            Self::Year => 'y',
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }
}

/// How far back a `newer_than:` or `older_than:` filter reaches from now, e.g. `3d` or `2w`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchAge {
    pub count: u32,
    pub unit: AgeUnit,
}

impl SearchAge {
    /// Reads a count (1 to 99999) and a unit letter: `d`, `w`, `m` or `y`.
    pub fn parse(text: &str) -> Option<Self> {
        let letter = text.chars().last()?;
        let count = &text[..text.len() - letter.len_utf8()];
        if count.is_empty() || count.len() > 5 || !count.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let unit = match letter.to_ascii_lowercase() {
            'd' => AgeUnit::Day,
            'w' => AgeUnit::Week,
            'm' => AgeUnit::Month,
            'y' => AgeUnit::Year,
            _ => return None,
        };
        let count: u32 = count.parse().ok()?;
        (count > 0).then_some(Self { count, unit })
    }

    /// In words, e.g. `3 days`.
    fn describe(self) -> String {
        let plural = if self.count == 1 { "" } else { "s" };
        format!("{} {}{plural}", self.count, self.unit.name())
    }
}

impl std::fmt::Display for SearchAge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}{}", self.count, self.unit.letter())
    }
}

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

/// Reads a size in bytes with an optional `k`, `M` or `G` suffix (binary: `1k` is 1024 bytes,
/// as file sizes are shown), `kb`, `mb` and `gb` too, in any case.
fn parse_size(text: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    let lower = lower.strip_suffix('b').unwrap_or(&lower);
    let (digits, factor) = [('k', KIB), ('m', MIB), ('g', GIB)]
        .into_iter()
        .find_map(|(suffix, factor)| lower.strip_suffix(suffix).map(|digits| (digits, factor)))
        .unwrap_or((lower, 1));
    if digits.is_empty() || digits.len() > 12 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(factor)
}

/// A size as it is typed back: with the largest suffix that keeps it exact.
fn format_size(bytes: u64) -> String {
    match bytes {
        0 => "0".to_owned(),
        _ if bytes.is_multiple_of(GIB) => format!("{}G", bytes / GIB),
        _ if bytes.is_multiple_of(MIB) => format!("{}M", bytes / MIB),
        _ if bytes.is_multiple_of(KIB) => format!("{}k", bytes / KIB),
        _ => bytes.to_string(),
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
    /// `cc:` words in the recipients: the index keeps To and Cc together, so this finds what
    /// `to:` finds.
    Cc(String),
    /// `subject:` words in the subject.
    Subject(String),
    /// `body:` words in the text.
    Body(String),
    /// `has:attachment`.
    HasAttachment,
    /// `is:unread`.
    Unread,
    /// `is:read`.
    Read,
    /// `is:flagged` (or `is:starred`).
    Flagged,
    /// `is:answered` (or `is:replied`).
    Answered,
    /// `after:YYYY-MM-DD` (or `YYYY-MM`, `YYYY`): arrived on that day or later.
    After(SearchDate),
    /// `before:YYYY-MM-DD` (or `YYYY-MM`, `YYYY`): arrived before that day.
    Before(SearchDate),
    /// `newer_than:3d`: arrived within that time before now.
    NewerThan(SearchAge),
    /// `older_than:1y`: arrived longer ago than that.
    OlderThan(SearchAge),
    /// `larger:10M`: more bytes than that.
    Larger(u64),
    /// `smaller:100k`: fewer bytes than that.
    Smaller(u64),
    /// `in:` a folder, by its name, its path or its role (`inbox`, `sent`, `drafts`, `trash`,
    /// `junk`, `archive`).
    In(String),
    /// `account:` an account, by its id.
    Account(String),
    /// A filter typed with a leading `-`: the hits do not meet it.
    Not(Box<SearchFilter>),
}

impl SearchFilter {
    /// The filter as it is typed, e.g. `from:ada` or `subject:"q3 report"`.
    pub fn to_query(&self) -> String {
        match self {
            Self::From(words) => format!("from:{}", quoted(words)),
            Self::To(words) => format!("to:{}", quoted(words)),
            Self::Cc(words) => format!("cc:{}", quoted(words)),
            Self::Subject(words) => format!("subject:{}", quoted(words)),
            Self::Body(words) => format!("body:{}", quoted(words)),
            Self::HasAttachment => "has:attachment".to_owned(),
            Self::Unread => "is:unread".to_owned(),
            Self::Read => "is:read".to_owned(),
            Self::Flagged => "is:flagged".to_owned(),
            Self::Answered => "is:answered".to_owned(),
            Self::After(date) => format!("after:{date}"),
            Self::Before(date) => format!("before:{date}"),
            Self::NewerThan(age) => format!("newer_than:{age}"),
            Self::OlderThan(age) => format!("older_than:{age}"),
            Self::Larger(bytes) => format!("larger:{}", format_size(*bytes)),
            Self::Smaller(bytes) => format!("smaller:{}", format_size(*bytes)),
            Self::In(folder) => format!("in:{}", quoted(folder)),
            Self::Account(account) => format!("account:{}", quoted(account)),
            Self::Not(filter) => format!("-{}", filter.to_query()),
        }
    }

    /// What a chip says, e.g. `From: ada`.
    pub fn label(&self) -> String {
        match self {
            Self::From(words) => format!("From: {words}"),
            Self::To(words) => format!("To: {words}"),
            Self::Cc(words) => format!("Cc: {words}"),
            Self::Subject(words) => format!("Subject: {words}"),
            Self::Body(words) => format!("Text: {words}"),
            Self::HasAttachment => "Has attachment".to_owned(),
            Self::Unread => "Unread".to_owned(),
            Self::Read => "Read".to_owned(),
            Self::Flagged => "Flagged".to_owned(),
            Self::Answered => "Answered".to_owned(),
            Self::After(date) => format!("After {date}"),
            Self::Before(date) => format!("Before {date}"),
            Self::NewerThan(age) => format!("Newer than {}", age.describe()),
            Self::OlderThan(age) => format!("Older than {}", age.describe()),
            Self::Larger(bytes) => format!("Larger than {}", format_size(*bytes)),
            Self::Smaller(bytes) => format!("Smaller than {}", format_size(*bytes)),
            Self::In(folder) => format!("In: {folder}"),
            Self::Account(account) => format!("Account: {account}"),
            Self::Not(filter) => format!("Not {}", filter.label()),
        }
    }
}

/// What follows the colon of a [`SearchKey`], so the search box can suggest values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKeyValues {
    /// Any words (`subject:`, `body:`).
    Words,
    /// A name or an address (`from:`, `to:`, `cc:`).
    Address,
    /// A folder by its name, its path or one of the [`FOLDER_ROLES`] (`in:`).
    Folder,
    /// An account by its id (`account:`).
    Account,
    /// A day, a month or a year: `YYYY-MM-DD`, `YYYY-MM` or `YYYY` (`after:`, `before:`).
    Date,
    /// One of these values, each with what it finds in plain words; for ages and sizes, some
    /// common ones (any other count works too).
    Choices(&'static [(&'static str, &'static str)]),
}

/// A filter key the parser knows, with what it finds in plain words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchKey {
    /// As typed before the colon, e.g. `from`.
    pub key: &'static str,
    /// What it finds, e.g. `sender contains`.
    pub description: &'static str,
    /// A whole filter that uses it, e.g. `from:anna`.
    pub example: &'static str,
    pub values: SearchKeyValues,
}

/// The ages offered after `newer_than:` and `older_than:`.
const AGE_EXAMPLES: &[(&str, &str)] = &[
    ("1d", "a day"),
    ("7d", "a week"),
    ("1m", "a month"),
    ("1y", "a year"),
];

/// The sizes offered after `larger:` and `smaller:`.
const SIZE_EXAMPLES: &[(&str, &str)] = &[("100k", "100 KiB"), ("1M", "1 MiB"), ("10M", "10 MiB")];

/// Every filter key [`ParsedQuery::parse`] understands, in the order the search box offers
/// them (the aliases `is:starred`, `is:replied` and `has:attachments` work but are not
/// offered).
pub const SEARCH_KEYS: &[SearchKey] = &[
    SearchKey {
        key: "from",
        description: "sender contains",
        example: "from:anna",
        values: SearchKeyValues::Address,
    },
    SearchKey {
        key: "to",
        description: "recipients contain",
        example: "to:anna",
        values: SearchKeyValues::Address,
    },
    SearchKey {
        key: "cc",
        description: "recipients contain (as to:)",
        example: "cc:anna",
        values: SearchKeyValues::Address,
    },
    SearchKey {
        key: "subject",
        description: "subject contains",
        example: "subject:invoice",
        values: SearchKeyValues::Words,
    },
    SearchKey {
        key: "body",
        description: "text contains",
        example: "body:\"see you\"",
        values: SearchKeyValues::Words,
    },
    SearchKey {
        key: "is",
        description: "unread, read, flagged or answered",
        example: "is:unread",
        values: SearchKeyValues::Choices(&[
            ("unread", "not read yet"),
            ("read", "already read"),
            ("flagged", "flagged"),
            ("answered", "answered"),
        ]),
    },
    SearchKey {
        key: "has",
        description: "has attachments",
        example: "has:attachment",
        values: SearchKeyValues::Choices(&[("attachment", "with attachments")]),
    },
    SearchKey {
        key: "in",
        description: "in a folder, by name or role",
        example: "in:inbox",
        values: SearchKeyValues::Folder,
    },
    SearchKey {
        key: "account",
        description: "in one account",
        example: "account:work",
        values: SearchKeyValues::Account,
    },
    SearchKey {
        key: "after",
        description: "arrived on or after a date",
        example: "after:2026-03-01",
        values: SearchKeyValues::Date,
    },
    SearchKey {
        key: "before",
        description: "arrived before a date",
        example: "before:2026",
        values: SearchKeyValues::Date,
    },
    SearchKey {
        key: "newer_than",
        description: "arrived within the last days (d), weeks (w), months (m) or years (y)",
        example: "newer_than:7d",
        values: SearchKeyValues::Choices(AGE_EXAMPLES),
    },
    SearchKey {
        key: "older_than",
        description: "arrived longer ago than that",
        example: "older_than:1y",
        values: SearchKeyValues::Choices(AGE_EXAMPLES),
    },
    SearchKey {
        key: "larger",
        description: "bigger than a size (k, M, G)",
        example: "larger:10M",
        values: SearchKeyValues::Choices(SIZE_EXAMPLES),
    },
    SearchKey {
        key: "smaller",
        description: "smaller than a size (k, M, G)",
        example: "smaller:100k",
        values: SearchKeyValues::Choices(SIZE_EXAMPLES),
    },
];

/// The folder roles `in:` knows in every account, with what each names.
pub const FOLDER_ROLES: &[(&str, &str)] = &[
    ("inbox", "the inbox"),
    ("sent", "sent mail"),
    ("drafts", "drafts"),
    ("archive", "the archive"),
    ("junk", "junk mail"),
    ("trash", "the trash"),
];

/// A filter's value as it is typed back: in quotes where it would otherwise read as
/// something else (see [`SearchFilter::to_query`]).
#[must_use]
pub fn typed_value(words: &str) -> String {
    quoted(words)
}

/// A word typed back, in quotes where it would otherwise read as something else: spaces,
/// quotes or a colon, the `OR` keyword, a leading `-`.
fn quoted(words: &str) -> String {
    let special = words.is_empty()
        || words == "OR"
        || words.starts_with('-')
        || words.contains(|c: char| c.is_whitespace() || c == '"' || c == ':');
    if special {
        format!("\"{}\"", words.replace('"', ""))
    } else {
        words.to_owned()
    }
}

/// A query split into filters and free text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedQuery {
    pub filters: Vec<SearchFilter>,
    /// The free-text terms: single words, or phrases typed in quotes. Every one must match.
    pub terms: Vec<String>,
    /// Terms typed with `OR` between them (`a OR b OR c`): one of each group must match. `OR`
    /// binds tighter than the space, so `x a OR b` is x and (a or b).
    #[serde(default)]
    pub alternatives: Vec<Vec<String>>,
    /// Words and phrases typed with a leading `-`: no hit has any of them.
    #[serde(default)]
    pub excluded: Vec<String>,
}

impl ParsedQuery {
    /// Splits `input` at whitespace (quotes keep a phrase together, also after `from:` and the
    /// like). `key:value` with a known key and a valid value is a filter; everything else,
    /// unknown keys and malformed values included, is free text, so nothing typed is lost. A
    /// leading `-` negates a filter or a term; an upper-case `OR` between two free-text terms
    /// joins them, elsewhere it is a word.
    pub fn parse(input: &str) -> Self {
        let pieces: Vec<Piece> = tokens(input).iter().filter_map(piece).collect();
        let mut parsed = Self::default();
        for piece in &pieces {
            match piece {
                Piece::Filter(filter) if !parsed.filters.contains(filter) => {
                    parsed.filters.push(filter.clone());
                }
                Piece::Excluded(text) if !parsed.excluded.contains(text) => {
                    parsed.excluded.push(text.clone());
                }
                _ => {}
            }
        }
        for mut group in free_text(&pieces) {
            if group.len() == 1 {
                parsed.terms.append(&mut group);
            } else {
                parsed.alternatives.push(group);
            }
        }
        parsed
    }

    /// Nothing to search for.
    pub fn is_empty(&self) -> bool {
        self.filters.is_empty()
            && self.terms.is_empty()
            && self.alternatives.is_empty()
            && self.excluded.is_empty()
    }

    /// The query typed back, e.g. after a chip was removed.
    pub fn to_query(&self) -> String {
        let alternatives = self.alternatives.iter().map(|group| {
            group
                .iter()
                .map(|term| quoted(term))
                .collect::<Vec<_>>()
                .join(" OR ")
        });
        self.filters
            .iter()
            .map(SearchFilter::to_query)
            .chain(self.terms.iter().map(|term| quoted(term)))
            .chain(alternatives)
            .chain(
                self.excluded
                    .iter()
                    .map(|term| format!("-{}", quoted(term))),
            )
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

/// A piece of the input: `key:` (if any) and its value, which was quoted or not, after a `-`
/// or not.
struct Token {
    key: Option<String>,
    value: String,
    quoted: bool,
    negated: bool,
}

impl Token {
    /// The token as free text without its `-`: the key stays part of it.
    fn plain_text(&self) -> String {
        match &self.key {
            Some(key) => format!("{key}:{}", self.value),
            None => self.value.clone(),
        }
    }

    /// The token as free text, as typed.
    fn text(&self) -> String {
        if self.negated {
            format!("-{}", self.plain_text())
        } else {
            self.plain_text()
        }
    }
}

/// What a token means.
enum Piece {
    Filter(SearchFilter),
    Term(String),
    Excluded(String),
    /// An unquoted upper-case `OR`.
    Or,
}

/// The meaning of a token; None for one without text (`""`).
fn piece(token: &Token) -> Option<Piece> {
    if let Some(filter) = filter(token) {
        return Some(Piece::Filter(if token.negated {
            SearchFilter::Not(Box::new(filter))
        } else {
            filter
        }));
    }
    if token.key.is_none() && !token.quoted && !token.negated && token.value == "OR" {
        return Some(Piece::Or);
    }
    let plain = token.plain_text();
    if token.negated && plain.chars().any(char::is_alphanumeric) {
        return Some(Piece::Excluded(plain));
    }
    let text = token.text();
    (!text.trim().is_empty()).then_some(Piece::Term(text))
}

/// The free-text terms in groups: a group of one is a plain term, a longer one was joined by
/// `OR`. An `OR` joins only when a term stands on both sides of it; elsewhere it is a word.
fn free_text(pieces: &[Piece]) -> Vec<Vec<String>> {
    let is_term = |index: Option<usize>| {
        matches!(
            index.and_then(|index| pieces.get(index)),
            Some(Piece::Term(_))
        )
    };
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut join_next = false;
    for (index, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Or if is_term(index.checked_sub(1)) && is_term(index.checked_add(1)) => {
                join_next = true;
            }
            Piece::Or => groups.push(vec!["OR".to_owned()]),
            Piece::Term(text) => match groups.last_mut() {
                Some(group) if join_next => group.push(text.clone()),
                _ => groups.push(vec![text.clone()]),
            },
            Piece::Filter(_) | Piece::Excluded(_) => {}
        }
        if !matches!(piece, Piece::Or) {
            join_next = false;
        }
    }
    groups
}

/// Takes a leading `-` that negates the token: one followed by more than whitespace or
/// another `-`.
fn negation(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let mut ahead = chars.clone();
    let negates = ahead.next() == Some('-')
        && ahead
            .peek()
            .is_some_and(|next| !next.is_whitespace() && *next != '-');
    if negates {
        chars.next();
    }
    negates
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
        let negated = negation(&mut chars);
        let mut word = String::new();
        let mut key = None;
        let mut quoted = false;
        while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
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
            negated,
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
    match key.as_str() {
        "from" => Some(SearchFilter::From(words())),
        "to" => Some(SearchFilter::To(words())),
        "cc" => Some(SearchFilter::Cc(words())),
        "subject" => Some(SearchFilter::Subject(words())),
        "body" => Some(SearchFilter::Body(words())),
        "in" => Some(SearchFilter::In(words())),
        "account" => Some(SearchFilter::Account(value.to_owned())),
        "has" | "is" if !token.quoted => flag(&key, value),
        _ => measure(&key, value),
    }
}

/// A `has:` or `is:` filter.
fn flag(key: &str, value: &str) -> Option<SearchFilter> {
    match (key, value.to_ascii_lowercase().as_str()) {
        ("has", "attachment" | "attachments") => Some(SearchFilter::HasAttachment),
        ("is", "unread") => Some(SearchFilter::Unread),
        ("is", "read") => Some(SearchFilter::Read),
        ("is", "flagged" | "starred") => Some(SearchFilter::Flagged),
        ("is", "answered" | "replied") => Some(SearchFilter::Answered),
        _ => None,
    }
}

/// A filter on the arrival time or the size.
fn measure(key: &str, value: &str) -> Option<SearchFilter> {
    match key {
        "after" => SearchDate::parse(value).map(SearchFilter::After),
        "before" => SearchDate::parse(value).map(SearchFilter::Before),
        "newer_than" => SearchAge::parse(value).map(SearchFilter::NewerThan),
        "older_than" => SearchAge::parse(value).map(SearchFilter::OlderThan),
        "larger" => parse_size(value).map(SearchFilter::Larger),
        "smaller" => parse_size(value).map(SearchFilter::Smaller),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i16, month: i8, day: i8) -> SearchDate {
        SearchDate {
            year,
            month,
            day,
            precision: DatePrecision::Day,
        }
    }

    fn age(count: u32, unit: AgeUnit) -> SearchAge {
        SearchAge { count, unit }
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
    fn every_new_operator_becomes_its_filter() {
        let cases: [(&str, SearchFilter); 17] = [
            ("cc:carol", SearchFilter::Cc("carol".to_owned())),
            (
                "body:\"two words\"",
                SearchFilter::Body("two words".to_owned()),
            ),
            ("in:inbox", SearchFilter::In("inbox".to_owned())),
            (
                "in:\"Sent Items\"",
                SearchFilter::In("Sent Items".to_owned()),
            ),
            ("account:work", SearchFilter::Account("work".to_owned())),
            ("is:read", SearchFilter::Read),
            ("is:Answered", SearchFilter::Answered),
            ("is:replied", SearchFilter::Answered),
            ("larger:10M", SearchFilter::Larger(10 * MIB)),
            ("larger:2kb", SearchFilter::Larger(2 * KIB)),
            ("smaller:500", SearchFilter::Smaller(500)),
            ("smaller:1g", SearchFilter::Smaller(GIB)),
            (
                "newer_than:3d",
                SearchFilter::NewerThan(age(3, AgeUnit::Day)),
            ),
            (
                "newer_than:2W",
                SearchFilter::NewerThan(age(2, AgeUnit::Week)),
            ),
            (
                "older_than:6m",
                SearchFilter::OlderThan(age(6, AgeUnit::Month)),
            ),
            (
                "older_than:1y",
                SearchFilter::OlderThan(age(1, AgeUnit::Year)),
            ),
            (
                "-from:ada",
                SearchFilter::Not(Box::new(SearchFilter::From("ada".to_owned()))),
            ),
        ];
        for (typed, expected) in cases {
            let parsed = ParsedQuery::parse(typed);
            assert_eq!(parsed.filters, [expected], "{typed}");
            assert_eq!(parsed.terms, Vec::<String>::new(), "{typed}");
        }
    }

    #[test]
    fn dates_may_name_a_year_or_a_month() {
        let year = SearchDate::parse("2026").unwrap();
        assert_eq!((year.year, year.month, year.day), (2026, 1, 1));
        assert_eq!(year.precision, DatePrecision::Year);
        assert_eq!(year.to_string(), "2026");
        let month = SearchDate::parse("2026-03").unwrap();
        assert_eq!((month.month, month.day), (3, 1));
        assert_eq!(month.to_string(), "2026-03");
        assert_eq!(SearchDate::parse("2026-13"), None);
        assert_eq!(SearchDate::parse("26"), None);
        assert_eq!(SearchDate::parse("2026-03-01-02"), None);
        assert_eq!(
            ParsedQuery::parse("after:2026 before:2026-03").to_query(),
            "after:2026 before:2026-03"
        );
    }

    #[test]
    fn bad_sizes_and_ages_stay_free_text() {
        let parsed = ParsedQuery::parse(
            "larger:big smaller:10x larger:k newer_than:0d newer_than:3 older_than:5h \
             older_than:123456d is:\"read\"",
        );
        assert_eq!(parsed.filters, []);
        assert_eq!(parsed.terms.len(), 8);
        assert_eq!(parse_size("99999999999999"), None);
    }

    #[test]
    fn a_dash_negates_words_phrases_and_filters() {
        let parsed = ParsedQuery::parse("report -draft -\"old news\" -is:unread -foo:bar - --x");
        assert_eq!(
            parsed.filters,
            [SearchFilter::Not(Box::new(SearchFilter::Unread))]
        );
        assert_eq!(parsed.excluded, ["draft", "old news", "foo:bar"]);
        assert_eq!(parsed.terms, ["report", "-", "--x"]);
        assert_eq!(parsed.filters[0].label(), "Not Unread");
        // A dash inside a word is part of it.
        assert_eq!(ParsedQuery::parse("e-mail").terms, ["e-mail"]);
    }

    #[test]
    fn or_joins_the_terms_beside_it() {
        let parsed = ParsedQuery::parse("x a OR b OR \"c d\" y OR z");
        assert_eq!(parsed.terms, ["x"]);
        assert_eq!(parsed.alternatives, [vec!["a", "b", "c d"], vec!["y", "z"]]);
        // At an end, beside a filter, twice or in lower case it is a word.
        let parsed = ParsedQuery::parse("OR a OR from:b c or d OR OR e OR");
        assert_eq!(parsed.alternatives, Vec::<Vec<String>>::new());
        assert_eq!(
            parsed.terms,
            ["OR", "a", "OR", "c", "or", "d", "OR", "OR", "e", "OR"]
        );
        // A quoted OR is a word too.
        assert_eq!(ParsedQuery::parse("a \"OR\" b").terms, ["a", "OR", "b"]);
    }

    #[test]
    fn unknown_keys_and_bad_values_stay_free_text() {
        let parsed = ParsedQuery::parse(
            "https://example.org is:maybe after:2026-02-30 before:yesterday has:dog x: :y",
        );
        assert_eq!(parsed.filters, []);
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
        assert_eq!(
            parsed.filters,
            [
                SearchFilter::Body("x".to_owned()),
                SearchFilter::From("a".to_owned())
            ]
        );
        assert_eq!(
            parsed.terms,
            ["NEAR(a", "b)", "OR", "{subject}:y", "*", "^c", "OR", "b"]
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
    fn every_new_operator_types_back_the_same() {
        let typed = "cc:carol body:\"two words\" is:read is:answered larger:10M smaller:1536 \
                     newer_than:3d older_than:1y in:\"Sent Items\" account:work \
                     -from:ada -has:attachment after:2026 before:2026-03 plain \"OR\" \"-x\" \
                     a OR \"b c\" -draft -\"old news\"";
        let parsed = ParsedQuery::parse(typed);
        let again = parsed.to_query();
        assert_eq!(ParsedQuery::parse(&again), parsed, "{again}");
        assert_eq!(
            again,
            typed.split_whitespace().collect::<Vec<_>>().join(" ")
        );
    }

    #[test]
    fn new_chips_say_what_they_filter() {
        let labels: Vec<String> = ParsedQuery::parse(
            "cc:c body:b is:read is:answered larger:2M smaller:10k newer_than:1d \
             older_than:2w in:Archive account:work -in:junk",
        )
        .filters
        .iter()
        .map(SearchFilter::label)
        .collect();
        assert_eq!(
            labels,
            [
                "Cc: c",
                "Text: b",
                "Read",
                "Answered",
                "Larger than 2M",
                "Smaller than 10k",
                "Newer than 1 day",
                "Older than 2 weeks",
                "In: Archive",
                "Account: work",
                "Not In: junk",
            ]
        );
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
        assert!(!ParsedQuery::parse("-spam").is_empty());
        assert_eq!(
            ParsedQuery::parse("is:unread is:UNREAD").filters,
            [SearchFilter::Unread]
        );
    }

    #[test]
    fn every_offered_key_and_value_is_a_filter() {
        for key in SEARCH_KEYS {
            let example = ParsedQuery::parse(key.example);
            assert_eq!(example.filters.len(), 1, "{}", key.example);
            assert!(key.example.starts_with(&format!("{}:", key.key)));
            let sample = match key.values {
                SearchKeyValues::Choices(choices) => {
                    for (value, _) in choices {
                        let typed = format!("{}:{value}", key.key);
                        assert_eq!(ParsedQuery::parse(&typed).filters.len(), 1, "{typed}");
                    }
                    continue;
                }
                SearchKeyValues::Date => "2026-03",
                SearchKeyValues::Words
                | SearchKeyValues::Address
                | SearchKeyValues::Folder
                | SearchKeyValues::Account => "anna",
            };
            let typed = format!("{}:{sample}", key.key);
            assert_eq!(ParsedQuery::parse(&typed).filters.len(), 1, "{typed}");
        }
        for (role, _) in FOLDER_ROLES {
            assert_eq!(
                ParsedQuery::parse(&format!("in:{role}")).filters,
                [SearchFilter::In((*role).to_owned())]
            );
        }
    }

    #[test]
    fn values_are_typed_back_in_quotes_where_needed() {
        assert_eq!(typed_value("anna@example.org"), "anna@example.org");
        assert_eq!(typed_value("Sent Items"), "\"Sent Items\"");
        assert_eq!(typed_value("-x"), "\"-x\"");
    }
}
