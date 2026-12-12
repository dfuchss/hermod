//! Wire form of the commands the sync sends that async-imap has no typed method for.

use crate::capabilities::ChangeDetection;
use crate::error::{ImapError, Result};
use crate::types::{FlagAction, KnownMailboxState, ModSeq, SearchKey, Uid};
use crate::uid_set::UidSet;

/// Quotes a mailbox name as an IMAP quoted string. Names come from LIST, so they are already
/// in modified UTF-7; only `\` and `"` need escaping, and line breaks cannot be sent at all.
pub(crate) fn quote_mailbox_name(name: &str) -> Result<String> {
    if name.contains(['\r', '\n']) {
        return Err(ImapError::InvalidMailboxName);
    }
    let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

/// `UID SEARCH HEADER Message-ID "<text>"`: the messages whose Message-ID contains `text`
/// (printable ASCII, as Message-IDs are; anything else would need a CHARSET).
pub(crate) fn search_message_id_command(text: &str) -> Result<String> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(ImapError::InvalidSearchText(text.to_owned()));
    }
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("UID SEARCH HEADER Message-ID \"{escaped}\""))
}

/// `EXAMINE` (read-only SELECT) with the parameter the change detection needs:
/// QRESYNC with the known state, else CONDSTORE so the server reports HIGHESTMODSEQ.
pub(crate) fn examine_command(
    mailbox: &str,
    change_detection: ChangeDetection,
    known_state: Option<KnownMailboxState>,
) -> Result<String> {
    let quoted = quote_mailbox_name(mailbox)?;
    let parameter = match (change_detection, known_state) {
        (ChangeDetection::QuickResync, Some(known)) => format!(
            " (QRESYNC ({} {}))",
            known.uid_validity.0, known.highest_modseq.0
        ),
        (ChangeDetection::QuickResync | ChangeDetection::ConditionalStore, _) => {
            " (CONDSTORE)".to_owned()
        }
        (ChangeDetection::UidAndFlagDiff, _) => String::new(),
    };
    Ok(format!("EXAMINE {quoted}{parameter}"))
}

/// `UID FETCH <set> (UID FLAGS [MODSEQ]) [(CHANGEDSINCE <modseq> [VANISHED])]`.
/// Without CONDSTORE `changed_since` is dropped, so the caller gets all flags (a superset).
pub(crate) fn fetch_flags_command(
    uids: &UidSet,
    change_detection: ChangeDetection,
    changed_since: Option<ModSeq>,
) -> String {
    match (change_detection, changed_since) {
        (ChangeDetection::UidAndFlagDiff, _) => format!("UID FETCH {uids} (UID FLAGS)"),
        (_, None) => format!("UID FETCH {uids} (UID FLAGS MODSEQ)"),
        (ChangeDetection::ConditionalStore, Some(modseq)) => {
            format!(
                "UID FETCH {uids} (UID FLAGS MODSEQ) (CHANGEDSINCE {})",
                modseq.0
            )
        }
        (ChangeDetection::QuickResync, Some(modseq)) => format!(
            "UID FETCH {uids} (UID FLAGS MODSEQ) (CHANGEDSINCE {} VANISHED)",
            modseq.0
        ),
    }
}

/// `UID FETCH <set> (UID INTERNALDATE BODY.PEEK[])`: the complete message without setting
/// `\Seen`.
pub(crate) fn fetch_raw_command(uids: &UidSet) -> String {
    format!("UID FETCH {uids} (UID INTERNALDATE BODY.PEEK[])")
}

/// `UID FETCH <uid> (UID BODY.PEEK[]<offset.length>)`: one piece of a message (RFC 3501
/// partial fetch), for downloading a large one piece by piece, without setting `\Seen`.
pub(crate) fn fetch_partial_command(uid: Uid, offset: u32, length: u32) -> String {
    format!("UID FETCH {} (UID BODY.PEEK[]<{offset}.{length}>)", uid.0)
}

/// `UID FETCH <set> (UID INTERNALDATE BODY.PEEK[HEADER])`: the header of messages too large
/// to download, without marking them seen.
pub(crate) fn fetch_headers_command(uids: &UidSet) -> String {
    format!("UID FETCH {uids} (UID INTERNALDATE BODY.PEEK[HEADER])")
}

/// `UID FETCH <set> (UID RFC822.SIZE)`: how large the messages are, to download them in
/// batches of bounded size.
pub(crate) fn fetch_sizes_command(uids: &UidSet) -> String {
    format!("UID FETCH {uids} (UID RFC822.SIZE INTERNALDATE)")
}

