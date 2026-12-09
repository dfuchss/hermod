//! The mailbox tree of an account: mailboxes sorted into their hierarchy (INBOX first), with
//! the parents the server does not list as mailboxes of their own.

use hermod_protocol::MailboxSummary;

/// One line of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TreeEntry {
    /// The last part of the decoded name, e.g. `2026` of `Archive/2026`.
    pub label: String,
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

/// Sort key: INBOX (and its children) first, then by name, parents before children.
fn sort_key(path: &[String]) -> (bool, Vec<String>) {
    let not_inbox = !path
        .first()
        .is_some_and(|top| top.eq_ignore_ascii_case("INBOX"));
    (
        not_inbox,
        path.iter().map(|part| part.to_lowercase()).collect(),
    )
}

pub(crate) fn mailbox_tree(mailboxes: &[MailboxSummary]) -> Vec<TreeEntry> {
    let mut sorted: Vec<(Vec<String>, &MailboxSummary)> = mailboxes
        .iter()
        .map(|mailbox| (path(mailbox), mailbox))
        .collect();
    sorted.sort_by_cached_key(|(path, _)| sort_key(path));
    let mut entries = Vec::with_capacity(sorted.len());
    let mut previous: Vec<String> = Vec::new();
    for (path, mailbox) in sorted {
        let shared = previous
            .iter()
            .zip(&path)
            .take_while(|(left, right)| left == right)
            .count();
        // Parents that were not listed themselves.
        for (depth, label) in path.iter().enumerate().take(path.len() - 1).skip(shared) {
            entries.push(TreeEntry {
                label: label.clone(),
                depth,
                mailbox: None,
            });
        }
        entries.push(TreeEntry {
            label: path.last().cloned().unwrap_or_default(),
            depth: path.len() - 1,
            mailbox: Some(mailbox.clone()),
        });
        previous = path;
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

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
            ["INBOX", "  Lists", "Archive", "  2025", "  2026", "Sent"]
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
}
