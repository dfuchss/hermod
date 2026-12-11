//! Client-side mail rules: conditions on a message's headers, size and attachments, and what
//! to do with matching mail (move, copy, mark read, flag, delete, junk). They live in the
//! accounts file as an ordered list (`[[rule]]`) and run on new mail in an INBOX and on demand.

use serde::{Deserialize, Serialize};

/// One rule. Rules run in order; `stop` ends the run for a message the rule matched.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailRule {
    /// Stable id, given by the engine to a new rule (sent empty); it names the rule in the
    /// memory of the mail it already handled.
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// The mail accounts it applies to; None: every one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<String>>,
    /// Whether all or any of the conditions must hold.
    #[serde(default, rename = "match")]
    pub mode: RuleMatch,
    #[serde(default, rename = "condition")]
    pub conditions: Vec<RuleCondition>,
    #[serde(default, rename = "action")]
    pub actions: Vec<RuleAction>,
    /// No later rule runs on a message this one matched.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop: bool,
    /// Why the engine turned the rule off (its folder was deleted, say); cleared once the user
    /// turns it on again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

fn enabled_by_default() -> bool {
    true
}

impl MailRule {
    /// The folders (mailbox ids) its actions move or copy mail to.
    pub fn folders(&self) -> impl Iterator<Item = i64> + '_ {
        self.actions.iter().filter_map(RuleAction::folder)
    }

    /// Whether it applies to mail of `account`.
    pub fn applies_to(&self, account: &str) -> bool {
        self.accounts
            .as_ref()
            .is_none_or(|accounts| accounts.iter().any(|known| known == account))
    }
}

/// Whether every condition must hold, or one is enough.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleMatch {
    #[default]
    All,
    Any,
}

/// What a rule looks at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "field", rename_all = "kebab-case")]
pub enum RuleCondition {
    From(TextCondition),
    /// Any recipient in To or Cc.
    Recipient(TextCondition),
    Subject(TextCondition),
    /// Any header field, by name (e.g. `List-Id`).
    Header(HeaderCondition),
    LargerThan {
        kilobytes: u64,
    },
    SmallerThan {
        kilobytes: u64,
    },
    HasAttachment,
}

impl RuleCondition {
    /// The text test of a text condition.
    pub fn text(&self) -> Option<(TextTest, &str)> {
        match self {
            Self::From(text) | Self::Recipient(text) | Self::Subject(text) => {
                Some((text.test, text.value.as_str()))
            }
            Self::Header(header) => Some((header.test, header.value.as_str())),
            Self::LargerThan { .. } | Self::SmallerThan { .. } | Self::HasAttachment => None,
        }
    }
}

/// A test of a text field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextCondition {
    #[serde(default)]
    pub test: TextTest,
    pub value: String,
}

/// A test of a named header field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderCondition {
    pub name: String,
    #[serde(default)]
    pub test: TextTest,
    pub value: String,
}

/// How text is compared; always without regard to case. An address field is compared as a
/// whole and address by address.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextTest {
    #[default]
    Contains,
    NotContains,
    Equals,
    StartsWith,
    /// `*` stands for any text, `?` for one character; the whole text must match.
    Wildcard,
}

impl TextTest {
    pub const ALL: [Self; 5] = [
        Self::Contains,
        Self::NotContains,
        Self::Equals,
        Self::StartsWith,
        Self::Wildcard,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::NotContains => "does not contain",
            Self::Equals => "is",
            Self::StartsWith => "starts with",
            Self::Wildcard => "matches",
        }
    }
}

/// What a rule does with matching mail. A move, delete or junk ends the run for the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum RuleAction {
    /// To a folder of the rule's account, by mailbox id (which survives renames).
    Move {
        folder: i64,
    },
    Copy {
        folder: i64,
    },
    MarkRead,
    Flag,
    /// To Trash (deleted for good in Trash or without one).
    Delete,
    /// To the Junk folder.
    Junk,
}

impl RuleAction {
    /// The folder it moves or copies to.
    pub fn folder(&self) -> Option<i64> {
        match self {
            Self::Move { folder } | Self::Copy { folder } => Some(*folder),
            _ => None,
        }
    }

    /// Whether the message leaves its folder.
    pub fn is_final(&self) -> bool {
        matches!(self, Self::Move { .. } | Self::Delete | Self::Junk)
    }
}

/// What running the rules on a folder did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleRun {
    /// Messages looked at.
    pub checked: usize,
    /// Messages a rule did something to.
    pub matched: usize,
    /// The action of the changes (for `undo_action`), if any were queued.
    pub action: Option<i64>,
    /// The changes can be undone while they are held: only moves, deletes and copies (flag
    /// changes are not held).
    pub undoable: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_serialise_with_tagged_conditions_and_actions() {
        let rule = MailRule {
            id: "r1".to_owned(),
            name: "Lists".to_owned(),
            enabled: true,
            accounts: Some(vec!["work".to_owned()]),
            mode: RuleMatch::Any,
            conditions: vec![
                RuleCondition::Header(HeaderCondition {
                    name: "List-Id".to_owned(),
                    test: TextTest::Contains,
                    value: "rust".to_owned(),
                }),
                RuleCondition::LargerThan { kilobytes: 5 },
                RuleCondition::HasAttachment,
            ],
            actions: vec![RuleAction::Move { folder: 3 }, RuleAction::MarkRead],
            stop: true,
            problem: None,
        };
        let json = serde_json::to_string(&rule).unwrap();
        assert!(json.contains(r#""field":"header""#), "{json}");
        assert!(json.contains(r#""action":"move","folder":3"#), "{json}");
        assert_eq!(serde_json::from_str::<MailRule>(&json).unwrap(), rule);
        assert_eq!(rule.folders().collect::<Vec<_>>(), [3]);
        assert!(rule.applies_to("work"));
        assert!(!rule.applies_to("home"));
    }

    #[test]
    fn a_rule_is_on_and_for_every_account_unless_said_otherwise() {
        let rule: MailRule = serde_json::from_str(r#"{"name":"x"}"#).unwrap();
        assert!(rule.enabled);
        assert!(rule.applies_to("anything"));
        assert_eq!(rule.mode, RuleMatch::All);
    }
}
