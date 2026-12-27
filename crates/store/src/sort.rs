//! The order of a mailbox's message list by any [`SortKey`]. By date the index gives the order;
//! by another key the list reads the key of every listed message and sorts here: the list asks
//! for ids only, so even a folder of 40k messages sorts in a few milliseconds, and a key such
//! as a subject without its `Re:` or a name without its accents needs no index (or migration).

use crate::Error;
use hermod_core::{MailboxId, MessageId};
use hermod_protocol::{MessageFilter, MessageSort, SortKey};
use rusqlite::types::{FromSql, Value};
use rusqlite::{Connection, params_from_iter};

/// What a reply or forward puts before a subject, in the languages mail clients write it
/// (compared without case; `Re[2]:` and `AW(3):` count too).
const REPLY_PREFIXES: &[&str] = &[
    "re", "fw", "fwd", "aw", "wg", "sv", "vs", "antw", "tr", "rif", "enc",
];

/// The ids of the messages listed in `mailbox` (where a pending move puts them, without the
/// hidden ones) that pass `filter`, and those of `keep` listed there whatever marks the filter
/// asks for (they must still hold its text), in `sort` order; equal keys newest first, then by
/// id.
pub(crate) fn listed_ids(
    connection: &Connection,
    mailbox: MailboxId,
    sort: MessageSort,
    filter: &MessageFilter,
    keep: &[MessageId],
) -> Result<Vec<MessageId>, Error> {
    let listed = Listed::new(mailbox, filter, keep);
    let descending = sort.descending;
    match sort.key {
        SortKey::Date => by_date(connection, &listed, descending),
        SortKey::From => keyed(connection, &listed, "from_header", descending, |from| {
            sender_key(Option::<String>::as_deref(&from))
        }),
        SortKey::To => keyed(connection, &listed, "to_header", descending, |to| {
            sender_key(Option::<String>::as_deref(&to))
        }),
        SortKey::Subject => keyed(connection, &listed, "subject", descending, |subject| {
            subject_key(Option::<String>::as_deref(&subject))
        }),
    }
}

/// Messages a list of the unread keeps though they are read by now.
#[derive(Debug, Clone, Copy, Default)]
pub struct KeptMessages<'a> {
    /// Kept while they pass the rest of the filter.
    pub listed: &'a [MessageId],
    /// Those of them that stay whatever other marks the filter asks for.
    pub selected: &'a [MessageId],
}

