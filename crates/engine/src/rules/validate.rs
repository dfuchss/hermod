//! Checking rules before they are saved: every rule needs a name, conditions and actions that
//! make sense, accounts that exist, and folders of its (one) account. New rules get their id.

use super::matching::{MAX_VALUE, wildcard};
use crate::error::Error;
use hermod_core::{AccountId, MailboxId};
use hermod_protocol::{MailRule, RuleCondition, TextTest};
use hermod_store::Store;
use std::collections::HashSet;

/// Limits that keep a rule (and the accounts file) reasonable.
const MAX_NAME: usize = 100;
const MAX_CONDITIONS: usize = 20;
const MAX_ACTIONS: usize = 10;
const MAX_KILOBYTES: u64 = 10_000_000;
pub(crate) const MAX_RULES: usize = 500;

/// The rules, checked, with ids for new ones (and for repeated ids); an enabled rule loses
/// its problem. Folders are only checked for enabled rules: a rule turned off because its
/// folder went must still be saved (moved in the list, say).
pub(crate) fn checked(
    store: &Store,
    accounts: &[AccountId],
    rules: Vec<MailRule>,
) -> Result<Vec<MailRule>, Error> {
    if rules.len() > MAX_RULES {
        return Err(invalid(format!("at most {MAX_RULES} rules")));
    }
    let mut rules = rules
        .into_iter()
        .map(|mut rule| {
            rule.name = rule.name.trim().to_owned();
            check_shape(&rule).map_err(|reason| named(&rule, &reason))?;
            check_accounts(&rule, accounts).map_err(|reason| named(&rule, &reason))?;
            if rule.enabled {
                check_folders(store, &rule).map_err(|reason| named(&rule, &reason))?;
                rule.problem = None;
            }
            Ok(rule)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    give_ids(&mut rules);
    Ok(rules)
}

/// Gives a new id to every rule without a usable one: none, one an earlier rule has, or one
/// that is not a short token (ids name rules in the memory of handled mail). True if any
/// rule got one.
pub(crate) fn give_ids(rules: &mut [MailRule]) -> bool {
    let mut ids = HashSet::new();
    let mut given = false;
    for rule in rules {
        if !is_rule_id(&rule.id) || !ids.insert(rule.id.clone()) {
            rule.id = uuid::Uuid::new_v4().to_string();
            ids.insert(rule.id.clone());
            given = true;
        }
    }
    given
}

/// A rule id: 1 to 64 ASCII letters, digits, `-` and `_` (the engine gives UUIDs).
fn is_rule_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn invalid(reason: String) -> Error {
    Error::InvalidSettings(reason)
}

fn named(rule: &MailRule, reason: &str) -> Error {
    if rule.name.is_empty() {
        invalid(format!("A rule {reason}"))
    } else {
        invalid(format!("The rule “{}” {reason}", rule.name))
    }
}

/// Name, conditions and actions.
fn check_shape(rule: &MailRule) -> Result<(), String> {
    if rule.name.is_empty() {
        return Err("needs a name".to_owned());
    }
    if rule.name.chars().count() > MAX_NAME || rule.name.chars().any(char::is_control) {
        return Err(format!(
            "needs a shorter name (at most {MAX_NAME} characters, one line)"
        ));
    }
    if rule.conditions.is_empty() || rule.conditions.len() > MAX_CONDITIONS {
        return Err(format!("needs 1 to {MAX_CONDITIONS} conditions"));
    }
    if rule.actions.is_empty() || rule.actions.len() > MAX_ACTIONS {
        return Err(format!("needs 1 to {MAX_ACTIONS} actions"));
    }
    rule.conditions.iter().try_for_each(check_condition)
}

fn check_condition(condition: &RuleCondition) -> Result<(), String> {
    match condition {
        RuleCondition::LargerThan { kilobytes } if *kilobytes > MAX_KILOBYTES => {
            Err("tests for a size that is too large".to_owned())
        }
        RuleCondition::SmallerThan { kilobytes } if *kilobytes == 0 => {
            Err("tests for mail smaller than 0 KB, which there is none of".to_owned())
        }
        RuleCondition::Header(header) if !is_field_name(&header.name) => Err(format!(
            "tests the header field {:?}, which is not a field name",
            header.name
        )),
        _ => match condition.text() {
            Some((_, value)) if value.trim().is_empty() => {
                Err("has a condition without text to look for".to_owned())
            }
            Some((_, value)) if value.chars().count() > MAX_VALUE => Err(format!(
                "has a condition with too long a text (at most {MAX_VALUE} characters)"
            )),
            // Header fields are compared unfolded, on one line.
            Some((_, value)) if value.chars().any(char::is_control) => {
                Err("has a condition whose text is not one line".to_owned())
            }
            Some((TextTest::Wildcard, value)) => wildcard(value).map(drop),
            _ => Ok(()),
        },
    }
}

/// A header field name (RFC 5322: printable ASCII without colon), at most 100 characters.
fn is_field_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b':')
}

