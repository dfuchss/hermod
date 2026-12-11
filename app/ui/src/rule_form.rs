//! A mail rule as the rule editor edits it: plain fields for every kind of condition and
//! action, so switching a condition's kind keeps what was typed. [`RuleForm::to_rule`] turns
//! it back into a [`MailRule`] or says what is missing; the backend checks the rest.

use hermod_protocol::{
    HeaderCondition, MailRule, RuleAction, RuleCondition, RuleMatch, TextCondition, TextTest,
};

/// What a condition looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Field {
    From,
    Recipient,
    Subject,
    Header,
    LargerThan,
    SmallerThan,
    HasAttachment,
}

impl Field {
    pub(crate) const ALL: [Self; 7] = [
        Self::From,
        Self::Recipient,
        Self::Subject,
        Self::Header,
        Self::LargerThan,
        Self::SmallerThan,
        Self::HasAttachment,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::From => "From",
            Self::Recipient => "To or Cc",
            Self::Subject => "Subject",
            Self::Header => "Header field",
            Self::LargerThan => "Size is larger than",
            Self::SmallerThan => "Size is smaller than",
            Self::HasAttachment => "Has attachments",
        }
    }

    /// Compared as text (with a test and a value).
    pub(crate) fn is_text(self) -> bool {
        matches!(
            self,
            Self::From | Self::Recipient | Self::Subject | Self::Header
        )
    }

    /// Compared as a size in kilobytes.
    pub(crate) fn is_size(self) -> bool {
        matches!(self, Self::LargerThan | Self::SmallerThan)
    }
}

/// One condition being edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConditionForm {
    pub field: Field,
    /// The header field's name (for [`Field::Header`]).
    pub header: String,
    pub test: TextTest,
    /// The text, or the size in KB.
    pub value: String,
}

impl Default for ConditionForm {
    fn default() -> Self {
        Self {
            field: Field::From,
            header: String::new(),
            test: TextTest::Contains,
            value: String::new(),
        }
    }
}

/// What an action does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionKind {
    Move,
    Copy,
    MarkRead,
    Flag,
    Delete,
    Junk,
}

impl ActionKind {
    pub(crate) const ALL: [Self; 6] = [
        Self::Move,
        Self::Copy,
        Self::MarkRead,
        Self::Flag,
        Self::Delete,
        Self::Junk,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Move => "Move to folder",
            Self::Copy => "Copy to folder",
            Self::MarkRead => "Mark as read",
            Self::Flag => "Flag",
            Self::Delete => "Delete (move to Trash)",
            Self::Junk => "Mark as junk",
        }
    }

    pub(crate) fn needs_folder(self) -> bool {
        matches!(self, Self::Move | Self::Copy)
    }
}

/// One action being edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ActionForm {
    pub kind: ActionKind,
    pub folder: Option<i64>,
}

/// A rule being edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RuleForm {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// Applies to every account; else to `accounts`.
    pub every_account: bool,
    pub accounts: Vec<String>,
    pub mode: RuleMatch,
    pub conditions: Vec<ConditionForm>,
    pub actions: Vec<ActionForm>,
    pub stop: bool,
    pub problem: Option<String>,
}

