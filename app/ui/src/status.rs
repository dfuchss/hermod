//! The sync status line: what the engine's events say about each account.

use hermod_protocol::{EngineEvent, ItemCounts, SyncCounts};
use std::collections::BTreeMap;

/// Tally seen in the running or last sync of an account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub new_messages: u32,
    pub flag_changes: u32,
    pub removed: u32,
    /// New, changed or removed contacts (DAV accounts).
    pub contacts: u32,
    /// New, changed or removed events (DAV accounts).
    pub events: u32,
}

impl Tally {
    fn add(&mut self, counts: SyncCounts) {
        self.new_messages += counts.new_messages;
        self.flag_changes += counts.flag_changes;
        self.removed += counts.removed;
    }

    fn add_contacts(&mut self, counts: ItemCounts) {
        self.contacts += counts.changed + counts.removed;
    }

    fn add_events(&mut self, counts: ItemCounts) {
        self.events += counts.changed + counts.removed;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AccountStatus {
    Syncing(Tally),
    Synced(Tally),
    Failed(String),
}

/// Status per account, by account id.
pub(crate) type SyncStatus = BTreeMap<String, AccountStatus>;

/// The tally of the account's running sync (one starts if none is known).
fn syncing<'status>(status: &'status mut SyncStatus, account: &str) -> Option<&'status mut Tally> {
    let entry = status
        .entry(account.to_owned())
        .or_insert(AccountStatus::Syncing(Tally::default()));
    match entry {
        AccountStatus::Syncing(changes) => Some(changes),
        _ => None,
    }
}

/// Updates the status with one engine event.
pub(crate) fn apply(status: &mut SyncStatus, event: &EngineEvent) {
    match event {
        EngineEvent::SyncStarted { account } => {
            status.insert(account.clone(), AccountStatus::Syncing(Tally::default()));
        }
        EngineEvent::MailboxSynced {
            account, counts, ..
        } => {
            if let Some(changes) = syncing(status, account) {
                changes.add(*counts);
            }
        }
        EngineEvent::ContactsSynced {
            account, counts, ..
        } => {
            if let Some(changes) = syncing(status, account) {
                changes.add_contacts(*counts);
            }
        }
        EngineEvent::CalendarSynced {
            account, counts, ..
        } => {
            if let Some(changes) = syncing(status, account) {
                changes.add_events(*counts);
            }
        }
        EngineEvent::SyncFinished { account } | EngineEvent::DavSyncFinished { account } => {
            let changes = match status.get(account) {
                Some(AccountStatus::Syncing(changes)) => *changes,
                _ => Tally::default(),
            };
            status.insert(account.clone(), AccountStatus::Synced(changes));
        }
        EngineEvent::SyncFailed { account, error }
        | EngineEvent::DavSyncFailed { account, error } => {
            status.insert(account.clone(), AccountStatus::Failed(error.clone()));
        }
        EngineEvent::DavRedirected { account, from, to } => {
            failed(status, account, redirect_text(from, to));
        }
        EngineEvent::IdleFailed { account, error } => {
            failed(status, account, format!("push updates paused: {error}"));
        }
        // Shown as notices (state.rs), not as sync status; a failed collection also fails the
        // account's sync at its end, naming it.
        EngineEvent::ConnectionChanged { .. }
        | EngineEvent::CollectionSyncFailed { .. }
        | EngineEvent::OperationFailed { .. }
        | EngineEvent::DownloadFailed { .. }
        | EngineEvent::MessageSent { .. }
        | EngineEvent::NewMail { .. }
        | EngineEvent::SendFailed { .. }
        | EngineEvent::DavChangesSaved { .. }
        | EngineEvent::DavConflict { .. }
        | EngineEvent::RuleDisabled { .. }
        | EngineEvent::RulesFailed { .. }
        | EngineEvent::EventReminders { .. } => {}
    }
}

/// Marks `account` as failed with `text`.
fn failed(status: &mut SyncStatus, account: &str, text: String) {
    status.insert(account.to_owned(), AccountStatus::Failed(text));
}

/// Forgets the running syncs after engine events were lost: their tally is incomplete and the
/// event ending them may be among the lost ones. The next event of the account shows it again.
pub(crate) fn forget_running(status: &mut SyncStatus) {
    status.retain(|_, account| !matches!(account, AccountStatus::Syncing(_)));
}

fn describe_tally(changes: Tally) -> String {
    let parts: Vec<String> = [
        (changes.new_messages, "new"),
        (changes.flag_changes, "changed"),
        (changes.removed, "removed"),
        (changes.contacts, "contacts updated"),
        (changes.events, "events updated"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, label)| format!("{count} {label}"))
    .collect();
    if parts.is_empty() {
        "no changes".to_owned()
    } else {
        parts.join(", ")
    }
}

/// The scheme, host and non-default port of `url`, as the user is shown where a redirect leads
/// (never the user info, path or query: the engine refuses user info, and the path is not
/// where the login goes).
pub(crate) fn origin_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("https", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, authority)| authority);
    let default = if scheme.eq_ignore_ascii_case("http") {
        ":80"
    } else {
        ":443"
    };
    let authority = authority.strip_suffix(default).unwrap_or(authority);
    format!("{}://{authority}", scheme.to_ascii_lowercase())
}