/// `UID SEARCH [CHARSET UTF-8] <keys>`: all keys must hold. Text goes in quotes while it is
/// ASCII; other text needs `CHARSET UTF-8`, and goes as a non-synchronizing literal when the
/// server takes those (`literal_plus`: LITERAL+, RFC 7888), else quoted (which servers such
/// as Dovecot read as UTF-8). Text with a line break or NUL is refused.
pub(crate) fn search_command(keys: &[SearchKey], literal_plus: bool) -> Result<String> {
    let texts = keys.iter().filter_map(|key| match key {
        SearchKey::Text(text)
        | SearchKey::From(text)
        | SearchKey::To(text)
        | SearchKey::Subject(text) => Some(text),
        _ => None,
    });
    let mut utf8 = false;
    for text in texts {
        if text.is_empty() || text.contains(['\r', '\n', '\0']) {
            return Err(ImapError::InvalidSearchText(text.clone()));
        }
        utf8 |= !text.is_ascii();
    }
    let string = |text: &str| {
        if !text.is_ascii() && literal_plus {
            format!("{{{}+}}\r\n{text}", text.len())
        } else {
            format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
        }
    };
    let mut command = "UID SEARCH".to_owned();
    if utf8 {
        command.push_str(" CHARSET UTF-8");
    }
    if keys.is_empty() {
        command.push_str(" ALL");
    }
    for key in keys {
        let part = match key {
            SearchKey::Text(text) => format!("TEXT {}", string(text)),
            SearchKey::From(text) => format!("FROM {}", string(text)),
            SearchKey::To(text) => format!("OR TO {} CC {}", string(text), string(text)),
            SearchKey::Subject(text) => format!("SUBJECT {}", string(text)),
            SearchKey::Unseen => "UNSEEN".to_owned(),
            SearchKey::Flagged => "FLAGGED".to_owned(),
            SearchKey::Since(seconds) => format!("SINCE {}", search_date(*seconds)?),
            SearchKey::Before(seconds) => format!("BEFORE {}", search_date(*seconds)?),
        };
        command.push(' ');
        command.push_str(&part);
    }
    Ok(command)
}

/// The IMAP `date` (e.g. `1-Feb-1994`) of the UTC day of `seconds`.
fn search_date(seconds: i64) -> Result<String> {
    let timestamp = jiff::Timestamp::from_second(seconds)
        .map_err(|_| ImapError::InvalidSearchText(seconds.to_string()))?;
    Ok(jiff::tz::Offset::UTC
        .to_datetime(timestamp)
        .strftime("%-d-%b-%Y")
        .to_string())
}

/// `SELECT` (read-write, for changes). Plain: CONDSTORE is enabled by `UNCHANGEDSINCE` itself.
pub(crate) fn select_command(mailbox: &str) -> Result<String> {
    Ok(format!("SELECT {}", quote_mailbox_name(mailbox)?))
}

/// `UID STORE <uids> [(UNCHANGEDSINCE <modseq>)] +FLAGS|-FLAGS (<flags>)`. Not `.SILENT`: the
/// answer carries the new flags (and modseq) the caller records.
pub(crate) fn store_command(
    uids: &UidSet,
    action: FlagAction,
    flags: &[String],
    unchanged_since: Option<ModSeq>,
) -> Result<String> {
    let flag_list = flag_list(flags)?;
    let condition = unchanged_since.map_or_else(String::new, |modseq| {
        format!(" (UNCHANGEDSINCE {})", modseq.0)
    });
    let sign = match action {
        FlagAction::Add => '+',
        FlagAction::Remove => '-',
    };
    Ok(format!(
        "UID STORE {uids}{condition} {sign}FLAGS {flag_list}"
    ))
}

/// `UID COPY <uids> <mailbox>` or `UID MOVE <uids> <mailbox>`.
pub(crate) fn transfer_command(verb: &str, uids: &UidSet, target: &str) -> Result<String> {
    Ok(format!("UID {verb} {uids} {}", quote_mailbox_name(target)?))
}

/// `CREATE <mailbox>`.
pub(crate) fn create_command(mailbox: &str) -> Result<String> {
    Ok(format!("CREATE {}", quote_mailbox_name(mailbox)?))
}

/// `RENAME <mailbox> <new name>`.
pub(crate) fn rename_command(from: &str, to: &str) -> Result<String> {
    Ok(format!(
        "RENAME {} {}",
        quote_mailbox_name(from)?,
        quote_mailbox_name(to)?
    ))
}

/// `DELETE <mailbox>`.
pub(crate) fn delete_command(mailbox: &str) -> Result<String> {
    Ok(format!("DELETE {}", quote_mailbox_name(mailbox)?))
}