impl RuleForm {
    /// A new rule for `account` (the first account, say): one empty From condition, moving
    /// to a folder still to choose.
    pub(crate) fn new(account: Option<String>) -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            enabled: true,
            every_account: account.is_none(),
            accounts: account.into_iter().collect(),
            mode: RuleMatch::All,
            conditions: vec![ConditionForm::default()],
            actions: vec![ActionForm {
                kind: ActionKind::Move,
                folder: None,
            }],
            stop: false,
            problem: None,
        }
    }

    /// A new rule for mail like a message of `account`: from its sender with its subject.
    pub(crate) fn from_message(account: &str, sender: Option<&str>, subject: Option<&str>) -> Self {
        let text = |field, value: &str| ConditionForm {
            field,
            value: value.to_owned(),
            ..ConditionForm::default()
        };
        let mut form = Self::new(Some(account.to_owned()));
        form.conditions = sender
            .filter(|sender| !sender.trim().is_empty())
            .map(|sender| text(Field::From, sender))
            .into_iter()
            .chain(
                subject
                    .filter(|subject| !subject.trim().is_empty())
                    .map(|subject| text(Field::Subject, subject)),
            )
            .collect();
        if form.conditions.is_empty() {
            form.conditions.push(ConditionForm::default());
        }
        form.name = match sender {
            Some(sender) if !sender.trim().is_empty() => format!("Mail from {sender}"),
            _ => "New rule".to_owned(),
        };
        form
    }

    pub(crate) fn from_rule(rule: &MailRule) -> Self {
        Self {
            id: rule.id.clone(),
            name: rule.name.clone(),
            enabled: rule.enabled,
            every_account: rule.accounts.is_none(),
            accounts: rule.accounts.clone().unwrap_or_default(),
            mode: rule.mode,
            conditions: rule.conditions.iter().map(condition_form).collect(),
            actions: rule.actions.iter().map(action_form).collect(),
            stop: rule.stop,
            problem: rule.problem.clone(),
        }
    }

    /// The account whose folders the actions can choose: the rule's only account.
    pub(crate) fn folder_account(&self) -> Option<&str> {
        match self.accounts.as_slice() {
            [account] if !self.every_account => Some(account),
            _ => None,
        }
    }

    /// The rule, or what the user still has to fill in.
    pub(crate) fn to_rule(&self) -> Result<MailRule, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Give the rule a name.".to_owned());
        }
        if !self.every_account && self.accounts.is_empty() {
            return Err("Choose at least one account.".to_owned());
        }
        let conditions = self
            .conditions
            .iter()
            .map(condition)
            .collect::<Result<Vec<_>, _>>()?;
        let actions = self
            .actions
            .iter()
            .map(|action| self.action(*action))
            .collect::<Result<Vec<_>, _>>()?;
        if conditions.is_empty() || actions.is_empty() {
            return Err("A rule needs at least one condition and one action.".to_owned());
        }
        Ok(MailRule {
            id: self.id.clone(),
            name: name.to_owned(),
            enabled: self.enabled,
            accounts: (!self.every_account).then(|| self.accounts.clone()),
            mode: self.mode,
            conditions,
            actions,
            stop: self.stop,
            problem: self.problem.clone(),
        })
    }

    fn action(&self, action: ActionForm) -> Result<RuleAction, String> {
        let folder = || {
            if self.folder_account().is_none() {
                return Err(
                    "Moving or copying needs the rule to apply to one account only.".to_owned(),
                );
            }
            action
                .folder
                .ok_or_else(|| "Choose the folder to move or copy to.".to_owned())
        };
        Ok(match action.kind {
            ActionKind::Move => RuleAction::Move { folder: folder()? },
            ActionKind::Copy => RuleAction::Copy { folder: folder()? },
            ActionKind::MarkRead => RuleAction::MarkRead,
            ActionKind::Flag => RuleAction::Flag,
            ActionKind::Delete => RuleAction::Delete,
            ActionKind::Junk => RuleAction::Junk,
        })
    }
}

fn condition_form(condition: &RuleCondition) -> ConditionForm {
    let text = |field, text: &TextCondition| ConditionForm {
        field,
        header: String::new(),
        test: text.test,
        value: text.value.clone(),
    };
    let size = |field, kilobytes: u64| ConditionForm {
        field,
        value: kilobytes.to_string(),
        ..ConditionForm::default()
    };
    match condition {
        RuleCondition::From(condition) => text(Field::From, condition),
        RuleCondition::Recipient(condition) => text(Field::Recipient, condition),
        RuleCondition::Subject(condition) => text(Field::Subject, condition),
        RuleCondition::Header(header) => ConditionForm {
            field: Field::Header,
            header: header.name.clone(),
            test: header.test,
            value: header.value.clone(),
        },
        RuleCondition::LargerThan { kilobytes } => size(Field::LargerThan, *kilobytes),
        RuleCondition::SmallerThan { kilobytes } => size(Field::SmallerThan, *kilobytes),
        RuleCondition::HasAttachment => ConditionForm {
            field: Field::HasAttachment,
            ..ConditionForm::default()
        },
    }
}

