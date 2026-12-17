//! What the search box suggests while typing. In the empty box: the recent searches and every
//! filter key with what it finds. In a word being typed: the keys it starts (`fr` offers
//! `from:`). After a key's colon: its values, i.e. contacts after `from:`, `to:` and `cc:`,
//! folders and their roles after `in:`, account ids after `account:`, days after `after:` and
//! `before:`, and the choices of `is:`, `has:`, `newer_than:` and the like. A leading `-` stays.
//!
//! Pure: the box hands over its text and caret (as byte offsets) and gets the suggestions, and
//! after a choice the new text and where the caret goes. Only the recent searches touch the
//! webview (its local storage).

use hermod_protocol::{
    DatePrecision, FOLDER_ROLES, RecipientSuggestion, SEARCH_KEYS, SearchDate, SearchKey,
    SearchKeyValues, typed_value,
};

/// How many values (folders, contacts, choices) the list shows at most.
const MAX_VALUES: usize = 8;

/// How many recent searches are kept.
const RECENT_LIMIT: usize = 10;

/// Where the recent searches are kept in the webview's local storage, one per line.
const RECENT_SEARCHES: &str = "hermod.recent-searches";

/// What kind of thing a suggestion puts into the box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SuggestionKind {
    /// A whole search typed before; it replaces the text.
    Recent,
    /// A filter key with its colon (`from:`); the value comes next.
    Key,
    /// A value of the key typed (`is:unread`, `in:inbox`).
    Value,
    /// An address after `from:`, `to:` or `cc:`.
    Contact,
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Suggestion {
    pub kind: SuggestionKind,
    /// What the row shows first: `from:`, `unread`, a contact's name.
    pub label: String,
    /// What it means in plain words, or a contact's address.
    pub detail: String,
    /// What it puts in place of the word at the caret (a recent search: of the whole text).
    pub text: String,
}

/// What the box can suggest from besides its text.
#[derive(Clone, Debug, Default)]
pub(crate) struct Sources {
    /// The recent searches, the latest first.
    pub recent: Vec<String>,
    /// The folders as `in:` names them (their decoded paths), without repeats.
    pub folders: Vec<String>,
    /// The account ids, each with what the user knows it by (its address).
    pub accounts: Vec<(String, String)>,
    /// Today, for the dates offered after `after:` and `before:`.
    pub today: Option<SearchDate>,
}

/// The word around the caret, as byte offsets into the text: from the end of the whitespace
/// before it to the start of the whitespace after it (quotes keep a phrase in one word).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Word {
    pub start: usize,
    pub end: usize,
}

/// The word the caret is in or at the end of; an empty word at the caret between two words.
pub(crate) fn word_at(text: &str, caret: usize) -> Word {
    let caret = caret.min(text.len());
    let mut start = None;
    let mut quoted = false;
    for (index, character) in text.char_indices() {
        match start {
            None if character.is_whitespace() => {}
            None => {
                start = Some(index);
                quoted = character == '"';
            }
            Some(_) if character == '"' => quoted = !quoted,
            Some(word_start) if character.is_whitespace() && !quoted => {
                if (word_start..=index).contains(&caret) {
                    return Word {
                        start: word_start,
                        end: index,
                    };
                }
                start = None;
            }
            Some(_) => {}
        }
    }
    match start {
        Some(word_start) if word_start <= caret => Word {
            start: word_start,
            end: text.len(),
        },
        _ => Word {
            start: caret,
            end: caret,
        },
    }
}

/// The part of a word typed before the caret, read as the search does: a `-` that leaves out,
/// then a key and its colon if one was typed, then the value without its quotes.
#[derive(Debug, PartialEq, Eq)]
struct Typed<'a> {
    negated: bool,
    /// The key as typed, without its colon; None while no colon was typed.
    key: Option<&'a str>,
    /// The value after the colon without quotes, or the word itself while no colon was typed.
    value: String,
}

fn typed(before_caret: &str) -> Typed<'_> {
    let (negated, rest) = match before_caret.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, before_caret),
    };
    match rest.split_once(':') {
        Some((key, value)) if !key.is_empty() && !key.contains('"') => Typed {
            negated,
            key: Some(key),
            value: value.replace('"', ""),
        },
        _ => Typed {
            negated,
            key: None,
            value: rest.to_owned(),
        },
    }
}

