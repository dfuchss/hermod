//! Full-text and filtered search over the stored messages, a page at a time.
//!
//! Everything the user typed reaches FTS5 only as quoted phrases (`"word"*`, quotes doubled),
//! and column filters only name columns this module chose, so FTS5 operators, column names
//! and special characters in the input are taken literally. The index holds what the sync
//! passed (never decrypted plaintext), so encrypted mail is found by its outer headers only.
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
    /// Best FTS5 rank first (bm25), one page only; without words to rank by, newest first.
    Relevance,
}

/// What to find. Words match as prefixes; every word and filter must match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchCriteria {
    /// Free text: anywhere in subject, sender, recipients or body. A term with spaces is a
    /// phrase.
    pub terms: Vec<String>,
    /// In the sender.
    pub from: Vec<String>,
    /// In the recipients (To and Cc).
    pub to: Vec<String>,
    pub subject: Vec<String>,
    pub has_attachment: bool,
    pub unread: bool,
    pub flagged: bool,
    /// Arrived at or after (Unix seconds).
    pub after: Option<i64>,
    /// Arrived before (Unix seconds).
    pub before: Option<i64>,
    pub scope: SearchScope,
    pub order: SearchOrder,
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

/// The FTS5 query of the criteria's text parts; None if they have none.
fn match_expression(criteria: &SearchCriteria) -> Option<String> {
    let anywhere = criteria.terms.iter().filter_map(|term| phrase(term));
    let in_column = |column: &'static str, values: &[String]| {
        values
            .iter()
            .filter_map(move |value| phrase(value).map(|phrase| format!("{column} : {phrase}")))
            .collect::<Vec<_>>()
    };
    let parts: Vec<String> = anywhere
        .chain(in_column("sender", &criteria.from))
        .chain(in_column("recipients", &criteria.to))
        .chain(in_column("subject", &criteria.subject))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The WHERE conditions (on `messages`) of the filters and the scope, with their parameters.
fn conditions(criteria: &SearchCriteria, parameters: &mut Vec<Value>) -> String {
    let mut sql = String::from("hidden = 0");
    match &criteria.scope {
        SearchScope::All => {}
        SearchScope::Account(account) => {
            sql.push_str(
                " AND coalesce(pending_mailbox_id, mailbox_id)
                     IN (SELECT id FROM mailboxes WHERE account_id = ?)",
            );
            parameters.push(Value::Text(account.to_string()));
        }
        SearchScope::Mailbox(mailbox) => {
            sql.push_str(" AND coalesce(pending_mailbox_id, mailbox_id) = ?");
            parameters.push(Value::Integer(mailbox.0));
        }
    }
    for (on, condition) in [
        (criteria.has_attachment, " AND has_attachments = 1"),
        (criteria.unread, " AND seen = 0"),
        (criteria.flagged, " AND flagged = 1"),
    ] {
        if on {
            sql.push_str(condition);
        }
    }
    if let Some(after) = criteria.after {
        sql.push_str(" AND internal_date >= ?");
        parameters.push(Value::Integer(after));
    }
    if let Some(before) = criteria.before {
        sql.push_str(" AND internal_date < ?");
        parameters.push(Value::Integer(before));
    }
    sql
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
        check_size(
            [
                &criteria.terms,
                &criteria.from,
                &criteria.to,
                &criteria.subject,
            ]
            .into_iter()
            .flatten()
            .map(String::as_str),
        )?;
        let text = match_expression(criteria);
        let filtered = criteria.has_attachment
            || criteria.unread
            || criteria.flagged
            || criteria.after.is_some()
            || criteria.before.is_some();
        if (text.is_none() && !filtered) || limit == 0 {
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
             JOIN (SELECT rowid AS hit, rank AS score FROM message_search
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
            r#""annual budget"* sender : "ada"" OR body:x"* recipients : "bob@example.org"* subject : "a b"*"#
        );
        assert_eq!(match_expression(&SearchCriteria::default()), None);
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
