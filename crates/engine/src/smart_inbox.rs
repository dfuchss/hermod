//! All unread: the unread mail of several accounts as one list. Which accounts and folders take
//! part is a setting (`[smart_inbox]`); which folders never do is decided here, by their role.

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::{AccountId, MailboxId, MessageId};
use hermod_protocol::{MessageFilter, MessageSort, SmartFolders, SmartInbox};
use hermod_store::{KeptMessages, StoredMailbox};
use std::collections::HashSet;

/// The special uses of folders left out: those whose mail is not waiting to be read, and the
/// server's views of mail that is in other folders already.
const LEFT_OUT_USES: [&str; 8] = [
    "\\Trash",
    "\\Sent",
    "\\Drafts",
    "\\Archive",
    "\\Junk",
    "\\All",
    "\\Flagged",
    "\\Important",
];

fn is_inbox(mailbox: &StoredMailbox) -> bool {
    mailbox.name.eq_ignore_ascii_case("INBOX")
}

/// Whether `mailbox` is named like a folder of a role, at the top or where servers keep those.
fn has_role_name(mailbox: &StoredMailbox) -> bool {
    let name = hermod_imap::display_mailbox_name(&mailbox.name);
    crate::eml_tree::known_role(crate::operations::unprefixed(&name)).is_some()
}

/// Whether `mailbox` is inside `parent`, by its name.
fn is_inside(mailbox: &StoredMailbox, parent: &StoredMailbox) -> bool {
    parent
        .delimiter
        .as_deref()
        .filter(|delimiter| !delimiter.is_empty())
        .is_some_and(|delimiter| {
            mailbox
                .name
                .strip_prefix(parent.name.as_str())
                .is_some_and(|rest| rest.starts_with(delimiter))
        })
}

/// The mailboxes among `mailboxes` (all of one account) whose unread mail All unread lists:
/// the INBOX and, unless only `Inboxes` are asked for, the ordinary folders. A folder with a
/// special use of [`LEFT_OUT_USES`] is left out with everything inside it, and so is every one
/// named like Trash, Sent, Drafts, Archive or Junk: an account can have a second one beside the
/// one its server marks.
pub(crate) fn members(mailboxes: &[StoredMailbox], folders: SmartFolders) -> HashSet<MailboxId> {
    let left_out: Vec<&StoredMailbox> = mailboxes
        .iter()
        .filter(|mailbox| {
            let marked = mailbox.special_use.as_deref().is_some_and(|special_use| {
                LEFT_OUT_USES
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(special_use))
            });
            !is_inbox(mailbox) && (marked || has_role_name(mailbox))
        })
        .collect();
    mailboxes
        .iter()
        .filter(|mailbox| {
            is_inbox(mailbox)
                || folders == SmartFolders::All
                    && !left_out
                        .iter()
                        .any(|parent| parent.id == mailbox.id || is_inside(mailbox, parent))
        })
        .map(|mailbox| mailbox.id)
        .collect()
}

impl<C: Connector> Engine<C> {
    /// Takes the settings of All unread (`[smart_inbox]` of the accounts file).
    #[must_use]
    pub fn with_smart_inbox(self, settings: SmartInbox) -> Self {
        self.user_settings().smart_inbox = settings;
        self
    }

    /// The settings of All unread.
    pub fn smart_inbox(&self) -> SmartInbox {
        self.user_snapshot().smart_inbox
    }

    /// Changes the settings of All unread and saves them. Only accounts there are can be left
    /// out.
    pub async fn set_smart_inbox(&self, mut settings: SmartInbox) -> Result<(), Error> {
        settings.leave_out.sort();
        settings.leave_out.dedup();
        settings
            .leave_out
            .retain(|account| self.has_mail_account(account));
        let old = {
            let mut user = self.user_settings();
            let old = user.clone();
            user.smart_inbox = settings;
            old
        };
        self.save_or_restore(old).await
    }

    /// Drops the choice about a removed account: one added later under its id takes part.
    pub(crate) fn forget_smart_inbox(&self, account: &AccountId) {
        self.user_settings()
            .smart_inbox
            .leave_out
            .retain(|left_out| left_out != account.as_str());
    }

    /// Whether `id` is a mail account of the engine.
    pub(crate) fn has_mail_account(&self, id: &str) -> bool {
        self.account_configs()
            .iter()
            .any(|account| account.id.as_str() == id)
    }

