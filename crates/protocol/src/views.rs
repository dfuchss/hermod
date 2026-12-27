//! The view "All unread" over several mailboxes, and the view Hermod reopens at the next start.

use serde::{Deserialize, Serialize};

/// Which folders All unread looks in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SmartFolders {
    /// The Inbox and the user's own folders (never Junk, Trash, Sent, Drafts or Archive).
    #[default]
    All,
    /// Only the Inboxes.
    Inboxes,
}

/// The settings of All unread, the one list of the unread mail of several accounts
/// (`[smart_inbox]` in the accounts file).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmartInbox {
    /// The sidebar shows All unread above the accounts.
    #[serde(default)]
    pub all_unread: bool,
    #[serde(default)]
    pub folders: SmartFolders,
    /// The accounts left out, by id: an account added later takes part.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leave_out: Vec<String>,
}

impl SmartInbox {
    /// Nothing chosen (the accounts file then omits the table).
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    /// Whether the mail of `account` takes part.
    #[must_use]
    pub fn includes(&self, account: &str) -> bool {
        !self.leave_out.iter().any(|left_out| left_out == account)
    }
}

/// The screens Hermod reopens (not the settings: under them is one of these).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LastScreen {
    #[default]
    Mail,
    Calendar,
    Contacts,
}

/// The list that was open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LastFolder {
    /// A mailbox by its account and its name on the server.
    Mailbox {
        account: String,
        name: String,
    },
    AllUnread,
}

/// What was open when Hermod was closed: names and an id, nothing of the mail itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastView {
    #[serde(default)]
    pub screen: LastScreen,
    pub folder: LastFolder,
    /// The selected message, by its id in the store (which never gives an id twice).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_takes_part_unless_it_is_left_out() {
        let settings = SmartInbox {
            leave_out: vec!["club".to_owned()],
            ..SmartInbox::default()
        };
        assert!(settings.includes("work"));
        assert!(!settings.includes("club"));
        assert!(!settings.is_default());
    }

    #[test]
    fn views_are_written_in_plain_words() {
        let view = LastView {
            screen: LastScreen::Calendar,
            folder: LastFolder::AllUnread,
            message: None,
        };
        let json = serde_json::to_string(&view).unwrap();
        assert_eq!(json, r#"{"screen":"calendar","folder":"all-unread"}"#);
        assert_eq!(serde_json::from_str::<LastView>(&json).unwrap(), view);
        let folder = LastFolder::Mailbox {
            account: "work".to_owned(),
            name: "INBOX".to_owned(),
        };
        assert_eq!(
            serde_json::to_string(&folder).unwrap(),
            r#"{"mailbox":{"account":"work","name":"INBOX"}}"#
        );
    }
}