/// The accounts it names exist; one with folders applies to their account alone. A rule that
/// is off may be left without an account (the engine turned it off when its account was
/// removed), so that the other rules can still be saved.
fn check_accounts(rule: &MailRule, accounts: &[AccountId]) -> Result<(), String> {
    if let Some(chosen) = &rule.accounts {
        if chosen.is_empty() && !rule.enabled {
            return Ok(());
        }
        if chosen.is_empty() {
            return Err("applies to no account; choose at least one".to_owned());
        }
        if let Some(unknown) = chosen
            .iter()
            .find(|id| !accounts.iter().any(|known| known.as_str() == id.as_str()))
        {
            return Err(format!("applies to {unknown}, which is not an account"));
        }
    }
    let one_account = rule
        .accounts
        .as_ref()
        .is_some_and(|chosen| chosen.len() == 1);
    if rule.folders().next().is_some() && !one_account {
        return Err(
            "moves or copies to a folder, so it must apply to that folder's account only"
                .to_owned(),
        );
    }
    Ok(())
}

/// Every folder it moves or copies to exists (and is not being deleted) in its account.
fn check_folders(store: &Store, rule: &MailRule) -> Result<(), String> {
    let Some(account) = rule.accounts.as_ref().and_then(|chosen| chosen.first()) else {
        return Ok(());
    };
    for folder in rule.folders() {
        let owner =
            super::folder_owner(store, MailboxId(folder)).map_err(|error| error.to_string())?;
        match owner {
            Some(owner) if owner.as_str() == account => {}
            Some(_) => return Err(format!("moves or copies to a folder outside {account}")),
            None => return Err("moves or copies to a folder that no longer exists".to_owned()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_field_names_are_printable_ascii_without_colon() {
        assert!(is_field_name("List-Id"));
        assert!(is_field_name("X-Spam-Flag"));
        assert!(!is_field_name(""));
        assert!(!is_field_name("Subject:"));
        assert!(!is_field_name("Two words"));
        assert!(!is_field_name("Ünïcode"));
    }

    #[test]
    fn condition_texts_are_one_line() {
        let subject = |value: &str| {
            RuleCondition::Subject(hermod_protocol::TextCondition {
                test: TextTest::Contains,
                value: value.to_owned(),
            })
        };
        assert_eq!(check_condition(&subject("weekly digest")), Ok(()));
        assert!(check_condition(&subject("weekly\r\nBcc: x")).is_err());
        assert!(check_condition(&subject("tab\there")).is_err());
    }

    #[test]
    fn rules_without_a_usable_id_get_a_new_one() {
        let named = |id: &str| MailRule {
            id: id.to_owned(),
            ..MailRule::default()
        };
        let mut rules = vec![named("r-1"), named(""), named("r-1"), named("has space")];
        assert!(give_ids(&mut rules));
        assert_eq!(rules[0].id, "r-1");
        let ids: HashSet<&str> = rules.iter().map(|rule| rule.id.as_str()).collect();
        assert_eq!(ids.len(), 4);
        assert!(rules.iter().all(|rule| is_rule_id(&rule.id)));
        assert!(!give_ids(&mut rules));
    }

    #[test]
    fn a_rule_left_without_an_account_is_saved_while_off() {
        let orphan = MailRule {
            name: "Lists".to_owned(),
            enabled: false,
            accounts: Some(Vec::new()),
            actions: vec![hermod_protocol::RuleAction::Move { folder: 3 }],
            ..MailRule::default()
        };
        let accounts = [AccountId::new("work").unwrap()];
        assert_eq!(check_accounts(&orphan, &accounts), Ok(()));
        let on = MailRule {
            enabled: true,
            ..orphan
        };
        assert!(check_accounts(&on, &accounts).is_err());
    }
}
