//! Wire form of the commands the sync sends that async-imap has no typed method for.

use crate::capabilities::ChangeDetection;
use crate::error::{ImapError, Result};
use crate::types::{KnownMailboxState, ModSeq};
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Uid, UidValidity};

    const KNOWN: KnownMailboxState = KnownMailboxState {
        uid_validity: UidValidity(3_857_529_045),
        highest_modseq: ModSeq(20_010_715_194_045_000),
    };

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

    #[test]
    fn fetch_raw_peeks() {
        let uids = UidSet::from_uids(&[Uid(4), Uid(5)]).unwrap();
        assert_eq!(
            fetch_raw_command(&uids),
            "UID FETCH 4:5 (UID INTERNALDATE BODY.PEEK[])"
        );
    }
}