    /// The ids of the messages All unread lists: the unread ones of its folders that pass the
    /// other marks and the text of `filter`, and those of `keep` still in these folders though
    /// they are read by now (those of `selected` whatever marks `filter` asks for), in `sort`
    /// order across the accounts. Empty while it is switched off.
    pub async fn all_unread_ids(
        &self,
        sort: MessageSort,
        filter: MessageFilter,
        keep: Vec<MessageId>,
        selected: Vec<MessageId>,
    ) -> Result<Vec<MessageId>, Error> {
        let mut mailboxes = Vec::new();
        for account in self.account_configs() {
            mailboxes.extend(
                self.mailboxes(&account.id)
                    .await?
                    .into_iter()
                    .filter(|mailbox| mailbox.in_all_unread)
                    .map(|mailbox| MailboxId(mailbox.id)),
            );
        }
        self.store
            .read(move |store| {
                let keep = KeptMessages {
                    listed: &keep,
                    selected: &selected,
                };
                store.unread_ids_across(&mailboxes, sort, &filter, keep)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names of the members of an account with `mailboxes` (name, special use).
    fn members_of(mailboxes: &[(&str, Option<&str>)], folders: SmartFolders) -> Vec<String> {
        let stored: Vec<StoredMailbox> = mailboxes
            .iter()
            .zip(1..)
            .map(|((name, special_use), id)| StoredMailbox {
                id: MailboxId(id),
                name: (*name).to_owned(),
                delimiter: Some("/".to_owned()),
                special_use: special_use.map(str::to_owned),
                message_count: 1,
                unread_count: 1,
            })
            .collect();
        let members = members(&stored, folders);
        stored
            .into_iter()
            .filter(|mailbox| members.contains(&mailbox.id))
            .map(|mailbox| mailbox.name)
            .collect()
    }

    #[test]
    fn folders_with_a_role_and_what_is_inside_them_are_left_out() {
        let mailboxes = [
            ("INBOX", None),
            ("INBOX/Lists", None),
            ("Projects", None),
            ("Projects/Archive", None),
            ("Old mail", Some("\\Archive")),
            ("Old mail/2025", None),
            ("Old mail list", None),
            ("Spam", Some("\\Junk")),
            ("Bin", Some("\\Trash")),
            ("Bin/Projects", None),
            ("Gesendet", Some("\\sent")),
            ("Entwürfe", Some("\\Drafts")),
            ("Everything", Some("\\All")),
            ("Starred", Some("\\Flagged")),
            ("[Gmail]/Wichtig", Some("\\Important")),
        ];
        assert_eq!(
            members_of(&mailboxes, SmartFolders::All),
            [
                "INBOX",
                "INBOX/Lists",
                "Projects",
                "Projects/Archive",
                "Old mail list"
            ]
        );
        assert_eq!(members_of(&mailboxes, SmartFolders::Inboxes), ["INBOX"]);
    }

    /// Left by another mail program beside the one the server marks.
    #[test]
    fn a_second_folder_of_a_role_is_left_out_too() {
        let mailboxes = [
            ("INBOX", None),
            ("Junk", Some("\\Junk")),
            ("Spam", None),
            ("Spam/2025", None),
            ("Trash", Some("\\Trash")),
            ("Deleted Items", None),
            ("INBOX/Deleted Messages", None),
            ("Gel&APY-scht", None),
            ("Sent", Some("\\Sent")),
            ("Sent Items", None),
            ("Drafts", Some("\\Drafts")),
            ("Entw&APw-rfe", None),
            ("Old", Some("\\Archive")),
            ("Archives", None),
            ("Spam reports", None),
        ];
        assert_eq!(
            members_of(&mailboxes, SmartFolders::All),
            ["INBOX", "Spam reports"]
        );
    }

    /// A server that marks nothing (and keeps every folder under INBOX): by the names the
    /// actions go by.
    #[test]
    fn unmarked_folders_are_known_by_their_name() {
        let mailboxes = [
            ("INBOX", None),
            ("INBOX/Junk E-mail", None),
            ("INBOX/Trash", None),
            ("INBOX/Trash/Old", None),
            ("INBOX/Archiv", None),
            ("INBOX/Sent", None),
            ("INBOX/Drafts", None),
            ("INBOX/Receipts", None),
        ];
        assert_eq!(
            members_of(&mailboxes, SmartFolders::All),
            ["INBOX", "INBOX/Receipts"]
        );
    }
}