fn action_form(action: &RuleAction) -> ActionForm {
    let (kind, folder) = match *action {
        RuleAction::Move { folder } => (ActionKind::Move, Some(folder)),
        RuleAction::Copy { folder } => (ActionKind::Copy, Some(folder)),
        RuleAction::MarkRead => (ActionKind::MarkRead, None),
        RuleAction::Flag => (ActionKind::Flag, None),
        RuleAction::Delete => (ActionKind::Delete, None),
        RuleAction::Junk => (ActionKind::Junk, None),
    };
    ActionForm { kind, folder }
}

fn condition(form: &ConditionForm) -> Result<RuleCondition, String> {
    let value = form.value.trim();
    let text = || {
        if value.is_empty() {
            return Err(format!("Fill in what {} should match.", form.field.label()));
        }
        Ok(TextCondition {
            test: form.test,
            value: value.to_owned(),
        })
    };
    let kilobytes = || {
        value
            .parse::<u64>()
            .map_err(|_| "Give sizes as a whole number of KB.".to_owned())
    };
    Ok(match form.field {
        Field::From => RuleCondition::From(text()?),
        Field::Recipient => RuleCondition::Recipient(text()?),
        Field::Subject => RuleCondition::Subject(text()?),
        Field::Header => {
            let name = form.header.trim();
            if name.is_empty() {
                return Err("Name the header field to look at, e.g. List-Id.".to_owned());
            }
            let text = text()?;
            RuleCondition::Header(HeaderCondition {
                name: name.to_owned(),
                test: text.test,
                value: text.value,
            })
        }
        Field::LargerThan => RuleCondition::LargerThan {
            kilobytes: kilobytes()?,
        },
        Field::SmallerThan => RuleCondition::SmallerThan {
            kilobytes: kilobytes()?,
        },
        Field::HasAttachment => RuleCondition::HasAttachment,
    })
}

/// One line about what the rule does, e.g. `From contains “list” → Move to Lists`.
pub(crate) fn summary(rule: &MailRule, folder_name: impl Fn(i64) -> Option<String>) -> String {
    let joiner = match rule.mode {
        RuleMatch::All => " and ",
        RuleMatch::Any => " or ",
    };
    let conditions: Vec<String> = rule.conditions.iter().map(describe_condition).collect();
    let actions: Vec<String> = rule
        .actions
        .iter()
        .map(|action| describe_action(action, &folder_name))
        .collect();
    format!("{} → {}", conditions.join(joiner), actions.join(", "))
}

fn describe_condition(condition: &RuleCondition) -> String {
    let form = condition_form(condition);
    match condition {
        RuleCondition::Header(header) => {
            format!("{} {} “{}”", header.name, header.test.label(), header.value)
        }
        RuleCondition::LargerThan { kilobytes } | RuleCondition::SmallerThan { kilobytes } => {
            format!("{} {kilobytes} KB", form.field.label())
        }
        RuleCondition::HasAttachment => form.field.label().to_owned(),
        _ => format!(
            "{} {} “{}”",
            form.field.label(),
            form.test.label(),
            form.value
        ),
    }
}

