//! Full-text and filtered search over the stored messages, a page at a time.
//!
//! Everything the user typed reaches FTS5 only as quoted phrases (`"word"*`, quotes doubled),
//! and column filters only name columns this module chose, so FTS5 operators, column names
//! and special characters in the input are taken literally. The only operators in a match
//! expression are the `AND`, `OR` and brackets this module writes around those phrases. The
//! index holds what the sync passed (never decrypted plaintext), so encrypted mail is found by
//! its outer headers only.
//!
//! German spellings meet: a word with `ä`, `ö`, `ü` or `ß` is also looked for written out
//! (`ae`, `oe`, `ue`, `ss`) and the other way round, so `strasse` finds `Straße` and `Müller`
//! finds `Mueller`. The index folds `ä` into `a`, so the umlaut spelling of `ue` also finds a
//! plain `u` (`true` finds `tru…`): a little more than asked for, never less.
//!
//! Date order pages by keyset: the cursor is the sort key of the last hit (arrival time, then
//! the id), so a deep page costs as much as the first and does not shift when mail arrives
//! meanwhile. Relevance order has no further pages: bm25 depends on the whole index (document
//! count, average length), so every new or removed message changes every rank, and a rank
//! cursor would skip or repeat hits. Its one page holds the best matches.

use crate::{Error, MessageSummary, SUMMARY_COLUMNS, Store, summary_from_row};
use hermod_core::{AccountId, MailboxId, MessageId};
use rusqlite::types::Value;

/// The most characters of search text (all words and filter values together) a search takes.
const MAX_SEARCH_CHARS: usize = 500;
/// The most words of search text a search takes; every one is a term FTS5 must intersect.
const MAX_SEARCH_TERMS: usize = 32;
/// The most spellings of one word or phrase looked for (see the module).
const MAX_SPELLINGS: usize = 4;

/// The bm25 weights of the index's columns (subject, sender, recipients, body): a word in the
/// subject says more about a message than one somewhere in its text.
const RANK: &str = "bm25(message_search, 10.0, 5.0, 3.0, 1.0)";

/// Where a message is listed: a pending move counts.
const LISTED_IN: &str = "coalesce(pending_mailbox_id, mailbox_id)";

/// Where a search looks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SearchScope {
    #[default]
    All,
    Account(AccountId),
    /// Where a message is listed: a pending move counts.
    Mailbox(MailboxId),
}

/// The order of the hits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchOrder {
    /// Newest arrival first.
    #[default]
    Date,
    /// Best FTS5 rank first (bm25, see [`RANK`]), one page only; without words to rank by,
    /// newest first.
    Relevance,
}

/// What to find. Words match as prefixes; every word and filter must match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent filters of a search, each on or off"
)]
pub struct SearchCriteria {
    /// Free text: anywhere in subject, sender, recipients or body. A term with spaces is a
    /// phrase.
    pub terms: Vec<String>,
    /// Groups of free text (typed with `OR` between): one term of each group must match.
    pub any_of: Vec<Vec<String>>,
    /// In the sender.
    pub from: Vec<String>,
    /// In the recipients (To and Cc).
    pub to: Vec<String>,
    /// In Cc: the index keeps To and Cc in one column, so this is the same as `to`.
    pub cc: Vec<String>,
    pub subject: Vec<String>,
    /// In the text.
    pub body: Vec<String>,
    pub has_attachment: bool,
    pub unread: bool,
    pub read: bool,
    pub flagged: bool,
    pub answered: bool,
    /// Arrived at or after (Unix seconds).
    pub after: Option<i64>,
    /// Arrived before (Unix seconds).
    pub before: Option<i64>,
    /// More bytes than this.
    pub larger: Option<u64>,
    /// Fewer bytes than this.
    pub smaller: Option<u64>,
    /// Listed in one of these mailboxes (`in:`); an empty list finds nothing.
    pub mailboxes: Option<Vec<MailboxId>>,
    /// Listed in each of these accounts (`account:`; two different ones find nothing).
    pub accounts: Vec<AccountId>,
    /// Mailboxes left out (Trash and Junk) unless the scope is one mailbox or `mailboxes`
    /// names where to look.
    pub skipped: Vec<MailboxId>,
    /// Conditions no hit meets (`-word`, `-from:ada`, `-is:unread`), each entry one of them:
    /// its text and filters count, its scope, order and own entries do not.
    pub not: Vec<SearchCriteria>,
    pub scope: SearchScope,
    pub order: SearchOrder,
}