/// The key `name` names, in any case.
fn search_key(name: &str) -> Option<&'static SearchKey> {
    SEARCH_KEYS
        .iter()
        .find(|key| key.key.eq_ignore_ascii_case(name))
}

/// `-` if the word leaves out.
fn sign(negated: bool) -> &'static str {
    if negated { "-" } else { "" }
}

/// A row that offers `key` (with what it finds).
fn key_suggestion(key: &SearchKey, negated: bool) -> Suggestion {
    Suggestion {
        kind: SuggestionKind::Key,
        label: format!("{}{}:", sign(negated), key.key),
        detail: key.description.to_owned(),
        text: format!("{}{}:", sign(negated), key.key),
    }
}

/// What the list shows for `text` with the caret at byte `caret`. Contacts are not among
/// them: they are asked for ([`contact_query`]) and added with [`contact_suggestions`].
pub(crate) fn suggestions(text: &str, caret: usize, sources: &Sources) -> Vec<Suggestion> {
    if text.trim().is_empty() {
        return empty_box_suggestions(sources);
    }
    let word = word_at(text, caret);
    let caret = caret.clamp(word.start, word.end);
    let before_caret = &text[word.start..caret];
    if before_caret.is_empty() {
        return Vec::new();
    }
    let typed = typed(before_caret);
    match typed.key {
        None => key_suggestions(&typed),
        Some(name) => {
            search_key(name).map_or_default(|key| value_suggestions(key, &typed, sources))
        }
    }
}

/// The empty box: the recent searches, then every key.
fn empty_box_suggestions(sources: &Sources) -> Vec<Suggestion> {
    let recent = sources.recent.iter().map(|search| Suggestion {
        kind: SuggestionKind::Recent,
        label: search.clone(),
        detail: "Recent search".to_owned(),
        text: search.clone(),
    });
    let keys = SEARCH_KEYS.iter().map(|key| key_suggestion(key, false));
    recent.chain(keys).collect()
}

/// A word without a colon: the keys it starts.
fn key_suggestions(typed: &Typed<'_>) -> Vec<Suggestion> {
    // A second `-` or a quote: a word to search for, not a key.
    if typed.value.starts_with('-') || typed.value.contains('"') {
        return Vec::new();
    }
    let partial = typed.value.to_ascii_lowercase();
    SEARCH_KEYS
        .iter()
        .filter(|key| key.key.starts_with(&partial))
        .map(|key| key_suggestion(key, typed.negated))
        .collect()
}

/// After the colon of `key`: its values that match what is typed, but not what is typed in
/// full already.
fn value_suggestions(key: &SearchKey, typed: &Typed<'_>, sources: &Sources) -> Vec<Suggestion> {
    let partial = typed.value.to_lowercase();
    let found = match key.values {
        SearchKeyValues::Words | SearchKeyValues::Address => Vec::new(),
        SearchKeyValues::Choices(choices) => choice_values(choices, &partial),
        SearchKeyValues::Folder => folder_values(&sources.folders, &partial),
        SearchKeyValues::Account => account_values(&sources.accounts, &partial),
        SearchKeyValues::Date => date_values(sources.today, &partial),
    };
    found
        .into_iter()
        // What is typed already needs no suggestion.
        .filter(|(value, _)| !value.eq_ignore_ascii_case(&typed.value))
        .take(MAX_VALUES)
        .map(|(value, detail)| Suggestion {
            kind: SuggestionKind::Value,
            text: format!("{}{}:{}", sign(typed.negated), key.key, typed_value(&value)),
            label: value,
            detail,
        })
        .collect()
}

/// The choices that start with `partial`, each with what it finds.
fn choice_values(choices: &[(&str, &str)], partial: &str) -> Vec<(String, String)> {
    choices
        .iter()
        .filter(|(choice, _)| choice.to_lowercase().starts_with(partial))
        .map(|(choice, detail)| ((*choice).to_owned(), (*detail).to_owned()))
        .collect()
}

