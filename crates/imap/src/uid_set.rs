//! UID sequence sets (RFC 3501 `sequence-set`) for UID FETCH and friends.

use crate::types::Uid;
use std::fmt;

/// A UID sequence set in wire form, e.g. `1:4,7,9:*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UidSet(String);

impl UidSet {
    /// Every message of the mailbox: `1:*`.
    pub fn all() -> Self {
        Self("1:*".to_owned())
    }

    /// All UIDs from `first` on (`first:*`), e.g. everything at or above a known UIDNEXT.
    pub fn starting_at(first: Uid) -> Self {
        Self(format!("{first}:*"))
    }

    /// The given UIDs, sorted, deduplicated and compressed into ranges.
    /// Returns None for an empty list, which has no wire form.
    pub fn from_uids(uids: &[Uid]) -> Option<Self> {
        let mut sorted = uids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let (&first, rest) = sorted.split_first()?;
        let mut ranges = Vec::new();
        let (mut range_start, mut range_end) = (first, first);
        for &uid in rest {
            if uid.0 == range_end.0 + 1 {
                range_end = uid;
            } else {
                ranges.push(format_range(range_start, range_end));
                (range_start, range_end) = (uid, uid);
            }
        }
        ranges.push(format_range(range_start, range_end));
        Some(Self(ranges.join(",")))
    }

    /// Splits the UIDs into sets of at most `batch_size` messages, in ascending UID order,
    /// so large downloads go in several commands. A `batch_size` of 0 counts as 1.
    pub fn batches(uids: &[Uid], batch_size: usize) -> Vec<Self> {
        let mut sorted = uids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        sorted
            .chunks(batch_size.max(1))
            .filter_map(Self::from_uids)
            .collect()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the set contains `uid` (`*` counts as the largest UID).
    pub fn contains(&self, uid: Uid) -> bool {
        self.0.split(',').any(|item| {
            let (start, end) = item.split_once(':').unwrap_or((item, item));
            match (bound(start), bound(end)) {
                (Some(start), Some(end)) => (start.min(end)..=start.max(end)).contains(&uid.0),
                _ => false,
            }
        })
    }
}

/// One end of a range in wire form; `*` is the largest UID.
fn bound(text: &str) -> Option<u32> {
    if text == "*" {
        Some(u32::MAX)
    } else {
        text.parse().ok()
    }
}

impl fmt::Display for UidSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

fn format_range(start: Uid, end: Uid) -> String {
    if start == end {
        start.to_string()
    } else {
        format!("{start}:{end}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uids(values: &[u32]) -> Vec<Uid> {
        values.iter().copied().map(Uid).collect()
    }

    #[test]
    fn compresses_consecutive_uids_into_ranges() {
        let set = UidSet::from_uids(&uids(&[7, 1, 2, 3, 9, 10, 4, 12])).unwrap();
        assert_eq!(set.as_str(), "1:4,7,9:10,12");
    }

    #[test]
    fn contains_members_of_ranges_and_open_ends() {
        let set = UidSet::from_uids(&uids(&[1, 2, 3, 7])).unwrap();
        assert!(set.contains(Uid(2)) && set.contains(Uid(7)));
        assert!(!set.contains(Uid(4)) && !set.contains(Uid(8)));
        assert!(UidSet::starting_at(Uid(5)).contains(Uid(900)));
        assert!(!UidSet::starting_at(Uid(5)).contains(Uid(4)));
    }

    #[test]
    fn removes_duplicates() {
        let set = UidSet::from_uids(&uids(&[5, 5, 6])).unwrap();
        assert_eq!(set.as_str(), "5:6");
    }

    #[test]
    fn empty_list_has_no_set() {
        assert_eq!(UidSet::from_uids(&[]), None);
    }

    #[test]
    fn open_ended_sets() {
        assert_eq!(UidSet::all().as_str(), "1:*");
        assert_eq!(UidSet::starting_at(Uid(42)).as_str(), "42:*");
    }

    #[test]
    fn batches_split_in_ascending_order() {
        let batches = UidSet::batches(&uids(&[9, 1, 2, 3, 5, 8]), 2);
        let wire: Vec<&str> = batches.iter().map(UidSet::as_str).collect();
        assert_eq!(wire, ["1:2", "3,5", "8:9"]);
    }

    #[test]
    fn zero_batch_size_counts_as_one() {
        assert_eq!(UidSet::batches(&uids(&[1, 2]), 0).len(), 2);
    }

    #[test]
    fn no_batches_for_no_uids() {
        assert_eq!(UidSet::batches(&[], 50), Vec::new());
    }
}