impl SearchCriteria {
    /// Every text of the criteria and their exclusions, to check their size.
    fn texts(&self) -> Vec<&str> {
        let own = [
            &self.terms,
            &self.from,
            &self.to,
            &self.cc,
            &self.subject,
            &self.body,
        ]
        .into_iter()
        .chain(&self.any_of)
        .flatten()
        .map(String::as_str);
        own.chain(self.not.iter().flat_map(Self::texts)).collect()
    }

    /// Whether anything other than text narrows the search.
    fn has_filters(&self) -> bool {
        self.has_attachment
            || self.unread
            || self.read
            || self.flagged
            || self.answered
            || self.after.is_some()
            || self.before.is_some()
            || self.larger.is_some()
            || self.smaller.is_some()
            || self.mailboxes.is_some()
            || !self.accounts.is_empty()
            || !self.not.is_empty()
    }
}

/// Where the next page of a date-ordered search starts: the sort key of the last hit (arrival
/// time, then the id for hits that arrived in the same second).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchCursor {
    pub date: i64,
    pub id: i64,
}

impl SearchCursor {
    /// A text form to hand to the UI and back.
    pub fn encode(&self) -> String {
        format!("d.{}.{}", self.date, self.id)
    }

    /// Reads [`Self::encode`]; None for anything else.
    pub fn decode(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '.');
        let (kind, date, id) = (parts.next()?, parts.next()?, parts.next()?);
        (kind == "d").then_some(())?;
        Some(Self {
            date: date.parse().ok()?,
            id: id.parse().ok()?,
        })
    }
}

/// One page of hits.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHits {
    pub messages: Vec<MessageSummary>,
    /// Where the next page starts; None if this is the last one.
    pub next: Option<SearchCursor>,
}

/// Refuses text that is too long or has too many words, before it reaches FTS5.
fn check_size<'a>(texts: impl IntoIterator<Item = &'a str>) -> Result<(), Error> {
    let (mut chars, mut words) = (0_usize, 0_usize);
    for text in texts {
        chars = chars.saturating_add(text.chars().count());
        words = words.saturating_add(text.split_whitespace().count());
    }
    if chars > MAX_SEARCH_CHARS {
        return Err(Error::InvalidSearch(format!(
            "the search is too long ({chars} characters; at most {MAX_SEARCH_CHARS})"
        )));
    }
    if words > MAX_SEARCH_TERMS {
        return Err(Error::InvalidSearch(format!(
            "the search has too many words ({words}; at most {MAX_SEARCH_TERMS})"
        )));
    }
    Ok(())
}

