//! Whether a rule matches a message: its conditions on the indexed header fields, the size,
//! the attachments and (only for rules that ask for one) any named header field.
//!
//! Text is compared without regard to case. Wildcards (`*`, `?`) become size-limited regexes of
//! the `regex` crate, which matches in linear time: a rule cannot make matching slow (no
//! user-written regex, no backtracking).

use hermod_protocol::{MailRule, RuleCondition, RuleMatch, TextTest};
use regex::{Regex, RegexBuilder};

/// Longest text a condition may test for.
pub(crate) const MAX_VALUE: usize = 500;

/// Most a compiled wildcard may take (bytes of program, and of its lazy DFA).
const WILDCARD_SIZE: usize = 1 << 16;
const WILDCARD_DFA_SIZE: usize = 1 << 20;

/// What the rules look at in a message, lowercase.
#[derive(Debug, Clone, Default)]
pub(crate) struct Mail {
    pub(crate) from: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) cc: Option<String>,
    pub(crate) subject: Option<String>,
    pub(crate) size: u64,
    pub(crate) has_attachments: bool,
    /// The raw message, if a rule tests a named header field.
    pub(crate) raw: Option<Vec<u8>>,
}

/// A rule ready to match: its wildcards compiled, its text lowercase.
pub(crate) struct CompiledRule {
    pub(crate) rule: MailRule,
    tests: Vec<Option<TextMatcher>>,
}

/// One text test, ready to run.
struct TextMatcher {
    test: TextTest,
    value: String,
    wildcard: Option<Regex>,
}

impl CompiledRule {
    /// Compiles the rule; fails (with the reason) on a wildcard that is too large.
    pub(crate) fn new(rule: MailRule) -> Result<Self, String> {
        let tests = rule
            .conditions
            .iter()
            .map(|condition| condition.text().map(TextMatcher::new).transpose())
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { rule, tests })
    }

    /// Whether the rule tests a named header field (it needs the raw message).
    pub(crate) fn needs_headers(&self) -> bool {
        self.rule
            .conditions
            .iter()
            .any(|condition| matches!(condition, RuleCondition::Header(_)))
    }

    pub(crate) fn matches(&self, mail: &Mail) -> bool {
        let mut results = self
            .rule
            .conditions
            .iter()
            .zip(&self.tests)
            .map(|(condition, test)| holds(condition, test.as_ref(), mail));
        match self.rule.mode {
            RuleMatch::All => results.all(std::convert::identity),
            RuleMatch::Any => results.any(std::convert::identity),
        }
    }
}

impl TextMatcher {
    fn new((test, value): (TextTest, &str)) -> Result<Self, String> {
        let wildcard = match test {
            TextTest::Wildcard => Some(wildcard(value)?),
            _ => None,
        };
        Ok(Self {
            test,
            value: value.to_lowercase(),
            wildcard,
        })
    }

    /// Whether the test passes for the texts (lowercase) of a field: a positive test for any
    /// of them, "does not contain" for none.
    fn passes(&self, texts: &[String]) -> bool {
        let value = self.value.as_str();
        match self.test {
            TextTest::Contains => texts.iter().any(|text| text.contains(value)),
            TextTest::NotContains => !texts.iter().any(|text| text.contains(value)),
            TextTest::Equals => texts.iter().any(|text| text == value),
            TextTest::StartsWith => texts.iter().any(|text| text.starts_with(value)),
            TextTest::Wildcard => self
                .wildcard
                .as_ref()
                .is_some_and(|wildcard| texts.iter().any(|text| wildcard.is_match(text))),
        }
    }
}

/// A wildcard pattern as a regex that must match the whole text: `*` any text, `?` one
/// character, everything else literally.
pub(crate) fn wildcard(pattern: &str) -> Result<Regex, String> {
    let mut expression = String::from("^");
    let mut buffer = [0; 4];
    for character in pattern.chars() {
        match character {
            '*' => expression.push_str(".*"),
            '?' => expression.push('.'),
            other => expression.push_str(&regex::escape(other.encode_utf8(&mut buffer))),
        }
    }
    expression.push('$');
    RegexBuilder::new(&expression)
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .size_limit(WILDCARD_SIZE)
        .dfa_size_limit(WILDCARD_DFA_SIZE)
        .build()
        .map_err(|_| format!("the pattern {pattern:?} is too complex"))
}

fn holds(condition: &RuleCondition, test: Option<&TextMatcher>, mail: &Mail) -> bool {
    let kilobytes = mail.size / 1024;
    match condition {
        RuleCondition::LargerThan { kilobytes: limit } => kilobytes > *limit,
        RuleCondition::SmallerThan { kilobytes: limit } => kilobytes < *limit,
        RuleCondition::HasAttachment => mail.has_attachments,
        RuleCondition::From(_) => test.is_some_and(|test| test.passes(&addresses(&[&mail.from]))),
        RuleCondition::Recipient(_) => {
            test.is_some_and(|test| test.passes(&addresses(&[&mail.to, &mail.cc])))
        }
        RuleCondition::Subject(_) => {
            test.is_some_and(|test| test.passes(&mail.subject.iter().cloned().collect::<Vec<_>>()))
        }
        RuleCondition::Header(header) => test.is_some_and(|test| {
            let values = mail
                .raw
                .as_deref()
                .map_or_default(|raw| header_values(raw, &header.name));
            test.passes(&values)
        }),
    }
}

/// The texts of address fields: each field as a whole and each address in it.
fn addresses(fields: &[&Option<String>]) -> Vec<String> {
    let mut texts = Vec::new();
    for field in fields.iter().copied().flatten() {
        texts.push(field.clone());
        texts.extend(
            field
                .split(|character: char| {
                    character.is_whitespace() || "<>,;\"()[]".contains(character)
                })
                .filter(|token| token.contains('@'))
                .map(str::to_owned),
        );
    }
    texts
}