/// The ids of the unread messages listed in any of `mailboxes` that pass the rest of `filter`,
/// and the messages of `keep` listed there though they are read by now, each once, in `sort` order as
/// [`listed_ids`] orders one mailbox. The kept ones must pass the rest of `filter` too, the
/// selected among them only its text, as [`listed_ids`] keeps them.
///
/// The unread mail comes from its own index, mailbox by mailbox, and the kept messages by their
/// id: a list of the unread never walks the read mail of every folder.
pub(crate) fn unread_ids(
    connection: &Connection,
    mailboxes: &[MailboxId],
    sort: MessageSort,
    filter: &MessageFilter,
    keep: KeptMessages<'_>,
) -> Result<Vec<MessageId>, Error> {
    let column = match sort.key {
        SortKey::Date => "NULL",
        SortKey::From => "from_header",
        SortKey::To => "to_header",
        SortKey::Subject => "subject",
    };
    let mut parameters = vec![
        Value::Text(json_ids(mailboxes.iter().map(|mailbox| mailbox.0))),
        Value::Text(id_list(keep.listed)),
        Value::Text(id_list(keep.selected)),
    ];
    let mut text = "";
    if let Some(expression) = crate::search::quick_filter_expression(&filter.text) {
        text = " AND +id IN (SELECT rowid FROM message_search WHERE message_search MATCH ?4)";
        parameters.push(Value::Text(expression));
    }
    let marks = match (filter.flagged, filter.attachments) {
        (false, false) => "1",
        (true, false) => "flagged = 1",
        (false, true) => "has_attachments = 1",
        (true, true) => "flagged = 1 AND has_attachments = 1",
    };
    // `+coalesce`: the kept messages are found by their id, then checked for their mailbox.
    let mut statement = connection.prepare_cached(&format!(
        "SELECT id, internal_date, {column} FROM messages
         WHERE coalesce(pending_mailbox_id, mailbox_id) IN (SELECT value FROM json_each(?1))
           AND hidden = 0 AND seen = 0 AND {marks}{text}
         UNION
         SELECT id, internal_date, {column} FROM messages
         WHERE id IN (SELECT value FROM json_each(?2)) AND hidden = 0
           AND (({marks}) OR +id IN (SELECT value FROM json_each(?3)))
           AND +coalesce(pending_mailbox_id, mailbox_id) IN (SELECT value FROM json_each(?1)){text}"
    ))?;
    let entries: Vec<(i64, i64, Option<String>)> = statement
        .query_map(params_from_iter(&parameters), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    if sort.key == SortKey::Date {
        let dated = entries
            .into_iter()
            .map(|(id, date, _)| ((date, id), date, id))
            .collect();
        return Ok(sorted(dated, sort.descending));
    }
    let keyed = entries
        .into_iter()
        .map(|(id, date, text)| {
            let key = if sort.key == SortKey::Subject {
                subject_key(text.as_deref())
            } else {
                sender_key(text.as_deref())
            };
            (key, date, id)
        })
        .collect();
    Ok(sorted(keyed, sort.descending))
}

/// What a list query selects: the filter's condition (after `hidden = 0`) and the query's
/// parameters: the mailbox (`?1`), the ids kept whatever the marks asked for (as a JSON array,
/// `?2`) and the FTS5 query of the filter's text (`?3`), as far as the condition uses them.
struct Listed {
    filter: String,
    parameters: Vec<Value>,
}

impl Listed {
    /// The condition of `filter`, to follow `hidden = 0`: empty for every message, else the
    /// marks asked for or one of `keep` (`?2`), and the text in the subject, sender or
    /// recipients (`?3`, through the full-text index).
    fn new(mailbox: MailboxId, filter: &MessageFilter, keep: &[MessageId]) -> Self {
        let marks: Vec<&str> = [
            (filter.unread, "seen = 0"),
            (filter.flagged, "flagged = 1"),
            (filter.attachments, "has_attachments = 1"),
        ]
        .into_iter()
        .filter_map(|(asked, condition)| asked.then_some(condition))
        .collect();
        let text = crate::search::quick_filter_expression(&filter.text);
        let mut sql = String::new();
        let mut parameters = vec![Value::Integer(mailbox.0)];
        if !marks.is_empty() {
            sql = format!(
                " AND (({}) OR id IN (SELECT value FROM json_each(?2)))",
                marks.join(" AND ")
            );
        }
        if let Some(text) = text {
            // `+id`: the mailbox's index finds the rows and the matches are looked up among
            // them, so the plan does not depend on how many messages match.
            sql.push_str(
                " AND +id IN (SELECT rowid FROM message_search WHERE message_search MATCH ?3)",
            );
            // `?2` is bound even where only `?3` is used: SQLite numbers the parameters up to
            // the highest.
            parameters.extend([Value::Text(id_list(keep)), Value::Text(text)]);
        } else if !marks.is_empty() {
            parameters.push(Value::Text(id_list(keep)));
        }
        Self {
            filter: sql,
            parameters,
        }
    }
}

/// `ids` as a JSON array.
fn id_list(ids: &[MessageId]) -> String {
    json_ids(ids.iter().map(|id| id.0))
}

/// `ids` as a JSON array.
fn json_ids(ids: impl Iterator<Item = i64>) -> String {
    let ids: Vec<String> = ids.map(|id| id.to_string()).collect();
    format!("[{}]", ids.join(","))
}

/// By a key made of `column`: every listed message's key (made by `key`), date and id read,
/// then sorted.
fn keyed<T: FromSql, K: Ord>(
    connection: &Connection,
    listed: &Listed,
    column: &str,
    descending: bool,
    key: impl Fn(T) -> K,
) -> Result<Vec<MessageId>, Error> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT id, internal_date, {column} FROM messages
         WHERE coalesce(pending_mailbox_id, mailbox_id) = ?1 AND hidden = 0{}",
        listed.filter
    ))?;
    let read = |row: &rusqlite::Row<'_>| -> rusqlite::Result<(K, i64, i64)> {
        Ok((key(row.get(2)?), row.get(1)?, row.get(0)?))
    };
    let entries: Vec<(K, i64, i64)> = statement
        .query_map(params_from_iter(&listed.parameters), read)?
        .collect::<Result<_, _>>()?;
    Ok(sorted(entries, descending))
}

