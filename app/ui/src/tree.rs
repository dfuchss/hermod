//! The mailbox tree of an account: mailboxes sorted into their hierarchy (INBOX first), with
//! the parents the server does not list as mailboxes of their own.

use hermod_protocol::MailboxSummary;
use std::collections::{HashMap, HashSet};

/// One line of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TreeEntry {
    /// The last part of the decoded name, e.g. `2026` of `Archive/2026`.
    pub label: String,
    /// The decoded path up to this line, joined with `/`: names a folder across renames of
    /// its server-side form and across restarts (see `collapse_key`).
    pub path: String,
    pub depth: usize,
    /// None for a parent that is not a mailbox itself.
    pub mailbox: Option<MailboxSummary>,
}

/// The decoded name split at the delimiter.
fn path(mailbox: &MailboxSummary) -> Vec<String> {
    match mailbox
        .delimiter
        .as_deref()
        .filter(|delimiter| !delimiter.is_empty())
    {
        Some(delimiter) => mailbox
            .display_name
            .split(delimiter)
            .map(str::to_owned)
            .collect(),
        None => vec![mailbox.display_name.clone()],
    }
}

/// The last part of the decoded name, e.g. `2026` of `Archive/2026`.
pub(crate) fn leaf_name(mailbox: &MailboxSummary) -> String {
    path(mailbox).pop().unwrap_or_default()
}

/// The decoded path of a mailbox to read, `Projects / Atlas`; `Inbox` for INBOX.
pub(crate) fn path_label(mailbox: &MailboxSummary) -> String {
    let path = path(mailbox);
    let parts: Vec<String> = (0..path.len()).map(|depth| label(&path, depth)).collect();
    parts.join(" / ")
}

/// Where a top-level mailbox goes: INBOX, then Drafts, Sent, Archive, Junk and Trash by their
/// special use, then every other mailbox.
fn rank(mailbox: &MailboxSummary) -> u8 {
    if mailbox.name.eq_ignore_ascii_case("INBOX") {
        return 0;
    }
    match mailbox.special_use.as_deref() {
        Some("\\Drafts") => 1,
        Some("\\Sent") => 2,
        Some("\\Archive") => 3,
        Some("\\Junk") => 4,
        Some("\\Trash") => 5,
        _ => 6,
    }
}

/// Sort key: the rank of the top-level mailbox (children stay with their parent), then by
/// name, parents before children.
fn sort_key(path: &[String], top_ranks: &HashMap<String, u8>) -> (u8, Vec<String>) {
    let top = path.first().map_or_default(|top| top.to_lowercase());
    let rank = if top == "inbox" {
        0
    } else {
        top_ranks.get(&top).copied().unwrap_or(6)
    };
    (rank, path.iter().map(|part| part.to_lowercase()).collect())
}

/// The label of a mailbox: `Inbox` for INBOX, else the last part of its name.
fn label(path: &[String], depth: usize) -> String {
    let part = path.get(depth).cloned().unwrap_or_default();
    if depth == 0 && part.eq_ignore_ascii_case("INBOX") {
        "Inbox".to_owned()
    } else {
        part
    }
}

pub(crate) fn mailbox_tree(mailboxes: &[MailboxSummary]) -> Vec<TreeEntry> {
    let mut sorted: Vec<(Vec<String>, &MailboxSummary)> = mailboxes
        .iter()
        .map(|mailbox| (path(mailbox), mailbox))
        .collect();
    let top_ranks: HashMap<String, u8> = sorted
        .iter()
        .filter(|(path, _)| path.len() == 1)
        .map(|(path, mailbox)| (path[0].to_lowercase(), rank(mailbox)))
        .collect();
    sorted.sort_by_cached_key(|(path, _)| sort_key(path, &top_ranks));
    let mut entries = Vec::with_capacity(sorted.len());
    let mut previous: Vec<String> = Vec::new();
    for (path, mailbox) in sorted {
        let shared = previous
            .iter()
            .zip(&path)
            .take_while(|(left, right)| left == right)
            .count();
        // Parents that were not listed themselves.
        for depth in (0..path.len() - 1).skip(shared) {
            entries.push(TreeEntry {
                label: label(&path, depth),
                path: path[..=depth].join("/"),
                depth,
                mailbox: None,
            });
        }
        entries.push(TreeEntry {
            label: label(&path, path.len() - 1),
            path: path.join("/"),
            depth: path.len() - 1,
            mailbox: Some(mailbox.clone()),
        });
        previous = path;
    }
    entries
}

/// The identity of a folder in the set of collapsed ones, stable across restarts.
pub(crate) fn collapse_key(account: &str, entry: &TreeEntry) -> String {
    format!("{account}\u{1f}{}", entry.path)
}

/// A line of the tree as shown: with whether it has folders inside and the unread mail of
/// itself and everything inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub entry: TreeEntry,
    pub has_children: bool,
    pub collapsed: bool,
    pub unread_inside: u64,
}