/// Turns free user input into a safe FTS5 query: every word becomes a quoted prefix phrase
/// (`"word"*`), implicitly AND-ed. `None` when nothing searchable remains.
pub(crate) fn fts_query(user_input: &str) -> Option<String> {
    let terms: Vec<String> = user_input
        .split(|character: char| character.is_whitespace() || character.is_control())
        .filter_map(phrase)
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// `text` as one quoted FTS5 prefix phrase; None if it has no letter or digit (it would yield
/// no token). Control characters become spaces: a NUL would end the query string for SQLite.
fn phrase(text: &str) -> Option<String> {
    if !text.chars().any(char::is_alphanumeric) {
        return None;
    }
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    Some(format!("\"{}\"*", cleaned.trim().replace('"', "\"\"")))
}

/// `text` in lower case with its umlauts written out (`ä` → `ae`) or the pairs written as
/// umlauts (`ae` → `ä`), and `ß` written out (`ss`) or the other way round.
fn respelled(text: &str, umlauts_written_out: bool, sharp_s_written_out: bool) -> String {
    let mut text = text.to_lowercase();
    for (umlaut, pair) in [("ä", "ae"), ("ö", "oe"), ("ü", "ue")] {
        text = if umlauts_written_out {
            text.replace(umlaut, pair)
        } else {
            text.replace(pair, umlaut)
        };
    }
    if sharp_s_written_out {
        text.replace('ß', "ss")
    } else {
        text.replace("ss", "ß")
    }
}

/// The spellings of `text` to look for: as typed, then everything written out, everything as
/// umlauts and `ß`, and the two mixes; at most [`MAX_SPELLINGS`], without repeats.
fn spellings(text: &str) -> Vec<String> {
    let mut found = vec![text.to_owned()];
    for (umlauts, sharp_s) in [(true, true), (false, false), (false, true), (true, false)] {
        let variant = respelled(text, umlauts, sharp_s);
        let known = found
            .iter()
            .any(|spelling| spelling.to_lowercase() == variant);
        if !known && found.len() < MAX_SPELLINGS {
            found.push(variant);
        }
    }
    found
}

/// One term of a match expression: the quoted prefix phrases of its spellings, in `column` if
/// one is given, OR-ed in brackets when there are several; None without a word in it.
fn term(column: Option<&str>, text: &str) -> Option<String> {
    let mut phrases: Vec<String> = spellings(text)
        .iter()
        .map(String::as_str)
        .filter_map(phrase)
        .map(|phrase| match column {
            Some(column) => format!("{column} : {phrase}"),
            None => phrase,
        })
        .collect();
    match phrases.len() {
        0 | 1 => phrases.pop(),
        _ => Some(format!("({})", phrases.join(" OR "))),
    }
}

/// The parts of the criteria's match expression, each to hold for a hit.
fn match_parts(criteria: &SearchCriteria) -> Vec<String> {
    let mut parts: Vec<String> = criteria
        .terms
        .iter()
        .filter_map(|text| term(None, text))
        .collect();
    for group in &criteria.any_of {
        let mut either: Vec<String> = group.iter().filter_map(|text| term(None, text)).collect();
        if either.len() > 1 {
            parts.push(format!("({})", either.join(" OR ")));
        } else {
            parts.append(&mut either);
        }
    }
    for (column, values) in [
        ("sender", &criteria.from),
        ("recipients", &criteria.to),
        ("recipients", &criteria.cc),
        ("subject", &criteria.subject),
        ("body", &criteria.body),
    ] {
        parts.extend(values.iter().filter_map(|value| term(Some(column), value)));
    }
    parts
}

/// The FTS5 query of the criteria's text parts; None if they have none. The parts are joined
/// by an explicit AND: FTS5 joins only plain phrases by a space, not bracketed groups.
fn match_expression(criteria: &SearchCriteria) -> Option<String> {
    let parts = match_parts(criteria);
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

/// The columns a list's quick filter looks in: who wrote and got a message and its subject,
/// not its text, so that it narrows a folder by what the list shows (the search finds text).
const QUICK_FILTER_COLUMNS: &str = "{subject sender recipients}";

/// The FTS5 query of a list's quick filter: every word of `text` as a prefix in the subject,
/// sender or recipients (in its German spellings too, see the module); None without a word.
/// Like a search it takes at most [`MAX_SEARCH_TERMS`] words of [`MAX_SEARCH_CHARS`]
/// characters, and leaves the rest out instead of refusing the text: the list stays usable.
pub(crate) fn quick_filter_expression(text: &str) -> Option<String> {
    let text: String = text.chars().take(MAX_SEARCH_CHARS).collect();
    let parts: Vec<String> = text
        .split(|character: char| character.is_whitespace() || character.is_control())
        .filter_map(|word| term(Some(QUICK_FILTER_COLUMNS), word))
        .take(MAX_SEARCH_TERMS)
        .collect();
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

/// The FTS5 query of the text no hit may match (the text of each entry of `not`); None if
/// there is none.
fn exclusion_expression(criteria: &SearchCriteria) -> Option<String> {
    let parts: Vec<String> = criteria
        .not
        .iter()
        .filter_map(match_expression)
        .map(|expression| format!("({expression})"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" OR "))
}

/// SQL conditions on `messages`, with their parameters in the order they appear.
struct Conditions<'a> {
    sql: Vec<String>,
    parameters: &'a mut Vec<Value>,
}

impl Conditions<'_> {
    fn add(&mut self, condition: &str) {
        self.sql.push(condition.to_owned());
    }

    fn bind(&mut self, condition: &str, value: Value) {
        self.add(condition);
        self.parameters.push(value);
    }

    /// Listed in one of `mailboxes` (`inside`) or in none of them.
    fn listed(&mut self, mailboxes: &[MailboxId], inside: bool) {
        if mailboxes.is_empty() {
            self.add(if inside { "0" } else { "1" });
            return;
        }
        let marks = vec!["?"; mailboxes.len()].join(", ");
        let operator = if inside { "IN" } else { "NOT IN" };
        self.add(&format!("{LISTED_IN} {operator} ({marks})"));
        self.parameters
            .extend(mailboxes.iter().map(|mailbox| Value::Integer(mailbox.0)));
    }
}

/// A message `\Answered`, matched the way the generated `seen` and `flagged` columns are.
const ANSWERED: &str = "' ' || flags || ' ' LIKE '% \\Answered %'";

/// The bytes of a size filter for SQLite (sizes beyond `i64` cannot occur).
fn bytes(size: u64) -> Value {
    Value::Integer(i64::try_from(size).unwrap_or(i64::MAX))
}

/// The conditions of the criteria's filters (not its scope, text or exclusions).
fn filter_conditions(criteria: &SearchCriteria, parameters: &mut Vec<Value>) -> Vec<String> {
    let mut conditions = Conditions {
        sql: Vec::new(),
        parameters,
    };
    for (on, condition) in [
        (criteria.has_attachment, "has_attachments = 1"),
        (criteria.unread, "seen = 0"),
        (criteria.read, "seen = 1"),
        (criteria.flagged, "flagged = 1"),
        (criteria.answered, ANSWERED),
    ] {
        if on {
            conditions.add(condition);
        }
    }
    let bounds = [
        ("internal_date >= ?", criteria.after.map(Value::Integer)),
        ("internal_date < ?", criteria.before.map(Value::Integer)),
        ("size > ?", criteria.larger.map(bytes)),
        ("size < ?", criteria.smaller.map(bytes)),
    ];
    for (condition, value) in bounds {
        if let Some(value) = value {
            conditions.bind(condition, value);
        }
    }
    for account in &criteria.accounts {
        conditions.bind(
            &format!("{LISTED_IN} IN (SELECT id FROM mailboxes WHERE account_id = ?)"),
            Value::Text(account.to_string()),
        );
    }
    if let Some(mailboxes) = &criteria.mailboxes {
        conditions.listed(mailboxes, true);
    }
    conditions.sql
}

/// The WHERE conditions (on `messages`) of the scope, the filters and the exclusions, with
/// their parameters.
fn conditions(criteria: &SearchCriteria, parameters: &mut Vec<Value>) -> String {
    let mut sql = vec!["hidden = 0".to_owned()];
    let mut scope = Conditions {
        sql: Vec::new(),
        parameters,
    };
    match &criteria.scope {
        SearchScope::Mailbox(mailbox) => {
            scope.bind(&format!("{LISTED_IN} = ?"), Value::Integer(mailbox.0));
        }
        SearchScope::Account(account) => scope.bind(
            &format!("{LISTED_IN} IN (SELECT id FROM mailboxes WHERE account_id = ?)"),
            Value::Text(account.to_string()),
        ),
        SearchScope::All => {}
    }
    if !matches!(criteria.scope, SearchScope::Mailbox(_))
        && criteria.mailboxes.is_none()
        && !criteria.skipped.is_empty()
    {
        scope.listed(&criteria.skipped, false);
    }
    sql.append(&mut scope.sql);
    sql.extend(filter_conditions(criteria, parameters));
    for excluded in &criteria.not {
        let negated = filter_conditions(excluded, parameters);
        if !negated.is_empty() {
            sql.push(format!("NOT ({})", negated.join(" AND ")));
        }
    }
    if let Some(text) = exclusion_expression(criteria) {
        sql.push(
            "id NOT IN (SELECT rowid FROM message_search WHERE message_search MATCH ?)".to_owned(),
        );
        parameters.push(Value::Text(text));
    }
    sql.join(" AND ")
}

impl Store {
    /// Full-text search over subject, sender, recipients and body (hidden messages left out);
    /// best matches first. Every word of `query` must match (as a prefix); FTS5 syntax in it is
    /// taken literally.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<MessageId>, Error> {
        check_size([query])?;
        let Some(fts_query) = fts_query(query) else {
            return Ok(Vec::new());
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT rowid FROM message_search WHERE message_search MATCH ?1
             AND NOT EXISTS (SELECT 1 FROM messages WHERE messages.id = message_search.rowid AND hidden = 1)
             ORDER BY rank LIMIT ?2",
        )?;
        let ids = statement
            .query_map(rusqlite::params![fts_query, limit], |row| {
                row.get(0).map(MessageId)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    /// One page of the messages that match `criteria`, after `cursor` (None: the first page).
    /// Criteria without any text or filter find nothing (the mailbox list shows everything).
    pub fn search_messages(
        &self,
        criteria: &SearchCriteria,
        cursor: Option<&SearchCursor>,
        limit: usize,
    ) -> Result<SearchHits, Error> {
        check_size(criteria.texts())?;
        let text = match_expression(criteria);
        if (text.is_none() && !criteria.has_filters()) || limit == 0 {
            return Ok(SearchHits {
                messages: Vec::new(),
                next: None,
            });
        }
        match (text, criteria.order) {
            // The best matches came on the first page; there is no next one (see the module).
            (Some(_), SearchOrder::Relevance) if cursor.is_some() => Ok(SearchHits {
                messages: Vec::new(),
                next: None,
            }),
            (Some(text), SearchOrder::Relevance) => self.by_rank(criteria, &text, limit),
            (text, _) => self.by_date(criteria, text, cursor, limit),
        }
    }

    fn by_date(
        &self,
        criteria: &SearchCriteria,
        text: Option<String>,
        cursor: Option<&SearchCursor>,
        limit: usize,
    ) -> Result<SearchHits, Error> {
        let mut parameters = Vec::new();
        let mut sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM messages WHERE {}",
            conditions(criteria, &mut parameters)
        );
        if let Some(text) = text {
            sql.push_str(
                " AND id IN (SELECT rowid FROM message_search WHERE message_search MATCH ?)",
            );
            parameters.push(Value::Text(text));
        }
        if let Some(SearchCursor { date, id }) = cursor {
            sql.push_str(" AND (internal_date, id) < (?, ?)");
            parameters.extend([Value::Integer(*date), Value::Integer(*id)]);
        }
        sql.push_str(" ORDER BY internal_date DESC, id DESC LIMIT ?");
        parameters.push(Value::Integer(page_size(limit)));
        let mut messages = self.query_summaries(&sql, parameters, |_| Ok(()))?;
        let next = cut_page(&mut messages, limit).map(|(last, ())| SearchCursor {
            date: last.internal_date,
            id: last.id.0,
        });
        Ok(SearchHits {
            messages: messages.into_iter().map(|(summary, ())| summary).collect(),
            next,
        })
    }

    /// The `limit` best matches, as one page.
    fn by_rank(
        &self,
        criteria: &SearchCriteria,
        text: &str,
        limit: usize,
    ) -> Result<SearchHits, Error> {
        let mut parameters = vec![Value::Text(text.to_owned())];
        let mut sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM messages
             JOIN (SELECT rowid AS hit, {RANK} AS score FROM message_search
                   WHERE message_search MATCH ?) ON hit = messages.id
             WHERE {}",
            conditions(criteria, &mut parameters)
        );
        sql.push_str(" ORDER BY score, id LIMIT ?");
        parameters.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        let messages = self.query_summaries(&sql, parameters, |_| Ok(()))?;
        Ok(SearchHits {
            messages: messages.into_iter().map(|(summary, ())| summary).collect(),
            next: None,
        })
    }

    fn query_summaries<Key>(
        &self,
        sql: &str,
        parameters: Vec<Value>,
        key: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<Key>,
    ) -> Result<Vec<(MessageSummary, Key)>, Error> {
        let mut statement = self.connection.prepare_cached(sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(parameters), |row| {
                Ok((summary_from_row(row)?, key(row)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

/// One more row than a page is asked for, to know whether another page follows.
fn page_size(limit: usize) -> i64 {
    i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX)
}

/// Drops the extra row of [`page_size`]; the last hit's sort key if another page follows.
fn cut_page<Key: Copy>(
    rows: &mut Vec<(MessageSummary, Key)>,
    limit: usize,
) -> Option<(MessageSummary, Key)> {
    if rows.len() <= limit {
        return None;
    }
    rows.truncate(limit);
    rows.last().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_searches_are_refused_with_a_clear_error() {
        let words = |count: usize| SearchCriteria {
            terms: vec!["a ".repeat(count)],
            ..SearchCriteria::default()
        };
        assert!(check_size(words(MAX_SEARCH_TERMS).terms.iter().map(String::as_str)).is_ok());
        let too_many = words(MAX_SEARCH_TERMS + 1);
        let error = check_size(too_many.terms.iter().map(String::as_str)).unwrap_err();
        assert!(error.to_string().contains("too many words"), "{error}");
        let long = "x".repeat(MAX_SEARCH_CHARS + 1);
        let error = check_size([long.as_str()]).unwrap_err();
        assert!(error.to_string().contains("too long"), "{error}");
    }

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

    #[test]
    fn filters_quote_their_values_and_name_only_known_columns() {
        let criteria = SearchCriteria {
            terms: vec!["annual budget".to_owned(), "*".to_owned()],
            from: vec!["ada\" OR body:x".to_owned()],
            to: vec!["bob@example.org".to_owned()],
            subject: vec!["a\u{0}b".to_owned()],
            ..SearchCriteria::default()
        };
        assert_eq!(
            match_expression(&criteria).unwrap(),
            r#""annual budget"* AND sender : "ada"" OR body:x"* AND recipients : "bob@example.org"* AND subject : "a b"*"#
        );
        assert_eq!(match_expression(&SearchCriteria::default()), None);
    }

    #[test]
    fn the_quick_filter_quotes_its_words_in_the_columns_the_list_shows() {
        assert_eq!(
            quick_filter_expression(r#"mara "plan OR *"#).unwrap(),
            r#"{subject sender recipients} : "mara"* AND {subject sender recipients} : """plan"* AND {subject sender recipients} : "OR"*"#
        );
        assert_eq!(quick_filter_expression("  * \" - "), None);
        let many = "word ".repeat(MAX_SEARCH_TERMS + 5);
        assert_eq!(
            quick_filter_expression(&many)
                .unwrap()
                .matches(" AND ")
                .count(),
            MAX_SEARCH_TERMS - 1
        );
    }

    #[test]
    fn german_spellings_are_looked_for_both_ways() {
        assert_eq!(spellings("Straße"), ["Straße", "strasse"]);
        assert_eq!(spellings("strasse"), ["strasse", "straße"]);
        assert_eq!(spellings("Müller"), ["Müller", "mueller"]);
        assert_eq!(spellings("Mueller"), ["Mueller", "müller"]);
        // Both at once: the two mixes too, at most four in all.
        assert_eq!(spellings("Grüße"), ["Grüße", "gruesse", "grüsse", "grueße"]);
        assert_eq!(spellings("Gruesse").len(), MAX_SPELLINGS);
        assert_eq!(spellings("plain"), ["plain"]);
        assert_eq!(
            term(Some("sender"), "straße").unwrap(),
            r#"(sender : "straße"* OR sender : "strasse"*)"#
        );
        assert_eq!(term(None, "plain").unwrap(), r#""plain"*"#);
        assert_eq!(term(None, "*"), None);
    }

    #[test]
    fn or_groups_and_new_columns_join_the_expression() {
        let criteria = SearchCriteria {
            terms: vec!["x".to_owned()],
            any_of: vec![
                vec!["a".to_owned(), "\"b c\"".to_owned()],
                vec!["only".to_owned(), "*".to_owned()],
            ],
            cc: vec!["carol".to_owned()],
            body: vec!["OR".to_owned()],
            ..SearchCriteria::default()
        };
        assert_eq!(
            match_expression(&criteria).unwrap(),
            r#""x"* AND ("a"* OR """b c"""*) AND "only"* AND recipients : "carol"* AND body : "OR"*"#
        );
    }

    #[test]
    fn excluded_text_is_one_expression_of_alternatives() {
        let criteria = SearchCriteria {
            not: vec![
                SearchCriteria {
                    terms: vec!["spam".to_owned()],
                    ..SearchCriteria::default()
                },
                SearchCriteria {
                    from: vec!["ada".to_owned()],
                    subject: vec!["x".to_owned()],
                    ..SearchCriteria::default()
                },
                SearchCriteria {
                    unread: true,
                    ..SearchCriteria::default()
                },
            ],
            ..SearchCriteria::default()
        };
        assert_eq!(match_expression(&criteria), None);
        assert_eq!(
            exclusion_expression(&criteria).unwrap(),
            r#"("spam"*) OR (sender : "ada"* AND subject : "x"*)"#
        );
        let mut parameters = Vec::new();
        assert_eq!(
            conditions(&criteria, &mut parameters),
            "hidden = 0 AND NOT (seen = 0) AND id NOT IN \
             (SELECT rowid FROM message_search WHERE message_search MATCH ?)"
        );
        assert_eq!(parameters.len(), 1);
    }

    #[test]
    fn trash_and_junk_are_left_out_unless_a_folder_is_named() {
        let skipped = vec![MailboxId(7), MailboxId(8)];
        let everywhere = SearchCriteria {
            skipped: skipped.clone(),
            ..SearchCriteria::default()
        };
        let mut parameters = Vec::new();
        assert_eq!(
            conditions(&everywhere, &mut parameters),
            "hidden = 0 AND coalesce(pending_mailbox_id, mailbox_id) NOT IN (?, ?)"
        );
        assert_eq!(parameters, [Value::Integer(7), Value::Integer(8)]);
        for named in [
            SearchCriteria {
                mailboxes: Some(vec![MailboxId(7)]),
                ..everywhere.clone()
            },
            SearchCriteria {
                scope: SearchScope::Mailbox(MailboxId(7)),
                ..everywhere.clone()
            },
        ] {
            let mut parameters = Vec::new();
            assert!(!conditions(&named, &mut parameters).contains("NOT IN"));
        }
        let nowhere = SearchCriteria {
            mailboxes: Some(Vec::new()),
            ..SearchCriteria::default()
        };
        assert_eq!(conditions(&nowhere, &mut Vec::new()), "hidden = 0 AND 0");
    }

    #[test]
    fn cursors_round_trip_exactly() {
        let cursor = SearchCursor { date: -5, id: 9 };
        assert_eq!(SearchCursor::decode(&cursor.encode()), Some(cursor));
        for broken in ["", "d.1", "x.1.2", "d.a.2", "r.3ff0000000000000.1"] {
            assert_eq!(SearchCursor::decode(broken), None);
        }
    }
}
