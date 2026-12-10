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