/// By arrival: the order of the `messages_by_date` index, either way.
fn by_date(
    connection: &Connection,
    listed: &Listed,
    descending: bool,
) -> Result<Vec<MessageId>, Error> {
    let order = if descending {
        "internal_date DESC, id DESC"
    } else {
        "internal_date ASC, id ASC"
    };
    let mut statement = connection.prepare_cached(&format!(
        "SELECT id FROM messages
         WHERE coalesce(pending_mailbox_id, mailbox_id) = ?1 AND hidden = 0{}
         ORDER BY {order}",
        listed.filter
    ))?;
    let read = |row: &rusqlite::Row<'_>| row.get(0).map(MessageId);
    let ids: Vec<MessageId> = statement
        .query_map(params_from_iter(&listed.parameters), read)?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

/// The ids of `entries` (key, date, id) by their key, equal keys newest first, then by id.
fn sorted<K: Ord>(mut entries: Vec<(K, i64, i64)>, descending: bool) -> Vec<MessageId> {
    entries.sort_unstable_by(|(key, date, id), (other_key, other_date, other_id)| {
        let by_key = key.cmp(other_key);
        let by_key = if descending { by_key.reverse() } else { by_key };
        by_key
            .then_with(|| other_date.cmp(date))
            .then_with(|| other_id.cmp(id))
    });
    entries
        .into_iter()
        .map(|(_, _, id)| MessageId(id))
        .collect()
}

/// The sender's name as the list shows it (else the address), to sort by: the first sender
/// of a list, without quotes, case and accents.
pub(crate) fn sender_key(from: Option<&str>) -> String {
    fold(sender_name(from.unwrap_or_default().trim()).trim())
}

/// The display name of the first sender of `from`, else its address.
fn sender_name(from: &str) -> &str {
    if let Some(quoted) = from.strip_prefix('"') {
        return quoted.split('"').next().unwrap_or_default();
    }
    let first = from.split(", ").next().unwrap_or_default();
    match first.split_once('<') {
        Some((name, _)) if !name.trim().is_empty() => name,
        Some((_, address)) => address.split('>').next().unwrap_or_default(),
        None => first,
    }
}

/// A subject to sort by: without the `Re:`, `Fwd:`, `AW:` ... before it, case and accents.
pub(crate) fn subject_key(subject: Option<&str>) -> String {
    let mut rest = subject.unwrap_or_default().trim_start();
    while let Some(after) = without_reply_prefix(rest) {
        rest = after.trim_start();
    }
    fold(rest.trim_end())
}

/// `text` after one reply or forward prefix (`Re:`, `Re[2]:`, `Fwd:` ...), if it starts with one.
fn without_reply_prefix(text: &str) -> Option<&str> {
    let (word, rest) = text.split_once(':')?;
    let word = word.trim_end();
    // A count: `Re[2]`, `AW(3)`.
    let word = match word.strip_suffix([']', ')']) {
        Some(counted) => counted
            .trim_end_matches(|character: char| character.is_ascii_digit())
            .strip_suffix(['[', '('])?
            .trim_end(),
        None => word,
    };
    REPLY_PREFIXES
        .iter()
        .any(|prefix| word.eq_ignore_ascii_case(prefix))
        .then_some(rest)
}

/// `text` in lower case with the accents of Latin letters taken off (`É` is `e`, `ß` is
/// `ss`), so that names and subjects sort as people read them.
pub(crate) fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for character in text.chars().flat_map(char::to_lowercase) {
        match base_letters(character) {
            Some(base) => folded.push_str(base),
            None => folded.push(character),
        }
    }
    folded
}

