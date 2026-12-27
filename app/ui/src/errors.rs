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
    /// A change to a contact or event the server did not take; gone once the user chose a
    /// version ([`crate::toasts::conflict_notice`]).
    Conflict,
    Other,
}

/// A readable error: its kind and the sentence to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Readable {
    pub kind: ErrorKind,
    pub text: String,
}

/// A server name that could not be looked up: offline, or a mistyped address. Windows'
/// messages are translated, so its error numbers count too.
const LOOKUP_HINTS: [&str; 8] = [
    "failed to lookup address",
    "dns error",
    "nodename nor servname provided",
    "name or service not known",
    "temporary failure in name resolution",
    "no address associated with hostname",
    "no such host is known",
    "os error 11001",
];

const OFFLINE_HINTS: [&str; 11] = [
    "connection refused",
    "timed out",
    "timeout",
    "network is unreachable",
    "connection reset",
    "broken pipe",
    "no route to host",
    "actively refused",
    "os error 10061",
    "did not properly respond",
    "os error 10060",
];

const PASSWORD_HINTS: [&str; 4] = [
    "authenticationfailed",
    "authentication failed",
    "invalid credentials",
    "login failed",
];

/// The reason a search failed, for the line under the search box.
pub(crate) fn search_message(raw: &str) -> String {
    let raw = raw.trim();
    let reason = raw.strip_prefix("invalid search: ").unwrap_or(raw);
    let mut chars = reason.chars();
    chars.next().map_or_else(String::new, |first| {
        let text = first.to_uppercase().chain(chars).collect::<String>();
        if text.ends_with('.') {
            text
        } else {
            format!("{text}.")
        }
    })
}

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
    if let Some(unreachable) = unreachable_server(&lower) {
        return unreachable;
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
    if technical(raw) {
        return Readable {
            kind: ErrorKind::Other,
            text: TECHNICAL_TEXT.to_owned(),
        };
    }
    Readable {
        kind: ErrorKind::Other,
        text: sentence(raw),
    }
}

/// The text for a server that cannot be reached, if the lower-case message says so.
fn unreachable_server(lower: &str) -> Option<Readable> {
    let says = |hints: &[&str]| hints.iter().any(|hint| lower.contains(hint));
    let text = if says(&LOOKUP_HINTS) {
        "The server's name wasn't found. Check your internet connection and the server address."
    } else if says(&OFFLINE_HINTS) {
        "The server can't be reached right now. Your changes are kept and sent when it is back."
    } else {
        return None;
    };
    Some(Readable {
        kind: ErrorKind::Offline,
        text: text.to_owned(),
    })
}

/// Shown for errors whose text is about Hermod's insides (the full text goes to the log).
const TECHNICAL_TEXT: &str = "Something went wrong inside Hermod, so that did not work. Try again.";

/// Words of errors from the store, the file system or the IPC layer: not for people.
const TECHNICAL_HINTS: [&str; 10] = [
    "sqlite",
    "sql ",
    "no such table",
    "constraint failed",
    "database",
    "os error",
    "io error",
    "invalid type:",
    "missing field",
    "panicked",
];

/// Whether the error names internals: a store or file-system failure, or a path.
fn technical(raw: &str) -> bool {
    let lower = raw.to_lowercase();
    TECHNICAL_HINTS.iter().any(|hint| lower.contains(hint)) || raw.split_whitespace().any(is_path)
}

/// `/Users/me/Library/…`, `~/x/y` or `C:\Users\…`.
fn is_path(word: &str) -> bool {
    let word = word.trim_matches(|c: char| "\"'`(),:;".contains(c));
    let rooted = word.starts_with('/')
        || word.starts_with("~/")
        || word.get(1..3).is_some_and(|drive| drive == ":\\");
    rooted && word.get(1..).is_some_and(|rest| rest.contains(['/', '\\']))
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
    fn search_errors_read_as_a_sentence_without_their_prefix() {
        assert_eq!(
            search_message("invalid search: the search is too long (600 characters; at most 500)"),
            "The search is too long (600 characters; at most 500)."
        );
        assert_eq!(search_message(""), "");
    }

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
    fn a_name_that_cannot_be_looked_up_names_both_causes() {
        for raw in [
            "IMAP: io error: No such host is known. (os error 11001)",
            "io error: Der angegebene Host ist unbekannt. (os error 11001)",
            "failed to lookup address information: nodename nor servname provided, or not known",
            "failed to lookup address information: Name or service not known",
            "failed to lookup address information: Temporary failure in name resolution",
        ] {
            let shown = readable(raw);
            assert_eq!(shown.kind, ErrorKind::Offline, "{raw}");
            assert!(shown.text.contains("internet connection"), "{raw}");
            assert!(shown.text.contains("server address"), "{raw}");
        }
    }

    #[test]
    fn an_unreachable_server_reads_the_same_on_every_system() {
        for raw in [
            "io error: No route to host (os error 65)",
            "io error: No connection could be made because the target machine actively refused \
             it. (os error 10061)",
            "io error: A connection attempt failed because the connected party did not properly \
             respond after a period of time, or established connection failed because connected \
             host has failed to respond. (os error 10060)",
        ] {
            let shown = readable(raw);
            assert_eq!(shown.kind, ErrorKind::Offline, "{raw}");
            assert!(
                shown.text.starts_with("The server can't be reached"),
                "{raw}"
            );
        }
    }

    #[test]
    fn internals_never_reach_the_text() {
        for raw in [
            "store: sqlite error: UNIQUE constraint failed: messages.id",
            "could not open /Users/me/Library/Application Support/org.fuchss.hermod/index.sqlite",
            "failed to write C:\\Users\\me\\AppData\\blob: denied",
            "invalid args `ids` for command `undo_action`: invalid type: string, expected i64",
        ] {
            let shown = readable(raw);
            assert_eq!(shown.kind, ErrorKind::Other, "{raw}");
            assert_eq!(shown.text, TECHNICAL_TEXT, "{raw}");
        }
        // Readable engine errors keep their words, and slashes in them are not paths.
        assert_eq!(
            readable("the mail of work/home could not be read").text,
            "The mail of work/home could not be read."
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
