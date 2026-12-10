//! What the reader remembers about showing mail.

use serde::{Deserialize, Serialize};

/// The remembered choices to open a sender's mail as (sanitised) HTML instead of text; the
/// narrowest one that is set wins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlPreference {
    /// For the sender's address.
    pub sender: Option<bool>,
    /// For every address of the sender's domain.
    pub domain: Option<bool>,
    /// For all mail.
    pub all: Option<bool>,
}

impl HtmlPreference {
    /// Whether the message opens as HTML: text unless a choice says otherwise.
    pub fn show_html(self) -> bool {
        self.sender.or(self.domain).or(self.all).unwrap_or(false)
    }
}

/// Whom an HTML choice is for, relative to the sender of the open message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HtmlScope {
    Sender,
    Domain,
    All,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_narrowest_choice_wins() {
        let mut preference = HtmlPreference::default();
        assert!(!preference.show_html());
        preference.all = Some(true);
        assert!(preference.show_html());
        preference.domain = Some(false);
        assert!(!preference.show_html());
        preference.sender = Some(true);
        assert!(preference.show_html());
    }
}
