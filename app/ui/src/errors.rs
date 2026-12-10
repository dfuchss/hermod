//! Error texts for people: the engine's and the backend's messages are precise but technical
//! ("account work has no mailbox #12", "io error: connection refused"). This turns the known
//! ones into a sentence that says what happened and what to do, and sorts them by kind, so
//! the toasts can group repeats.

/// What kind of failure an error is; toasts of the same kind and text are merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ErrorKind {
    /// The server cannot be reached; changes wait and are tried again.
    Offline,
    /// The server refused the password.
    Password,
    /// The server's certificate is not trusted.
    Certificate,
    /// The undo window had closed.
    Undo,
    /// A mailbox an action needs is missing.
    Mailbox,
    Other,
}

/// A readable error: its kind and the sentence to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Readable {
    pub kind: ErrorKind,
    pub text: String,
}

const OFFLINE_HINTS: [&str; 8] = [
    "connection refused",
    "timed out",
    "timeout",
    "network is unreachable",
    "failed to lookup address",
    "dns error",
    "connection reset",
    "broken pipe",
];

const PASSWORD_HINTS: [&str; 4] = [
    "authenticationfailed",
    "authentication failed",
    "invalid credentials",
    "login failed",
];

/// The readable form of an error message.
pub(crate) fn readable(raw: &str) -> Readable {
    let raw = raw.trim();
    let lower = raw.to_lowercase();
    if lower.starts_with("too late to undo") {
        return Readable {
            kind: ErrorKind::Undo,
            text: "Too late to undo: the change is already on its way to the server.".to_owned(),
        };
    }
    if let Some((account, role)) = missing_role(raw) {
        return Readable {
            kind: ErrorKind::Mailbox,
            text: format!(
                "{account} has no {role} mailbox. Create one on the server, then try again."
            ),
        };
    }
    if lower.contains("has no mailbox #") {
        return Readable {
            kind: ErrorKind::Mailbox,
            text: "Messages can only be moved within their own account.".to_owned(),
        };
    }
    if OFFLINE_HINTS.iter().any(|hint| lower.contains(hint)) {
        return Readable {
            kind: ErrorKind::Offline,
            text: "The server can't be reached right now. Your changes are kept and sent when \
                   it is back."
                .to_owned(),
        };
    }
    if PASSWORD_HINTS.iter().any(|hint| lower.contains(hint)) {
        return Readable {
            kind: ErrorKind::Password,
            text: "The server refused the password. Enter it again to reconnect.".to_owned(),
        };
    }
    if lower.contains("certificate") {
        return Readable {
            kind: ErrorKind::Certificate,
            text: "The server's certificate isn't trusted, so Hermod did not connect.".to_owned(),
        };
    }
    Readable {
        kind: ErrorKind::Other,
        text: sentence(raw),
    }
}

/// `account work has no Archive mailbox` → (`work`, `Archive`).
fn missing_role(raw: &str) -> Option<(&str, &str)> {
    let rest = raw.strip_prefix("account ")?;
    let (account, rest) = rest.split_once(" has no ")?;
    let role = rest.strip_suffix(" mailbox")?;
    (!role.starts_with('#') && !role.contains(' ')).then_some((account, role))
}

/// Starts with a capital letter and ends with a full stop.
pub(crate) fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut sentence: String = first.to_uppercase().chain(chars).collect();
    if !sentence.ends_with(['.', '!', '?']) {
        sentence.push('.');
    }
    sentence
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_errors_become_sentences_with_a_kind() {
        let undo = readable("too late to undo: the change is already on its way to the server");
        assert_eq!(undo.kind, ErrorKind::Undo);
        let archive = readable("account work has no Archive mailbox");
        assert_eq!(archive.kind, ErrorKind::Mailbox);
        assert_eq!(
            archive.text,
            "work has no Archive mailbox. Create one on the server, then try again."
        );
        assert_eq!(
            readable("account work has no mailbox #12").kind,
            ErrorKind::Mailbox
        );
        assert_eq!(
            readable("IMAP: io error: Connection refused (os error 61)").kind,
            ErrorKind::Offline
        );
        assert_eq!(
            readable("login refused: [AUTHENTICATIONFAILED] Authentication failed.").kind,
            ErrorKind::Password
        );
        assert_eq!(
            readable("TLS: invalid peer certificate: UnknownIssuer").kind,
            ErrorKind::Certificate
        );
    }

    #[test]
    fn other_errors_are_capitalised_and_end_with_a_full_stop() {
        let other = readable("the sync task of account work stopped");
        assert_eq!(other.kind, ErrorKind::Other);
        assert_eq!(other.text, "The sync task of account work stopped.");
        assert_eq!(sentence("Done!"), "Done!");
        assert_eq!(sentence(""), "");
    }
}
