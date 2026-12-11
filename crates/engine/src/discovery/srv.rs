//! Mail servers from DNS SRV records (RFC 6186, with RFC 8314's `_submissions`): ordered by
//! priority, then by weight (RFC 2782); a single record with the target "." says the service
//! is not offered.

use super::address::host_name;
use hermod_protocol::MailProtocol;
use std::hash::{BuildHasher, RandomState};

/// One SRV record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SrvRecord {
    pub priority: u16,
    pub weight: u16,
    pub port: u16,
    /// As in DNS (a trailing dot is allowed); "." means "not offered".
    pub target: String,
}

/// A service and what Hermod makes of its servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Service {
    /// `_imaps._tcp` and the like.
    pub label: &'static str,
    pub protocol: MailProtocol,
    pub starttls: bool,
}

/// The incoming services, best first: implicit TLS before STARTTLS, IMAP before POP3.
/// Plain `_pop3._tcp` is left out: RFC 6186 allows it without STARTTLS.
pub(crate) const INCOMING: [Service; 3] = [
    Service {
        label: "_imaps._tcp",
        protocol: MailProtocol::Imap,
        starttls: false,
    },
    Service {
        label: "_imap._tcp",
        protocol: MailProtocol::Imap,
        starttls: true,
    },
    Service {
        label: "_pop3s._tcp",
        protocol: MailProtocol::Pop3,
        starttls: false,
    },
];

/// The submission services, best first.
pub(crate) const OUTGOING: [Service; 2] = [
    Service {
        label: "_submissions._tcp",
        protocol: MailProtocol::Smtp,
        starttls: false,
    },
    Service {
        label: "_submission._tcp",
        protocol: MailProtocol::Smtp,
        starttls: true,
    },
];

/// The answer for one service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Offer {
    /// The targets (host name, port) in the order to try them.
    Servers(Vec<(String, u16)>),
    /// No records.
    None,
    /// A single record with the target ".": decidedly not offered.
    NotOffered,
}

/// The records of a service in the order RFC 2782 asks for: by priority; within one, a
/// weighted random order. `random(total)` returns a number from 0 to `total`.
pub(crate) fn order(records: &[SrvRecord], random: &mut impl FnMut(u32) -> u32) -> Offer {
    if records.is_empty() {
        return Offer::None;
    }
    if records.len() == 1 && records[0].target.trim_end_matches('.').is_empty() {
        return Offer::NotOffered;
    }
    let mut usable: Vec<&SrvRecord> = records
        .iter()
        .filter(|record| !record.target.trim_end_matches('.').is_empty() && record.port != 0)
        .collect();
    usable.sort_by_key(|record| record.priority);
    let mut ordered = Vec::with_capacity(usable.len());
    for group in usable.chunk_by(|a, b| a.priority == b.priority) {
        // Zero weights first, so they have a small chance at the front (RFC 2782).
        let mut left: Vec<&SrvRecord> = group.iter().copied().filter(|r| r.weight == 0).collect();
        left.extend(group.iter().copied().filter(|r| r.weight != 0));
        while !left.is_empty() {
            let total: u32 = left.iter().map(|record| u32::from(record.weight)).sum();
            let pick = random(total).min(total);
            let mut sum = 0;
            let index = left
                .iter()
                .position(|record| {
                    sum += u32::from(record.weight);
                    sum >= pick
                })
                .unwrap_or(0);
            ordered.push(left.remove(index));
        }
    }
    let servers: Vec<(String, u16)> = ordered
        .into_iter()
        .filter_map(|record| Some((host_name(record.target.trim_end_matches('.'))?, record.port)))
        .collect();
    if servers.is_empty() {
        Offer::None
    } else {
        Offer::Servers(servers)
    }
}

/// A random number from 0 to `total`, from the standard library's per-process random keys
/// (enough to spread clients over servers; nothing secret depends on it).
pub(crate) fn random_up_to(total: u32) -> u32 {
    let value = RandomState::new().hash_one(std::time::Instant::now());
    u32::try_from(value % (u64::from(total) + 1)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(priority: u16, weight: u16, target: &str) -> SrvRecord {
        SrvRecord {
            priority,
            weight,
            port: 993,
            target: target.to_owned(),
        }
    }

    fn hosts(offer: Offer) -> Vec<String> {
        match offer {
            Offer::Servers(servers) => servers.into_iter().map(|(host, _)| host).collect(),
            other => panic!("no servers: {other:?}"),
        }
    }

    #[test]
    fn lower_priorities_come_first_whatever_the_weight() {
        let records = [
            record(20, 100, "backup.example.com."),
            record(10, 0, "main.example.com."),
        ];
        assert_eq!(
            hosts(order(&records, &mut |total| total)),
            ["main.example.com", "backup.example.com"]
        );
    }

    #[test]
    fn weights_decide_within_a_priority() {
        let records = [
            record(10, 10, "light.example.com."),
            record(10, 90, "heavy.example.com."),
            record(10, 0, "zero.example.com."),
        ];
        // Running sums in RFC order: zero 0, light 10, heavy 100.
        assert_eq!(
            hosts(order(&records, &mut |_| 50)),
            ["heavy.example.com", "light.example.com", "zero.example.com"]
        );
        assert_eq!(
            hosts(order(&records, &mut |_| 0)),
            ["zero.example.com", "light.example.com", "heavy.example.com"]
        );
        assert_eq!(
            hosts(order(&records, &mut |_| 5)),
            ["light.example.com", "heavy.example.com", "zero.example.com"]
        );
    }

    #[test]
    fn a_lone_dot_means_not_offered_and_nothing_means_none() {
        assert_eq!(order(&[record(0, 0, ".")], &mut |_| 0), Offer::NotOffered);
        assert_eq!(order(&[], &mut |_| 0), Offer::None);
        // Among others, a "." target is just skipped; so are invalid names.
        assert_eq!(
            hosts(order(
                &[record(0, 0, "."), record(1, 0, "imap.example.com.")],
                &mut |_| 0
            )),
            ["imap.example.com"]
        );
        assert_eq!(
            order(
                &[record(0, 0, "bad_name."), record(0, 0, "10.1.1.1.")],
                &mut |_| 0
            ),
            Offer::None
        );
    }

    #[test]
    fn random_numbers_stay_in_range() {
        for total in [0, 1, 7, u32::MAX] {
            assert!(random_up_to(total) <= total);
        }
    }
}