/// What the user is told when an account's discovery leads to another host.
pub(crate) fn redirect_text(from: &str, to: &str) -> String {
    format!(
        "{from} sends contacts and calendars to {}; use that address only if you trust it",
        origin_of(to)
    )
}

/// One text per account, e.g. `work: synced (3 new)`.
pub(crate) fn describe(account: &str, status: &AccountStatus) -> String {
    match status {
        AccountStatus::Syncing(changes) if *changes == Tally::default() => {
            format!("{account}: syncing…")
        }
        AccountStatus::Syncing(changes) => {
            format!("{account}: syncing… ({})", describe_tally(*changes))
        }
        AccountStatus::Synced(changes) => {
            format!("{account}: synced ({})", describe_tally(*changes))
        }
        AccountStatus::Failed(error) => format!("{account}: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synced(new_messages: u32, flag_changes: u32) -> EngineEvent {
        EngineEvent::MailboxSynced {
            account: "work".to_owned(),
            mailbox: "INBOX".to_owned(),
            counts: SyncCounts {
                new_messages,
                flag_changes,
                removed: 0,
                reset: false,
            },
        }
    }

    fn text(status: &SyncStatus) -> Vec<String> {
        status
            .iter()
            .map(|(account, status)| describe(account, status))
            .collect()
    }

    #[test]
    fn the_origin_shows_scheme_host_and_a_non_default_port_only() {
        assert_eq!(
            origin_of("https://dav.other.example/remote.php/dav/"),
            "https://dav.other.example"
        );
        assert_eq!(
            origin_of("https://dav.other.example:8443/x?y=1"),
            "https://dav.other.example:8443"
        );
        assert_eq!(
            origin_of("https://dav.other.example:443/"),
            "https://dav.other.example"
        );
        assert_eq!(
            origin_of("HTTPS://Dav.Other.example/"),
            "https://Dav.Other.example"
        );
        assert_eq!(origin_of("http://localhost:80/"), "http://localhost");
        // User info never makes it into what is shown as the host.
        assert_eq!(
            origin_of("https://dav.other.example@evil.example/"),
            "https://evil.example"
        );
    }

    #[test]
    fn a_redirect_to_another_host_fails_the_account_with_its_target_named() {
        let mut status = SyncStatus::new();
        apply(
            &mut status,
            &EngineEvent::DavRedirected {
                account: "cloud".to_owned(),
                from: "cloud.example.org".to_owned(),
                to: "https://dav.other.example/dav/".to_owned(),
            },
        );
        assert!(matches!(
            status.get("cloud"),
            Some(AccountStatus::Failed(_))
        ));
        let [line] = &text(&status)[..] else {
            panic!("one account");
        };
        assert!(line.starts_with("cloud: cloud.example.org sends"), "{line}");
        assert!(line.contains("https://dav.other.example;"), "{line}");
        // A later successful sync clears it.
        apply(
            &mut status,
            &EngineEvent::DavSyncFinished {
                account: "cloud".to_owned(),
            },
        );
        assert_eq!(text(&status), ["cloud: synced (no changes)"]);
    }

    #[test]
    fn a_sync_adds_up_its_mailboxes() {
        let mut status = SyncStatus::new();
        let account = "work".to_owned();
        apply(
            &mut status,
            &EngineEvent::SyncStarted {
                account: account.clone(),
            },
        );
        assert_eq!(text(&status), ["work: syncing…"]);
        apply(&mut status, &synced(2, 0));
        apply(&mut status, &synced(1, 4));
        assert_eq!(text(&status), ["work: syncing… (3 new, 4 changed)"]);
        apply(
            &mut status,
            &EngineEvent::SyncFinished {
                account: account.clone(),
            },
        );
        assert_eq!(text(&status), ["work: synced (3 new, 4 changed)"]);

        apply(
            &mut status,
            &EngineEvent::SyncStarted {
                account: account.clone(),
            },
        );
        apply(&mut status, &EngineEvent::SyncFinished { account });
        assert_eq!(text(&status), ["work: synced (no changes)"]);
    }

    #[test]
    fn failures_show_the_error() {
        let mut status = SyncStatus::new();
        apply(
            &mut status,
            &EngineEvent::SyncFailed {
                account: "home".to_owned(),
                error: "connection refused".to_owned(),
            },
        );
        apply(&mut status, &synced(1, 0));
        assert_eq!(
            text(&status),
            ["home: connection refused", "work: syncing… (1 new)"]
        );
    }

    #[test]
    fn lost_events_forget_the_running_syncs() {
        let mut status = SyncStatus::new();
        apply(&mut status, &synced(1, 0));
        apply(
            &mut status,
            &EngineEvent::SyncFinished {
                account: "home".to_owned(),
            },
        );
        forget_running(&mut status);
        assert_eq!(text(&status), ["home: synced (no changes)"]);
    }
}
