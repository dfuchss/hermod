//! Which newly stored mail is worth announcing (a desktop notification): the rules, apart from
//! the sync code that stores the mail.

use hermod_core::{Flags, MessageId};
use hermod_protocol::NewMailItem;
use hermod_store::{Envelope, MessageSummary};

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

/// What is new of the messages stored since the last completed sync (`stored`, oldest
/// first): those that arrived since `previous_sync` ([`arrived_since`]; None: all), which the
/// mail rules run on, and the unread ones among them to announce. Their flags are the stored
/// ones as they are now, so mail read elsewhere (or here) meanwhile is no news.
pub(crate) fn sort(
    stored: Vec<MessageSummary>,
    previous_sync: Option<i64>,
) -> (Vec<MessageId>, Vec<NewMailItem>) {
    let arrived: Vec<MessageSummary> = stored
        .into_iter()
        .filter(|message| {
            // 0: the server told no arrival time (and the message no date).
            let received = Some(message.internal_date).filter(|date| *date != 0);
            arrived_since(received, previous_sync)
        })
        .collect();
    let news = arrived
        .iter()
        .filter_map(|message| item(message.id, &message.flags, &message.envelope))
        .collect();
    (
        arrived.into_iter().map(|message| message.id).collect(),
        news,
    )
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

    fn stored(id: i64, internal_date: i64, flags: &[&str]) -> MessageSummary {
        MessageSummary {
            id: MessageId(id),
            uid: hermod_core::Uid(u32::try_from(id).unwrap()),
            flags: flags.iter().copied().collect(),
            internal_date,
            size: 10,
            envelope: Envelope {
                subject: Some(format!("m{id}")),
                ..Envelope::default()
            },
            has_attachments: false,
            mailbox: hermod_core::MailboxId(1),
        }
    }

    #[test]
    fn rules_see_what_arrived_and_unread_mail_of_it_is_news() {
        let previous = 1_800_000_000;
        let stored = vec![
            stored(1, previous - 86_400, &[]),
            stored(2, previous + 5, &["\\Seen"]),
            stored(3, previous + 6, &[]),
            stored(4, 0, &[]),
        ];
        let (fresh, news) = sort(stored.clone(), Some(previous));
        assert_eq!(fresh, [MessageId(2), MessageId(3), MessageId(4)]);
        let announced: Vec<i64> = news.iter().map(|item| item.id).collect();
        assert_eq!(announced, [3, 4]);
        let (fresh, _) = sort(stored, None);
        assert_eq!(fresh.len(), 4, "without a previous sync all of it arrived");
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
