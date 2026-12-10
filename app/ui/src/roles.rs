//! The mailboxes actions move mail to, found as the engine finds them: by RFC 6154 special use,
//! else by a common name. The UI uses this to enable Archive and Junk and to word Delete.

use hermod_protocol::MailboxSummary;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Inbox,
    Archive,
    Junk,
    Trash,
}

impl Role {
    fn special_use(self) -> Option<&'static str> {
        match self {
            Self::Inbox => None,
            Self::Archive => Some("\\Archive"),
            Self::Junk => Some("\\Junk"),
            Self::Trash => Some("\\Trash"),
        }
    }

    /// The names the engine falls back to (`MailboxRole` in the engine's operations).
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Inbox => &["INBOX"],
            Self::Archive => &["Archive", "Archives", "Archiv"],
            Self::Junk => &["Junk", "Spam", "Junk E-mail", "Junk Email"],
            Self::Trash => &["Trash"],
        }
    }

    /// The name the user knows the mailbox by.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            other => other.names()[0],
        }
    }
}

/// The account's mailbox with `role`, if it has one.
pub(crate) fn find(mailboxes: &[MailboxSummary], role: Role) -> Option<&MailboxSummary> {
    let by_use = role.special_use().and_then(|special_use| {
        mailboxes.iter().find(|mailbox| {
            mailbox
                .special_use
                .as_deref()
                .is_some_and(|known| known.eq_ignore_ascii_case(special_use))
        })
    });
    by_use.or_else(|| {
        role.names().iter().find_map(|name| {
            let exact = mailboxes
                .iter()
                .find(|mailbox| mailbox.name.eq_ignore_ascii_case(name));
            exact.or_else(|| {
                mailboxes
                    .iter()
                    .find(|mailbox| unprefixed(&mailbox.name).eq_ignore_ascii_case(name))
            })
        })
    })
}

/// Prefixes the engine skips too: folders under INBOX (Courier) or `[Gmail]`.
const PREFIXES: [&str; 4] = ["INBOX.", "INBOX/", "[Gmail]/", "[Google Mail]/"];

fn unprefixed(name: &str) -> &str {
    PREFIXES
        .iter()
        .find_map(|prefix| {
            name.get(..prefix.len())
                .filter(|head| head.eq_ignore_ascii_case(prefix))
                .map(|_| &name[prefix.len()..])
        })
        .unwrap_or(name)
}

/// Whether `mailbox` is the account's mailbox with `role`.
pub(crate) fn is(mailboxes: &[MailboxSummary], mailbox: i64, role: Role) -> bool {
    find(mailboxes, role).is_some_and(|found| found.id == mailbox)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(id: i64, name: &str, special_use: Option<&str>) -> MailboxSummary {
        MailboxSummary {
            id,
            account: "work".to_owned(),
            name: name.to_owned(),
            display_name: name.to_owned(),
            delimiter: Some("/".to_owned()),
            special_use: special_use.map(str::to_owned),
            message_count: 0,
            unread_count: 0,
        }
    }

    #[test]
    fn special_use_wins_over_the_name() {
        let mailboxes = [
            mailbox(1, "INBOX", None),
            mailbox(2, "Archive", None),
            mailbox(3, "Old mail", Some("\\Archive")),
            mailbox(4, "Spam", None),
        ];
        assert_eq!(
            find(&mailboxes, Role::Archive).map(|found| found.id),
            Some(3)
        );
        assert_eq!(find(&mailboxes, Role::Junk).map(|found| found.id), Some(4));
        assert_eq!(find(&mailboxes, Role::Inbox).map(|found| found.id), Some(1));
        assert!(find(&mailboxes, Role::Trash).is_none());
        assert!(is(&mailboxes, 4, Role::Junk));
        assert!(!is(&mailboxes, 2, Role::Archive));
    }

    #[test]
    fn localized_and_prefixed_names_are_found_as_the_engine_finds_them() {
        let mailboxes = [
            mailbox(1, "INBOX", None),
            mailbox(2, "Archiv", None),
            mailbox(3, "INBOX.Junk E-mail", None),
            mailbox(4, "[Gmail]/Trash", None),
        ];
        assert_eq!(
            find(&mailboxes, Role::Archive).map(|found| found.id),
            Some(2)
        );
        assert_eq!(find(&mailboxes, Role::Junk).map(|found| found.id), Some(3));
        assert_eq!(find(&mailboxes, Role::Trash).map(|found| found.id), Some(4));
        assert_eq!(find(&mailboxes, Role::Inbox).map(|found| found.id), Some(1));
    }
}