/// The letters a lower-case accented Latin letter sorts as; None for any other character.
fn base_letters(character: char) -> Option<&'static str> {
    Some(match character {
        'à'..='å' | 'ā' | 'ă' | 'ą' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ð' | 'ď' | 'đ' => "d",
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ß' => "ss",
        'ś' | 'ŝ' | 'ş' | 'š' => "s",
        'ţ' | 'ť' | 'ŧ' => "t",
        'þ' => "th",
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        // Combining accents (a decomposed `é`, the dot `İ` lowers to).
        '\u{300}'..='\u{36f}' => "",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    /// Orders text keys as [`listed_ids`] does.
    fn compare(first: &str, second: &str) -> Ordering {
        fold(first).cmp(&fold(second))
    }

    #[test]
    fn senders_sort_by_their_name_else_their_address() {
        assert_eq!(
            sender_key(Some("Émile Zola <emile@example.org>")),
            "emile zola"
        );
        assert_eq!(
            sender_key(Some("\"Doe, Jane\" <jane@example.org>")),
            "doe, jane"
        );
        assert_eq!(sender_key(Some("<Bob@Example.org>")), "bob@example.org");
        assert_eq!(
            sender_key(Some("carol@example.org, dave@example.org")),
            "carol@example.org"
        );
        assert_eq!(
            sender_key(Some("  Ann <ann@example.org>, Bob <bob@example.org>")),
            "ann"
        );
        assert_eq!(sender_key(None), "");
    }

    #[test]
    fn subjects_sort_without_reply_prefixes_case_and_accents() {
        assert_eq!(subject_key(Some("Re: AW: Fwd: Plan")), "plan");
        assert_eq!(subject_key(Some("RE[2]: wg:Plan ")), "plan");
        assert_eq!(subject_key(Some("Sv(3): Été")), "ete");
        assert_eq!(subject_key(Some("Reply: plan")), "reply: plan");
        assert_eq!(subject_key(Some("Meeting: 10:00")), "meeting: 10:00");
        assert_eq!(subject_key(Some("Re[x]: plan")), "re[x]: plan");
        assert_eq!(subject_key(Some("Re:")), "");
        assert_eq!(subject_key(None), "");
    }

    #[test]
    fn accents_and_case_do_not_change_the_order() {
        assert_eq!(fold("Straße ÆØÅ Łódź"), "strasse aeoa lodz");
        assert_eq!(compare("Ärger", "Apfel"), Ordering::Greater);
        assert_eq!(compare("émile", "Emile"), Ordering::Equal);
        assert_eq!(compare("zoe", "Zoë"), Ordering::Equal);
        assert_eq!(fold("e\u{301}"), "e");
    }

    #[test]
    fn equal_keys_are_newest_first_then_by_id_either_way() {
        let entries = vec![
            ("b".to_owned(), 10, 1),
            ("a".to_owned(), 10, 2),
            ("b".to_owned(), 20, 3),
            ("b".to_owned(), 10, 4),
        ];
        let ids = |sorted: Vec<MessageId>| sorted.into_iter().map(|id| id.0).collect::<Vec<_>>();
        assert_eq!(ids(sorted(entries.clone(), false)), [2, 3, 4, 1]);
        assert_eq!(ids(sorted(entries, true)), [3, 4, 1, 2]);
    }
}