/// The lines that are visible: those inside a collapsed folder are left out.
pub(crate) fn visible_rows(
    account: &str,
    entries: Vec<TreeEntry>,
    collapsed: &HashSet<String>,
) -> Vec<Row> {
    let mut rows = Vec::with_capacity(entries.len());
    let mut hidden_below: Option<usize> = None;
    for (index, entry) in entries.iter().enumerate() {
        if let Some(depth) = hidden_below {
            if entry.depth > depth {
                continue;
            }
            hidden_below = None;
        }
        let inside = entries[index + 1..]
            .iter()
            .take_while(|next| next.depth > entry.depth);
        let has_children = entries
            .get(index + 1)
            .is_some_and(|next| next.depth > entry.depth);
        let unread_inside = entry.mailbox.iter().map(|m| m.unread_count).sum::<u64>()
            + inside
                .filter_map(|next| next.mailbox.as_ref())
                .map(|m| m.unread_count)
                .sum::<u64>();
        let is_collapsed = has_children && collapsed.contains(&collapse_key(account, entry));
        if is_collapsed {
            hidden_below = Some(entry.depth);
        }
        rows.push(Row {
            entry: entry.clone(),
            has_children,
            collapsed: is_collapsed,
            unread_inside,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn special(display_name: &str, special_use: &str) -> MailboxSummary {
        MailboxSummary {
            special_use: Some(special_use.to_owned()),
            ..mailbox(display_name, Some("/"))
        }
    }

    fn mailbox(display_name: &str, delimiter: Option<&str>) -> MailboxSummary {
        MailboxSummary {
            id: 1,
            account: "work".to_owned(),
            name: display_name.to_owned(),
            display_name: display_name.to_owned(),
            delimiter: delimiter.map(str::to_owned),
            special_use: None,
            message_count: 0,
            unread_count: 0,
            synced: true,
            in_all_unread: false,
        }
    }

    fn lines(entries: &[TreeEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| {
                let marker = if entry.mailbox.is_some() { "" } else { "*" };
                format!("{}{}{marker}", "  ".repeat(entry.depth), entry.label)
            })
            .collect()
    }

    #[test]
    fn inbox_comes_first_and_children_nest() {
        let mailboxes = [
            mailbox("Sent", Some("/")),
            mailbox("Archive/2026", Some("/")),
            mailbox("INBOX/Lists", Some("/")),
            mailbox("Archive", Some("/")),
            mailbox("INBOX", Some("/")),
            mailbox("Archive/2025", Some("/")),
        ];
        assert_eq!(
            lines(&mailbox_tree(&mailboxes)),
            ["Inbox", "  Lists", "Archive", "  2025", "  2026", "Sent"]
        );
    }

    #[test]
    fn special_mailboxes_come_after_inbox_with_their_children() {
        let mailboxes = [
            mailbox("Projects", Some("/")),
            special("Trash", "\\Trash"),
            special("Archive", "\\Archive"),
            mailbox("Archive/2026", Some("/")),
            special("Sent", "\\Sent"),
            mailbox("INBOX", Some("/")),
            special("Drafts", "\\Drafts"),
        ];
        assert_eq!(
            lines(&mailbox_tree(&mailboxes)),
            [
                "Inbox", "Drafts", "Sent", "Archive", "  2026", "Trash", "Projects"
            ]
        );
    }

    #[test]
    fn unlisted_parents_are_inserted() {
        let mailboxes = [
            mailbox("Projects.Hermod.Specs", Some(".")),
            mailbox("Projects.Prism", Some(".")),
        ];
        assert_eq!(
            lines(&mailbox_tree(&mailboxes)),
            ["Projects*", "  Hermod*", "    Specs", "  Prism"]
        );
    }

    #[test]
    fn names_without_delimiter_stay_whole() {
        let mailboxes = [mailbox("a/b", None)];
        assert_eq!(lines(&mailbox_tree(&mailboxes)), ["a/b"]);
    }

    #[test]
    fn collapsed_folders_hide_their_children_and_sum_unread() {
        let unread = |name: &str, unread_count| MailboxSummary {
            unread_count,
            ..mailbox(name, Some("/"))
        };
        let entries = mailbox_tree(&[
            unread("INBOX", 1),
            unread("Archive/2025", 2),
            unread("Archive/2026", 3),
            unread("Sent", 0),
        ]);
        let none = HashSet::new();
        assert_eq!(visible_rows("work", entries.clone(), &none).len(), 5);
        let collapsed = HashSet::from(["work\u{1f}Archive".to_owned()]);
        let rows = visible_rows("work", entries, &collapsed);
        let names: Vec<_> = rows.iter().map(|row| row.entry.label.as_str()).collect();
        assert_eq!(names, ["Inbox", "Archive", "Sent"]);
        assert!(rows[1].collapsed && rows[1].has_children);
        assert_eq!(rows[1].unread_inside, 5);
        assert!(!rows[0].has_children);
    }
}