/// The folder roles that start with `partial`, then the folders whose names hold it.
fn folder_values(folders: &[String], partial: &str) -> Vec<(String, String)> {
    FOLDER_ROLES
        .iter()
        .filter(|(role, _)| role.starts_with(partial))
        .map(|(role, detail)| ((*role).to_owned(), (*detail).to_owned()))
        .chain(
            folders
                .iter()
                .filter(|folder| folder.to_lowercase().contains(partial))
                .map(|folder| (folder.clone(), "Folder".to_owned())),
        )
        .collect()
}

/// The accounts whose id or address holds `partial`, each with its address.
fn account_values(accounts: &[(String, String)], partial: &str) -> Vec<(String, String)> {
    accounts
        .iter()
        .filter(|(id, address)| {
            id.to_lowercase().contains(partial) || address.to_lowercase().contains(partial)
        })
        .cloned()
        .collect()
}

/// The [`dates`] around `today` that start with `partial`.
fn date_values(today: Option<SearchDate>, partial: &str) -> Vec<(String, String)> {
    today
        .map_or_default(dates)
        .into_iter()
        .filter(|(date, _)| date.starts_with(partial))
        .map(|(date, detail)| (date, detail.to_owned()))
        .collect()
}

/// The days offered after `after:` and `before:`: today, this month, this year, last year.
fn dates(today: SearchDate) -> Vec<(String, &'static str)> {
    let month = SearchDate {
        precision: DatePrecision::Month,
        ..today
    };
    let year = SearchDate {
        precision: DatePrecision::Year,
        ..today
    };
    let last_year = SearchDate {
        year: today.year - 1,
        ..year
    };
    vec![
        (today.to_string(), "today"),
        (month.to_string(), "this month"),
        (year.to_string(), "this year"),
        (last_year.to_string(), "last year"),
    ]
}

/// What to ask the address book for: the value typed after `from:`, `to:` or `cc:`, once it
/// has a character; None otherwise.
pub(crate) fn contact_query(text: &str, caret: usize) -> Option<String> {
    let word = word_at(text, caret);
    let caret = caret.clamp(word.start, word.end);
    let typed = typed(&text[word.start..caret]);
    let key = search_key(typed.key?)?;
    let query = typed.value.trim();
    (key.values == SearchKeyValues::Address && !query.is_empty()).then(|| query.to_owned())
}

/// The rows for the contacts `found` for the word at the caret (see [`contact_query`]): each
/// puts in its address.
pub(crate) fn contact_suggestions(
    text: &str,
    caret: usize,
    found: &[RecipientSuggestion],
) -> Vec<Suggestion> {
    let word = word_at(text, caret);
    let caret = caret.clamp(word.start, word.end);
    let typed = typed(&text[word.start..caret]);
    let Some(key) = typed.key.and_then(search_key) else {
        return Vec::new();
    };
    found
        .iter()
        .take(MAX_VALUES)
        .map(|contact| Suggestion {
            kind: SuggestionKind::Contact,
            label: contact
                .name
                .clone()
                .unwrap_or_else(|| contact.email.clone()),
            detail: contact.email.clone(),
            text: format!(
                "{}{}:{}",
                sign(typed.negated),
                key.key,
                typed_value(&contact.email)
            ),
        })
        .collect()
}

/// The text after taking `suggestion` with the caret at byte `caret`, and the new caret. A
/// recent search replaces the whole text. A key replaces the word and leaves the caret after
/// its colon, for the value. A value or a contact replaces the word and is followed by a
/// space, the caret after it, ready for the next word.
pub(crate) fn take(text: &str, caret: usize, suggestion: &Suggestion) -> (String, usize) {
    if suggestion.kind == SuggestionKind::Recent {
        return (suggestion.text.clone(), suggestion.text.len());
    }
    let word = word_at(text, caret);
    let before = &text[..word.start];
    let after = &text[word.end..];
    if suggestion.kind == SuggestionKind::Key {
        let caret = before.len() + suggestion.text.len();
        return (format!("{before}{}{after}", suggestion.text), caret);
    }
    let after = after.strip_prefix(' ').unwrap_or(after);
    let caret = before.len() + suggestion.text.len() + 1;
    (format!("{before}{} {after}", suggestion.text), caret)
}

