//! Server capabilities and the choices that follow from them.

/// How the sync detects changes in a mailbox, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeDetection {
    /// QRESYNC (RFC 7162): EXAMINE with the known state returns changed flags and vanished UIDs.
    QuickResync,
    /// CONDSTORE (RFC 7162): fetch flags `CHANGEDSINCE` the known modseq, diff UIDs for expunges.
    ConditionalStore,
    /// Plain IMAP: fetch all UIDs and flags and diff them against the store.
    UidAndFlagDiff,
}

/// How to log in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    /// `AUTHENTICATE PLAIN` (RFC 4616).
    Plain,
    /// The `LOGIN` command.
    Login,
}

/// The capability names a server announced, upper-cased (`IMAP4REV1`, `AUTH=PLAIN`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerCapabilities {
    names: Vec<String>,
}

impl ServerCapabilities {
    pub fn new<Name: AsRef<str>>(names: impl IntoIterator<Item = Name>) -> Self {
        Self {
            names: names
                .into_iter()
                .map(|name| name.as_ref().to_ascii_uppercase())
                .collect(),
        }
    }

    /// Whether the server announced `name` (case-insensitive).
    pub fn has(&self, name: &str) -> bool {
        self.names
            .iter()
            .any(|announced| announced.eq_ignore_ascii_case(name))
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The best change detection the server supports. QRESYNC needs ENABLE (RFC 5161) too.
    pub fn change_detection(&self) -> ChangeDetection {
        if self.has("QRESYNC") && self.has("ENABLE") {
            ChangeDetection::QuickResync
        } else if self.has("CONDSTORE") || self.has("QRESYNC") {
            ChangeDetection::ConditionalStore
        } else {
            ChangeDetection::UidAndFlagDiff
        }
    }

    /// AUTHENTICATE PLAIN if offered, else LOGIN; None if the server disabled LOGIN and
    /// offers no PLAIN (e.g. before STARTTLS).
    pub fn auth_method(&self) -> Option<AuthMethod> {
        if self.has("AUTH=PLAIN") {
            Some(AuthMethod::Plain)
        } else if self.has("LOGINDISABLED") {
            None
        } else {
            Some(AuthMethod::Login)
        }
    }

    pub fn supports_idle(&self) -> bool {
        self.has("IDLE")
    }

    /// `UID MOVE` (RFC 6851).
    pub fn supports_move(&self) -> bool {
        self.has("MOVE")
    }

    /// UIDPLUS (RFC 4315): `UID EXPUNGE`, and the new UIDs in APPENDUID and COPYUID.
    pub fn supports_uidplus(&self) -> bool {
        self.has("UIDPLUS")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qresync_with_enable_is_preferred() {
        let capabilities = ServerCapabilities::new(["IMAP4rev1", "condstore", "QRESYNC", "ENABLE"]);
        assert_eq!(
            capabilities.change_detection(),
            ChangeDetection::QuickResync
        );
    }

    #[test]
    fn qresync_without_enable_falls_back_to_condstore() {
        // QRESYNC implies CONDSTORE (RFC 7162, 3.2.3).
        let capabilities = ServerCapabilities::new(["IMAP4rev1", "QRESYNC"]);
        assert_eq!(
            capabilities.change_detection(),
            ChangeDetection::ConditionalStore
        );
    }

    #[test]
    fn condstore_only() {
        let capabilities = ServerCapabilities::new(["IMAP4rev1", "CONDSTORE", "ENABLE"]);
        assert_eq!(
            capabilities.change_detection(),
            ChangeDetection::ConditionalStore
        );
    }

    #[test]
    fn plain_server_uses_uid_and_flag_diff() {
        let capabilities = ServerCapabilities::new(["IMAP4rev1", "IDLE"]);
        assert_eq!(
            capabilities.change_detection(),
            ChangeDetection::UidAndFlagDiff
        );
        assert!(capabilities.supports_idle());
    }

    #[test]
    fn auth_prefers_plain_then_login() {
        let plain = ServerCapabilities::new(["IMAP4rev1", "auth=plain", "LOGINDISABLED"]);
        assert_eq!(plain.auth_method(), Some(AuthMethod::Plain));
        let login = ServerCapabilities::new(["IMAP4rev1", "AUTH=XOAUTH2"]);
        assert_eq!(login.auth_method(), Some(AuthMethod::Login));
        let none = ServerCapabilities::new(["IMAP4rev1", "STARTTLS", "LOGINDISABLED"]);
        assert_eq!(none.auth_method(), None);
    }
}
