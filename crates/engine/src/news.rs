//! Which newly stored mail is worth announcing (a desktop notification): the rules, apart from
//! the sync code that stores the mail.

use hermod_core::{Flags, MessageId};
use hermod_protocol::NewMailItem;
use hermod_store::Envelope;

/// Whether a sync of `mailbox` may announce the mail it found. Only INBOX counts: Hermod's own
/// copies of sent mail and drafts live in other mailboxes, and a mailbox's first sync (a new
/// account) or a download from scratch after UIDVALIDITY changed is no news.
pub(crate) fn announces(mailbox: &str, first_sync: bool, reset: bool) -> bool {
    mailbox.eq_ignore_ascii_case("INBOX") && !first_sync && !reset
}

/// How long before the previous sync a message may have arrived and still be news: it may have
/// arrived while that sync ran, and the server's clock may differ from this one.
const ARRIVAL_SLACK_SECONDS: i64 = 15 * 60;

/// Whether a message the server received at `received` (its INTERNALDATE, if it told) arrived
/// since the previous sync at `previous_sync`. A message moved into INBOX keeps its arrival
/// time, so mail moved there from another mailbox (by another client, or by Hermod on a server
/// without UIDPLUS, where the move's target downloads it) is no news.
pub(crate) fn arrived_since(received: Option<i64>, previous_sync: Option<i64>) -> bool {
    match (received, previous_sync) {
        (Some(received), Some(previous)) => received >= previous - ARRIVAL_SLACK_SECONDS,
        _ => true,
    }
}

/// The announcement of a stored message; None if it is read already. Only header fields are
/// used, so an encrypted message shows what its (unencrypted) headers say and nothing else.
pub(crate) fn item(id: MessageId, flags: &Flags, envelope: &Envelope) -> Option<NewMailItem> {
    if flags.contains("\\Seen") {
        return None;
    }
    Some(NewMailItem {
        id: id.0,
        from: envelope.from.clone().unwrap_or_default(),
        subject: envelope.subject.clone().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_inbox_syncs_announce() {
        assert!(announces("INBOX", false, false));
        assert!(announces("Inbox", false, false));
        assert!(!announces("Sent", false, false));
        assert!(!announces("Drafts", false, false));
        assert!(!announces("INBOX/Sub", false, false));
    }

    #[test]
    fn the_first_sync_and_a_reset_announce_nothing() {
        assert!(!announces("INBOX", true, false));
        assert!(!announces("INBOX", false, true));
    }

    #[test]
    fn mail_that_arrived_well_before_the_previous_sync_is_no_news() {
        let previous = 1_800_000_000;
        assert!(arrived_since(Some(previous + 5), Some(previous)));
        assert!(arrived_since(Some(previous - 60), Some(previous)));
        assert!(!arrived_since(Some(previous - 86_400), Some(previous)));
        assert!(arrived_since(None, Some(previous)));
        assert!(arrived_since(Some(0), None));
    }

    #[test]
    fn read_messages_are_not_announced() {
        let envelope = Envelope {
            subject: Some("Hello".to_owned()),
            from: Some("Ann <ann@example.org>".to_owned()),
            ..Envelope::default()
        };
        let seen: Flags = ["\\Seen"].into_iter().collect();
        assert_eq!(item(MessageId(1), &seen, &envelope), None);
        let unread = item(MessageId(2), &Flags::default(), &envelope).unwrap();
        assert_eq!(unread.id, 2);
        assert_eq!(unread.from, "Ann <ann@example.org>");
        assert_eq!(unread.subject, "Hello");
    }
}