/// The byte offset of the UTF-16 offset `utf16` in `text` (an input's caret counts UTF-16).
pub(crate) fn byte_offset(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        if units >= utf16 {
            return index;
        }
        units += character.len_utf16();
    }
    text.len()
}

/// The UTF-16 offset of byte `byte` of `text`, for the input's caret.
pub(crate) fn utf16_offset(text: &str, byte: usize) -> usize {
    text.get(..byte).map_or_else(
        || text.encode_utf16().count(),
        |head| head.encode_utf16().count(),
    )
}

/// `recent` with `search` as the latest: trimmed, earlier copies of it dropped, at most
/// [`RECENT_LIMIT`]. An empty search changes nothing.
pub(crate) fn remembered(recent: &[String], search: &str) -> Vec<String> {
    let search = search.trim();
    if search.is_empty() {
        return recent.to_vec();
    }
    std::iter::once(search.to_owned())
        .chain(recent.iter().filter(|old| *old != search).cloned())
        .take(RECENT_LIMIT)
        .collect()
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window().and_then(|window| window.local_storage().ok().flatten())
}

/// The recent searches kept in the webview, the latest first.
pub(crate) fn load_recent() -> Vec<String> {
    storage()
        .and_then(|storage| storage.get_item(RECENT_SEARCHES).ok().flatten())
        .map_or_default(|text| {
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned)
                .collect()
        })
}