/// `APPEND <mailbox> (<flags>) {<length>}`; the message follows as a synchronizing literal.
pub(crate) fn append_command(
    mailbox: &str,
    flags: &[String],
    internal_date: Option<i64>,
    length: usize,
) -> Result<String> {
    let date = internal_date
        .and_then(|seconds| jiff::Timestamp::from_second(seconds).ok())
        .map_or_else(String::new, |timestamp| {
            format!(" \"{}\"", timestamp.strftime("%d-%b-%Y %H:%M:%S +0000"))
        });
    Ok(format!(
        "APPEND {} {}{date} {{{length}}}",
        quote_mailbox_name(mailbox)?,
        flag_list(flags)?
    ))
}

/// Whether `flag` can be sent as an IMAP flag: one atom, optionally after `\`. Flags come
/// from the user interface, so this keeps anything from being injected into a command.
pub fn is_valid_flag(flag: &str) -> bool {
    let is_atom_char = |character: char| {
        character.is_ascii_graphic()
            && !matches!(character, '(' | ')' | '{' | '%' | '*' | '"' | '\\' | ']')
    };
    let name = flag.strip_prefix('\\').unwrap_or(flag);
    !name.is_empty() && name.chars().all(is_atom_char)
}

/// `(\Seen $Label)`; fails on a flag that is not [valid](is_valid_flag).
fn flag_list(flags: &[String]) -> Result<String> {
    if let Some(invalid) = flags.iter().find(|flag| !is_valid_flag(flag)) {
        return Err(ImapError::InvalidFlag(invalid.clone()));
    }
    Ok(format!("({})", flags.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Uid, UidValidity};

    const KNOWN: KnownMailboxState = KnownMailboxState {
        uid_validity: UidValidity(3_857_529_045),
        highest_modseq: ModSeq(20_010_715_194_045_000),
    };

    #[test]
    fn message_id_searches_are_quoted_and_ascii_only() {
        assert_eq!(
            search_message_id_command("draft.1.2@example.org").unwrap(),
            "UID SEARCH HEADER Message-ID \"draft.1.2@example.org\""
        );
        assert_eq!(
            search_message_id_command(r#"a"b\c"#).unwrap(),
            r#"UID SEARCH HEADER Message-ID "a\"b\\c""#
        );
        for bad in ["", "a b", "a\r\nb", "grüße"] {
            assert!(search_message_id_command(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn search_commands_quote_ascii_and_send_utf8_as_literals() {
        let keys = [
            SearchKey::Text(r#"q3 "report""#.to_owned()),
            SearchKey::From("ann".to_owned()),
            SearchKey::To("bob".to_owned()),
            SearchKey::Unseen,
            SearchKey::Since(1_700_000_000),
            SearchKey::Before(1_700_086_400),
        ];
        assert_eq!(
            search_command(&keys, false).unwrap(),
            r#"UID SEARCH TEXT "q3 \"report\"" FROM "ann" OR TO "bob" CC "bob" UNSEEN SINCE 14-Nov-2023 BEFORE 15-Nov-2023"#
        );
        let utf8 = [SearchKey::Subject("grüße".to_owned()), SearchKey::Flagged];
        assert_eq!(
            search_command(&utf8, true).unwrap(),
            "UID SEARCH CHARSET UTF-8 SUBJECT {7+}\r\ngrüße FLAGGED"
        );
        assert_eq!(
            search_command(&utf8, false).unwrap(),
            "UID SEARCH CHARSET UTF-8 SUBJECT \"grüße\" FLAGGED"
        );
        assert_eq!(search_command(&[], false).unwrap(), "UID SEARCH ALL");
        for bad in ["", "a\r\nb", "a\0"] {
            assert!(search_command(&[SearchKey::Text(bad.to_owned())], true).is_err());
        }
    }

    #[test]
    fn quotes_and_escapes_mailbox_names() {
        assert_eq!(quote_mailbox_name("INBOX").unwrap(), r#""INBOX""#);
        assert_eq!(
            quote_mailbox_name(r#"Say "hi" \o/"#).unwrap(),
            r#""Say \"hi\" \\o/""#
        );
    }

    #[test]
    fn rejects_line_breaks_in_mailbox_names() {
        assert!(matches!(
            quote_mailbox_name("INBOX\r\nA1 DELETE INBOX"),
            Err(ImapError::InvalidMailboxName)
        ));
    }

    #[test]
    fn examine_with_qresync_sends_known_state() {
        let command = examine_command("INBOX", ChangeDetection::QuickResync, Some(KNOWN)).unwrap();
        assert_eq!(
            command,
            r#"EXAMINE "INBOX" (QRESYNC (3857529045 20010715194045000))"#
        );
    }

    #[test]
    fn examine_without_known_state_enables_condstore() {
        for detection in [
            ChangeDetection::QuickResync,
            ChangeDetection::ConditionalStore,
        ] {
            let command = examine_command("INBOX", detection, None).unwrap();
            assert_eq!(command, r#"EXAMINE "INBOX" (CONDSTORE)"#);
        }
        let command =
            examine_command("INBOX", ChangeDetection::ConditionalStore, Some(KNOWN)).unwrap();
        assert_eq!(command, r#"EXAMINE "INBOX" (CONDSTORE)"#);
    }

    #[test]
    fn plain_examine() {
        let command =
            examine_command("Sent", ChangeDetection::UidAndFlagDiff, Some(KNOWN)).unwrap();
        assert_eq!(command, r#"EXAMINE "Sent""#);
    }

    #[test]
    fn fetch_flags_per_change_detection() {
        let all = UidSet::all();
        let since = Some(ModSeq(77));
        assert_eq!(
            fetch_flags_command(&all, ChangeDetection::UidAndFlagDiff, since),
            "UID FETCH 1:* (UID FLAGS)"
        );
        assert_eq!(
            fetch_flags_command(&all, ChangeDetection::ConditionalStore, None),
            "UID FETCH 1:* (UID FLAGS MODSEQ)"
        );
        assert_eq!(
            fetch_flags_command(&all, ChangeDetection::ConditionalStore, since),
            "UID FETCH 1:* (UID FLAGS MODSEQ) (CHANGEDSINCE 77)"
        );
        assert_eq!(
            fetch_flags_command(&all, ChangeDetection::QuickResync, since),
            "UID FETCH 1:* (UID FLAGS MODSEQ) (CHANGEDSINCE 77 VANISHED)"
        );
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn one(uid: u32) -> UidSet {
        UidSet::from_uids(&[Uid(uid)]).unwrap()
    }

    #[test]
    fn store_with_and_without_condition() {
        let flags = strings(&["\\Seen", "$Label1"]);
        assert_eq!(
            store_command(&one(5), FlagAction::Add, &flags, None).unwrap(),
            "UID STORE 5 +FLAGS (\\Seen $Label1)"
        );
        let several = UidSet::from_uids(&[Uid(5), Uid(6), Uid(9)]).unwrap();
        assert_eq!(
            store_command(&several, FlagAction::Remove, &flags[..1], Some(ModSeq(12))).unwrap(),
            "UID STORE 5:6,9 (UNCHANGEDSINCE 12) -FLAGS (\\Seen)"
        );
    }

    #[test]
    fn folder_commands_quote_their_names() {
        assert_eq!(
            create_command("Projects/Q&AQ-").unwrap(),
            "CREATE \"Projects/Q&AQ-\""
        );
        assert_eq!(
            rename_command("A \"b\"", "C\\d").unwrap(),
            "RENAME \"A \\\"b\\\"\" \"C\\\\d\""
        );
        assert_eq!(delete_command("Old").unwrap(), "DELETE \"Old\"");
        assert!(create_command("x\r\nA1 LOGOUT").is_err());
        assert!(rename_command("a", "b\n").is_err());
    }

    #[test]
    fn flags_cannot_inject_commands() {
        for bad in ["", "\\", "two words", "\\Seen)\r\nA1 LOGOUT", "{5}", "x\\y"] {
            assert!(
                matches!(
                    store_command(&one(1), FlagAction::Add, &strings(&[bad]), None),
                    Err(ImapError::InvalidFlag(_))
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn copy_move_and_append() {
        assert_eq!(
            transfer_command("MOVE", &one(9), "Trash").unwrap(),
            r#"UID MOVE 9 "Trash""#
        );
        assert_eq!(
            append_command("Sent", &strings(&["\\Seen"]), None, 120).unwrap(),
            r#"APPEND "Sent" (\Seen) {120}"#
        );
        assert_eq!(
            append_command("INBOX", &[], Some(820_631_134), 7).unwrap(),
            r#"APPEND "INBOX" () "03-Jan-1996 01:05:34 +0000" {7}"#
        );
        assert_eq!(select_command("INBOX").unwrap(), r#"SELECT "INBOX""#);
    }

    #[test]
    fn fetch_sizes_asks_for_sizes_and_arrival_only() {
        let uids = UidSet::from_uids(&[Uid(4), Uid(9)]).unwrap();
        assert_eq!(
            fetch_sizes_command(&uids),
            "UID FETCH 4,9 (UID RFC822.SIZE INTERNALDATE)"
        );
    }

    #[test]
    fn fetch_raw_peeks() {
        let uids = UidSet::from_uids(&[Uid(4), Uid(5)]).unwrap();
        assert_eq!(
            fetch_raw_command(&uids),
            "UID FETCH 4:5 (UID INTERNALDATE BODY.PEEK[])"
        );
    }

    #[test]
    fn fetch_partial_peeks_at_one_piece() {
        assert_eq!(
            fetch_partial_command(Uid(7), 1_048_576, 1_048_576),
            "UID FETCH 7 (UID BODY.PEEK[]<1048576.1048576>)"
        );
    }
}