fn describe_action(action: &RuleAction, folder_name: &impl Fn(i64) -> Option<String>) -> String {
    let folder = |folder: i64| folder_name(folder).unwrap_or_else(|| "a deleted folder".to_owned());
    match *action {
        RuleAction::Move { folder: id } => format!("Move to {}", folder(id)),
        RuleAction::Copy { folder: id } => format!("Copy to {}", folder(id)),
        other => action_form(&other).kind.label().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_survives_the_form_unchanged() {
        let rule = MailRule {
            id: "r1".to_owned(),
            name: "Everything".to_owned(),
            enabled: false,
            accounts: Some(vec!["work".to_owned()]),
            mode: RuleMatch::Any,
            conditions: vec![
                RuleCondition::From(TextCondition {
                    test: TextTest::Wildcard,
                    value: "*@example.org".to_owned(),
                }),
                RuleCondition::Header(HeaderCondition {
                    name: "List-Id".to_owned(),
                    test: TextTest::NotContains,
                    value: "rust".to_owned(),
                }),
                RuleCondition::SmallerThan { kilobytes: 12 },
                RuleCondition::HasAttachment,
            ],
            actions: vec![
                RuleAction::Copy { folder: 3 },
                RuleAction::MarkRead,
                RuleAction::Junk,
            ],
            stop: true,
            problem: Some("Its folder was deleted.".to_owned()),
        };
        assert_eq!(RuleForm::from_rule(&rule).to_rule(), Ok(rule));
    }

    #[test]
    fn a_rule_from_a_message_matches_its_sender_and_subject() {
        let form = RuleForm::from_message("work", Some("ann@example.org"), Some("Weekly"));
        assert_eq!(form.name, "Mail from ann@example.org");
        assert_eq!(form.accounts, ["work"]);
        assert_eq!(form.folder_account(), Some("work"));
        let fields: Vec<(Field, &str)> = form
            .conditions
            .iter()
            .map(|condition| (condition.field, condition.value.as_str()))
            .collect();
        assert_eq!(
            fields,
            [(Field::From, "ann@example.org"), (Field::Subject, "Weekly")]
        );
        // The folder is still to choose.
        assert!(form.to_rule().unwrap_err().contains("folder"));
        let without = RuleForm::from_message("work", None, Some(" "));
        assert_eq!(without.conditions, [ConditionForm::default()]);
    }

    #[test]
    fn missing_parts_are_named() {
        let mut form = RuleForm::new(Some("work".to_owned()));
        form.name = "Lists".to_owned();
        form.actions = vec![ActionForm {
            kind: ActionKind::Flag,
            folder: None,
        }];
        assert!(form.to_rule().unwrap_err().contains("From"));
        form.conditions[0].value = "list".to_owned();
        assert!(form.to_rule().is_ok());
        form.conditions[0].field = Field::Header;
        assert!(form.to_rule().unwrap_err().contains("header"));
        form.conditions[0].field = Field::LargerThan;
        form.conditions[0].value = "a lot".to_owned();
        assert!(form.to_rule().unwrap_err().contains("KB"));
        form.every_account = true;
        form.conditions[0].value = "10".to_owned();
        form.actions[0].kind = ActionKind::Move;
        form.actions[0].folder = Some(1);
        assert!(form.to_rule().unwrap_err().contains("one account"));
        form.name = " ".to_owned();
        assert!(form.to_rule().unwrap_err().contains("name"));
    }

    #[test]
    fn the_summary_reads_as_a_sentence() {
        let rule = MailRule {
            name: "Lists".to_owned(),
            mode: RuleMatch::Any,
            conditions: vec![
                RuleCondition::From(TextCondition {
                    test: TextTest::Contains,
                    value: "list".to_owned(),
                }),
                RuleCondition::LargerThan { kilobytes: 5 },
            ],
            actions: vec![
                RuleAction::Move { folder: 7 },
                RuleAction::Copy { folder: 8 },
                RuleAction::Flag,
            ],
            ..MailRule::default()
        };
        let named = |folder: i64| (folder == 7).then(|| "Lists".to_owned());
        assert_eq!(
            summary(&rule, named),
            "From contains “list” or Size is larger than 5 KB → Move to Lists, \
             Copy to a deleted folder, Flag"
        );
    }
}
