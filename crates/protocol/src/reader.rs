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

/// The remote images of a message's HTML: blocked unless the user loads them once or put the
/// sender on the list. The backend fetches them (never the page), with its own checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteImages {
    /// Distinct remote images the HTML shows (tracking pixels left out), at most
    /// `hermod_mime::MAX_REMOTE_IMAGES`.
    pub count: u32,
    /// Of those, how many are in the HTML now (loaded and passed the checks).
    pub shown: u32,
    pub state: RemoteImageState,
}

/// Why the remote images of a message are (not) shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteImageState {
    /// The HTML has none.
    #[default]
    None,
    /// Blocked: the reader offers to load them.
    Blocked,
    /// The sender (or its domain) is on the list: the reader asks to load them
    /// ([`RemoteImageLoad::Listed`]), which checks that the sender is genuine first.
    Listed,
    /// The sender is on the list, but its domain could not be verified (no passing, aligned
    /// DKIM signature): a forged sender must not make Hermod load anything.
    Unverified,
    /// The sender is on the list, but encrypted mail never loads remote images on its own
    /// (that would tell the sender it was decrypted).
    Encrypted,
    /// Decrypted mail never loads remote images, not even on request: they could carry the
    /// plaintext out (EFAIL) and tell the sender it was decrypted.
    Decrypted,
    /// Loaded; [`RemoteImages::shown`] says how many passed.
    Loaded,
}

/// How the reader asks for the remote images of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteImageLoad {
    /// The user asked for this message only.
    Once,
    /// The sender is on the list: load them if the sender is verified.
    Listed,
}

/// Whom a remote-image rule is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteImageScope {
    /// One address.
    Sender,
    /// Every address of a domain.
    Domain,
}

/// A sender whose mail loads remote images on its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteImageRule {
    pub scope: RemoteImageScope,
    /// The address or the domain, lowercase.
    pub value: String,
}

/// How remote images are fetched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteImageSettings {
    /// Also over plain `http` (default: `https` only).
    pub allow_http: bool,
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
