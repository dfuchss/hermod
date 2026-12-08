//! What a mailbox sync has to apply to the store, computed from server answers and the store.

use hermod_core::{Flags, Uid};
use hermod_imap::MessageFlags;
use hermod_protocol::SyncCounts;
use std::collections::{BTreeMap, HashMap};
use std::ops::RangeInclusive;

/// The difference between the server and the store for one mailbox.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MailboxChanges {
    /// Messages to download, with their flags.
    pub(crate) new: BTreeMap<Uid, Flags>,
    /// Stored messages whose flags differ on the server.
    pub(crate) flag_updates: Vec<(Uid, Flags)>,
    /// Stored messages the server expunged.
    pub(crate) removed: Vec<Uid>,
}

impl MailboxChanges {
    /// From the complete UID and flag list of the server.
    pub(crate) fn from_full_list(server: Vec<MessageFlags>, local: &HashMap<Uid, Flags>) -> Self {
        let server: HashMap<Uid, Flags> = server
            .into_iter()
            .map(|message| (message.uid, message.flags))
            .collect();
        let mut removed: Vec<Uid> = local
            .keys()
            .filter(|uid| !server.contains_key(uid))
            .copied()
            .collect();
        removed.sort_unstable();
        let mut changes = Self {
            removed,
            ..Self::default()
        };
        for (uid, flags) in server {
            changes.record(uid, flags, local);
        }
        changes.flag_updates.sort_unstable_by_key(|(uid, _)| *uid);
        changes
    }

    /// From the changes since the last sync (CONDSTORE/QRESYNC): changed or new messages and
    /// vanished UID ranges, which may name UIDs the store never had.
    pub(crate) fn from_delta(
        changed_messages: Vec<MessageFlags>,
        vanished: &[RangeInclusive<Uid>],
        local: &HashMap<Uid, Flags>,
    ) -> Self {
        let is_vanished = |uid: &Uid| vanished.iter().any(|range| range.contains(uid));
        let mut removed: Vec<Uid> = local
            .keys()
            .filter(|uid| is_vanished(uid))
            .copied()
            .collect();
        removed.sort_unstable();
        let mut changes = Self {
            removed,
            ..Self::default()
        };
        for message in changed_messages {
            if !is_vanished(&message.uid) {
                changes.record(message.uid, message.flags, local);
            }
        }
        changes.flag_updates.sort_unstable_by_key(|(uid, _)| *uid);
        changes
    }

    /// How many messages the mailbox has after applying the changes to `local_count` stored ones.
    pub(crate) fn resulting_count(&self, local_count: usize) -> usize {
        (local_count + self.new.len()).saturating_sub(self.removed.len())
    }

    pub(crate) fn counts(&self, reset: bool) -> SyncCounts {
        SyncCounts {
            new_messages: count(self.new.len()),
            flag_changes: count(self.flag_updates.len()),
            removed: count(self.removed.len()),
            reset,
        }
    }

    fn record(&mut self, uid: Uid, flags: Flags, local: &HashMap<Uid, Flags>) {
        match local.get(&uid) {
            None => {
                self.new.insert(uid, flags);
            }
            Some(stored) if *stored != flags => self.flag_updates.push((uid, flags)),
            Some(_) => {}
        }
    }
}

fn count(length: usize) -> u32 {
    u32::try_from(length).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(names: &[&str]) -> Flags {
        names.iter().copied().collect()
    }

    fn server_message(uid: u32, names: &[&str]) -> MessageFlags {
        MessageFlags {
            uid: Uid(uid),
            flags: flags(names),
            modseq: None,
        }
    }

    fn local() -> HashMap<Uid, Flags> {
        HashMap::from([
            (Uid(1), flags(&["\\Seen"])),
            (Uid(2), flags(&[])),
            (Uid(3), flags(&[])),
        ])
    }

    #[test]
    fn full_list_diff_finds_new_changed_and_removed() {
        let server = vec![
            server_message(1, &["\\Seen"]),
            server_message(3, &["\\Flagged"]),
            server_message(4, &[]),
        ];
        let changes = MailboxChanges::from_full_list(server, &local());
        assert_eq!(changes.new, BTreeMap::from([(Uid(4), flags(&[]))]));
        assert_eq!(changes.flag_updates, [(Uid(3), flags(&["\\Flagged"]))]);
        assert_eq!(changes.removed, [Uid(2)]);
        assert_eq!(changes.resulting_count(3), 3);
    }

    #[test]
    fn delta_intersects_vanished_ranges_with_stored_uids() {
        let changed_messages = vec![server_message(2, &["\\Seen"]), server_message(9, &[])];
        let vanished = [Uid(3)..=Uid(7), Uid(100)..=Uid(200)];
        let changes = MailboxChanges::from_delta(changed_messages, &vanished, &local());
        assert_eq!(changes.removed, [Uid(3)]);
        assert_eq!(changes.flag_updates, [(Uid(2), flags(&["\\Seen"]))]);
        assert_eq!(changes.new.keys().copied().collect::<Vec<_>>(), [Uid(9)]);
        assert_eq!(
            changes.counts(false),
            SyncCounts {
                new_messages: 1,
                flag_changes: 1,
                removed: 1,
                reset: false
            }
        );
    }

    #[test]
    fn vanished_messages_are_not_downloaded() {
        let changes =
            MailboxChanges::from_delta(vec![server_message(5, &[])], &[Uid(5)..=Uid(5)], &local());
        assert!(changes.new.is_empty());
    }
}
