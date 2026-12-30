//! What a mailbox sync has to apply to the store, computed from server answers and the store.

use hermod_core::{Flags, ModSeq, Uid};
use hermod_imap::MessageFlags;
use hermod_protocol::SyncCounts;
use std::collections::{BTreeMap, HashMap};
use std::ops::RangeInclusive;

/// The difference between the server and the store for one mailbox.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MailboxChanges {
    /// Messages to download, with their flags.
    pub(crate) new: BTreeMap<Uid, Flags>,
    /// The modseqs the server reported for them, with those flags.
    pub(crate) new_modseqs: HashMap<Uid, ModSeq>,
    /// Stored messages whose flags differ on the server.
    pub(crate) flag_updates: Vec<(Uid, Flags)>,
    /// The modseqs the server reported for stored messages, with the flags they have now.
    pub(crate) modseqs: Vec<(Uid, ModSeq)>,
    /// Stored messages the server expunged.
    pub(crate) removed: Vec<Uid>,
}

impl MailboxChanges {
    /// From the complete UID and flag list of the server.
    pub(crate) fn from_full_list(server: Vec<MessageFlags>, local: &HashMap<Uid, Flags>) -> Self {
        let server: HashMap<Uid, MessageFlags> = server
            .into_iter()
            .map(|message| (message.uid, message))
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
        for message in server.into_values() {
            changes.record(message, local);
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
        let vanished = merged(vanished);
        let is_vanished = |uid: &Uid| {
            let after = vanished.partition_point(|range| range.start() <= uid);
            after
                .checked_sub(1)
                .is_some_and(|index| vanished[index].contains(uid))
        };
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
                changes.record(message, local);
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

    fn record(&mut self, message: MessageFlags, local: &HashMap<Uid, Flags>) {
        let MessageFlags { uid, flags, modseq } = message;
        let Some(stored) = local.get(&uid) else {
            self.new.insert(uid, flags);
            self.new_modseqs.extend(modseq.map(|modseq| (uid, modseq)));
            return;
        };
        self.modseqs.extend(modseq.map(|modseq| (uid, modseq)));
        if *stored != flags {
            self.flag_updates.push((uid, flags));
        }
    }
}

/// The ranges in ascending order, overlapping and adjacent ones as one, so that a binary search
/// finds the only one that may hold a UID.
fn merged(ranges: &[RangeInclusive<Uid>]) -> Vec<RangeInclusive<Uid>> {
    let mut sorted: Vec<(Uid, Uid)> = ranges
        .iter()
        .filter(|range| !range.is_empty())
        .map(|range| (*range.start(), *range.end()))
        .collect();
    sorted.sort_unstable();
    let mut merged: Vec<(Uid, Uid)> = Vec::new();
    for (start, end) in sorted {
        match merged.last_mut() {
            Some((_, last)) if start.0 <= last.0.saturating_add(1) => *last = end.max(*last),
            _ => merged.push((start, end)),
        }
    }
    merged.into_iter().map(|(start, end)| start..=end).collect()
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
    fn vanished_ranges_merge_in_order() {
        let ranges = [
            // Unsorted, one inside another, overlapping, adjacent, empty and at the end.
            Uid(40)..=Uid(50),
            Uid(1)..=Uid(9),
            Uid(3)..=Uid(4),
            Uid(8)..=Uid(12),
            Uid(13)..=Uid(13),
            Uid(15)..=Uid(15),
            Uid(30)..=Uid(20),
            Uid(u32::MAX)..=Uid(u32::MAX),
            Uid(u32::MAX - 1)..=Uid(u32::MAX),
        ];
        assert_eq!(
            merged(&ranges),
            [
                Uid(1)..=Uid(13),
                Uid(15)..=Uid(15),
                Uid(40)..=Uid(50),
                Uid(u32::MAX - 1)..=Uid(u32::MAX),
            ]
        );
        assert_eq!(merged(&[]), []);
    }

    #[test]
    fn delta_finds_vanished_uids_in_unsorted_overlapping_and_adjacent_ranges() {
        let local: HashMap<Uid, Flags> = (1..=20).map(|uid| (Uid(uid), flags(&[]))).collect();
        let vanished = [
            Uid(15)..=Uid(16),
            Uid(2)..=Uid(6),
            Uid(3)..=Uid(4),
            Uid(7)..=Uid(8),
            Uid(20)..=Uid(90),
        ];
        let changes = MailboxChanges::from_delta(Vec::new(), &vanished, &local);
        let removed: Vec<u32> = changes.removed.iter().map(|uid| uid.0).collect();
        assert_eq!(removed, [2, 3, 4, 5, 6, 7, 8, 15, 16, 20]);
    }

    #[test]
    fn vanished_messages_are_not_downloaded() {
        let changes =
            MailboxChanges::from_delta(vec![server_message(5, &[])], &[Uid(5)..=Uid(5)], &local());
        assert!(changes.new.is_empty());
    }
}