/// Keeps `recent` in the webview.
pub(crate) fn save_recent(recent: &[String]) {
    if let Some(storage) = storage() {
        let _ = storage.set_item(RECENT_SEARCHES, &recent.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_protocol::SuggestionSource;

    fn sources() -> Sources {
        Sources {
            recent: vec!["invoice".to_owned(), "from:anna".to_owned()],
            folders: vec!["Archive/2026".to_owned(), "Sent Items".to_owned()],
            accounts: vec![("work".to_owned(), "me@work.example".to_owned())],
            today: Some(SearchDate {
                year: 2026,
                month: 12,
                day: 17,
                precision: DatePrecision::Day,
            }),
        }
    }

    fn texts(text: &str) -> Vec<String> {
        let found = suggestions(text, text.len(), &sources());
        found
            .into_iter()
            .map(|suggestion| suggestion.text)
            .collect()
    }

    #[test]
    fn the_word_at_the_caret_keeps_quoted_phrases_together() {
        assert_eq!(word_at("ab cd", 1), Word { start: 0, end: 2 });
        assert_eq!(word_at("ab cd", 2), Word { start: 0, end: 2 });
        assert_eq!(word_at("ab cd", 4), Word { start: 3, end: 5 });
        assert_eq!(word_at("ab  cd", 3), Word { start: 3, end: 3 });
        assert_eq!(word_at("ab ", 3), Word { start: 3, end: 3 });
        assert_eq!(word_at("in:\"Sent It", 11), Word { start: 0, end: 11 });
        assert_eq!(word_at("x in:\"a b\" y", 7), Word { start: 2, end: 10 });
        assert_eq!(word_at("", 0), Word { start: 0, end: 0 });
    }

    #[test]
    fn an_empty_box_offers_the_recent_searches_then_every_key() {
        let found = suggestions("", 0, &sources());
        assert_eq!(found.len(), 2 + SEARCH_KEYS.len());
        assert_eq!(found[0].kind, SuggestionKind::Recent);
        assert_eq!(found[0].text, "invoice");
        assert_eq!(found[2].text, "from:");
        assert_eq!(found[2].detail, "sender contains");
        // Between two words nothing pops up: Enter and ↓ keep their meaning.
        assert_eq!(suggestions("invoice ", 8, &sources()), []);
    }

    #[test]
    fn a_partial_key_offers_the_keys_it_starts() {
        assert_eq!(texts("fr"), ["from:"]);
        assert_eq!(texts("invoice A"), ["account:", "after:"]);
        assert_eq!(texts("-i"), ["-is:", "-in:"]);
        assert_eq!(texts("invoice"), [""; 0]);
        assert_eq!(texts("\"fr"), [""; 0]);
        assert_eq!(texts("--fr"), [""; 0]);
    }

    #[test]
    fn after_a_key_its_values() {
        assert_eq!(
            texts("is:"),
            ["is:unread", "is:read", "is:flagged", "is:answered"]
        );
        assert_eq!(texts("is:un"), ["is:unread"]);
        assert!(texts("is:unread").is_empty(), "typed in full");
        assert_eq!(texts("-has:"), ["-has:attachment"]);
        assert_eq!(
            texts("newer_than:"),
            [
                "newer_than:1d",
                "newer_than:7d",
                "newer_than:1m",
                "newer_than:1y"
            ]
        );
        assert_eq!(texts("after:2026-"), ["after:2026-12-17", "after:2026-12"]);
        assert_eq!(
            texts("before:"),
            [
                "before:2026-12-17",
                "before:2026-12",
                "before:2026",
                "before:2025"
            ]
        );
        assert_eq!(texts("account:w"), ["account:work"]);
        assert_eq!(texts("subject:"), [""; 0]);
        assert_eq!(texts("nokey:"), [""; 0]);
    }

    #[test]
    fn folders_are_offered_by_role_and_name_and_quoted_with_spaces() {
        assert_eq!(texts("in:se"), ["in:sent", "in:\"Sent Items\""]);
        assert_eq!(texts("in:2026"), ["in:Archive/2026"]);
        assert_eq!(texts("IN:inb"), ["in:inbox"]);
    }

    #[test]
    fn contacts_are_asked_for_after_an_address_key() {
        assert_eq!(contact_query("from:an", 7), Some("an".to_owned()));
        assert_eq!(
            contact_query("x -cc:\"Anna B", 13),
            Some("Anna B".to_owned())
        );
        assert_eq!(contact_query("from:", 5), None);
        assert_eq!(contact_query("subject:an", 10), None);
        assert_eq!(contact_query("anna", 4), None);
        let found = [RecipientSuggestion {
            name: Some("Anna Berg".to_owned()),
            email: "anna@example.org".to_owned(),
            source: SuggestionSource::Contact,
        }];
        let rows = contact_suggestions("-to:an", 6, &found);
        assert_eq!(rows[0].label, "Anna Berg");
        assert_eq!(rows[0].text, "-to:anna@example.org");
    }

    #[test]
    fn taking_a_suggestion_edits_only_the_word_at_the_caret() {
        let key = &suggestions("invoice fr", 10, &sources())[0];
        assert_eq!(
            take("invoice fr", 10, key),
            ("invoice from:".to_owned(), 13)
        );
        let value = &suggestions("is:un march", 5, &sources())[0];
        assert_eq!(
            take("is:un march", 5, value),
            ("is:unread march".to_owned(), 10)
        );
        let folder = &suggestions("in:sent", 7, &sources())[0];
        assert_eq!(folder.text, "in:\"Sent Items\"");
        assert_eq!(
            take("in:sent", 7, folder),
            ("in:\"Sent Items\" ".to_owned(), 16)
        );
        let recent = &suggestions("", 0, &sources())[1];
        assert_eq!(take("", 0, recent), ("from:anna".to_owned(), 9));
    }

    #[test]
    fn carets_convert_between_utf16_and_bytes() {
        let text = "Straße 😀 x";
        assert_eq!(byte_offset(text, 4), 4);
        assert_eq!(byte_offset(text, 5), 6);
        assert_eq!(byte_offset(text, 6), 7);
        assert_eq!(byte_offset(text, 9), 12);
        assert_eq!(byte_offset(text, 99), text.len());
        assert_eq!(utf16_offset(text, 12), 9);
        assert_eq!(utf16_offset(text, text.len()), 11);
    }

    #[test]
    fn recent_searches_are_trimmed_unique_and_few() {
        let recent = remembered(&["a".to_owned(), "b".to_owned()], " b ");
        assert_eq!(recent, ["b", "a"]);
        assert_eq!(remembered(&recent, "  "), recent);
        let many: Vec<String> = (0..20).map(|index| index.to_string()).collect();
        let kept = remembered(&many, "new");
        assert_eq!(kept.len(), RECENT_LIMIT);
        assert_eq!(kept[0], "new");
    }
}