/// The values of every header field named `name` (lowercase, unfolded, decoded where the
/// parser knows how).
fn header_values(raw: &[u8], name: &str) -> Vec<String> {
    let Some(message) = hermod_mime::mail_parser::MessageParser::new().parse_headers(raw) else {
        return Vec::new();
    };
    message
        .headers()
        .all(name)
        .map(|header| {
            let text = header.value().as_text().map_or_else(
                || String::from_utf8_lossy(header.raw_value()).into_owned(),
                str::to_owned,
            );
            text.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_protocol::{HeaderCondition, TextCondition};

    fn text(test: TextTest, value: &str) -> TextCondition {
        TextCondition {
            test,
            value: value.to_owned(),
        }
    }

    fn rule(mode: RuleMatch, conditions: Vec<RuleCondition>) -> CompiledRule {
        CompiledRule::new(MailRule {
            name: "test".to_owned(),
            mode,
            conditions,
            ..MailRule::default()
        })
        .unwrap()
    }

    fn mail() -> Mail {
        Mail {
            from: Some("ann example <ann@example.org>".to_owned()),
            to: Some("me <me@example.org>, team@lists.example.org".to_owned()),
            cc: Some("boss@example.com".to_owned()),
            subject: Some("[rust] weekly digest".to_owned()),
            size: 20 * 1024,
            has_attachments: true,
            raw: Some(
                b"List-Id: Rust users\r\n <rust.lists.example.org>\r\nX-Spam: yes\r\n\
                  Subject: [rust] weekly digest\r\n\r\nbody\r\n"
                    .to_vec(),
            ),
        }
    }

    fn one(condition: RuleCondition) -> bool {
        rule(RuleMatch::All, vec![condition]).matches(&mail())
    }

    #[test]
    fn text_tests_compare_without_case_and_per_address() {
        assert!(one(RuleCondition::From(text(
            TextTest::Contains,
            "EXAMPLE.org"
        ))));
        assert!(one(RuleCondition::From(text(
            TextTest::Equals,
            "Ann@Example.org"
        ))));
        assert!(!one(RuleCondition::From(text(
            TextTest::Equals,
            "example.org"
        ))));
        assert!(one(RuleCondition::From(text(TextTest::StartsWith, "ann@"))));
        assert!(one(RuleCondition::From(text(
            TextTest::Wildcard,
            "*@example.???"
        ))));
        assert!(!one(RuleCondition::From(text(
            TextTest::Wildcard,
            "*@example.com"
        ))));
        assert!(one(RuleCondition::From(text(
            TextTest::NotContains,
            "spam"
        ))));
        assert!(!one(RuleCondition::From(text(
            TextTest::NotContains,
            "ann"
        ))));
    }

    #[test]
    fn recipients_are_to_and_cc() {
        assert!(one(RuleCondition::Recipient(text(
            TextTest::Equals,
            "boss@example.com"
        ))));
        assert!(one(RuleCondition::Recipient(text(
            TextTest::Equals,
            "team@lists.example.org"
        ))));
        assert!(!one(RuleCondition::Recipient(text(
            TextTest::Contains,
            "ann@"
        ))));
    }

    #[test]
    fn subject_size_and_attachments() {
        assert!(one(RuleCondition::Subject(text(
            TextTest::StartsWith,
            "[RUST]"
        ))));
        assert!(!one(RuleCondition::Subject(text(
            TextTest::Equals,
            "[rust]"
        ))));
        assert!(one(RuleCondition::LargerThan { kilobytes: 19 }));
        assert!(!one(RuleCondition::LargerThan { kilobytes: 20 }));
        assert!(one(RuleCondition::SmallerThan { kilobytes: 21 }));
        assert!(!one(RuleCondition::SmallerThan { kilobytes: 20 }));
        assert!(one(RuleCondition::HasAttachment));
    }

    #[test]
    fn named_headers_are_unfolded_and_missing_ones_contain_nothing() {
        let header = |name: &str, test, value: &str| {
            RuleCondition::Header(HeaderCondition {
                name: name.to_owned(),
                test,
                value: value.to_owned(),
            })
        };
        assert!(one(header(
            "list-id",
            TextTest::Contains,
            "users <rust.lists"
        )));
        assert!(one(header("X-Spam", TextTest::Equals, "YES")));
        assert!(!one(header("X-Missing", TextTest::Contains, "")));
        assert!(one(header("X-Missing", TextTest::NotContains, "x")));
        let without_raw = Mail {
            raw: None,
            ..mail()
        };
        let rule = rule(
            RuleMatch::All,
            vec![header("X-Spam", TextTest::Equals, "yes")],
        );
        assert!(rule.needs_headers());
        assert!(!rule.matches(&without_raw));
    }

    #[test]
    fn all_needs_every_condition_and_any_one() {
        let conditions = vec![
            RuleCondition::Subject(text(TextTest::Contains, "digest")),
            RuleCondition::From(text(TextTest::Contains, "nobody")),
        ];
        assert!(!rule(RuleMatch::All, conditions.clone()).matches(&mail()));
        assert!(rule(RuleMatch::Any, conditions).matches(&mail()));
    }

    #[test]
    fn wildcards_are_literal_apart_from_star_and_question_mark() {
        let pattern = wildcard("a.c*(x)").unwrap();
        assert!(pattern.is_match("A.Cdef(X)"));
        assert!(!pattern.is_match("abcdef(x)"));
        assert!(wildcard("?").unwrap().is_match("ü"));
        // Many stars stay linear: no backtracking blow-up.
        let stars = wildcard(&"*a".repeat(40)).unwrap();
        assert!(!stars.is_match(&"a".repeat(30)));
    }
}
