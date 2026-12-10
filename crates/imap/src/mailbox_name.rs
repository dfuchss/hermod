//! Mailbox names in IMAP modified UTF-7 (RFC 3501 section 5.1.3).

/// The display form of a mailbox name as the server sent it, e.g. `Entw&APw-rfe` becomes
/// `Entwürfe`. Decoding is lenient (servers send sloppy names); a name that still does not
/// decode, or one already sent as UTF-8, is shown as it is.
pub fn display_mailbox_name(name: &str) -> String {
    encodify::utf7::IMAP
        .lenient()
        .decode(name)
        .unwrap_or_else(|_| name.to_owned())
}

/// A mailbox name typed by the user (one level, or a full path with the server's delimiter
/// already in it) in modified UTF-7, as the server expects it, e.g. `Entwürfe` becomes
/// `Entw&APw-rfe` and `Tom & Jerry` becomes `Tom &- Jerry`.
pub fn encode_mailbox_name(name: &str) -> String {
    encodify::utf7::IMAP.encode(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn decodes_rfc_3501_examples() {
        assert_eq!(display_mailbox_name("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(
            display_mailbox_name("~peter/mail/&U,BTFw-/&ZeVnLIqe-"),
            "~peter/mail/台北/日本語"
        );
        assert_eq!(display_mailbox_name("Tom &- Jerry"), "Tom & Jerry");
        assert_eq!(display_mailbox_name("INBOX"), "INBOX");
    }

    #[test]
    fn typed_names_are_encoded_for_the_server() {
        assert_eq!(encode_mailbox_name("Entwürfe"), "Entw&APw-rfe");
        assert_eq!(encode_mailbox_name("Tom & Jerry"), "Tom &- Jerry");
        assert_eq!(encode_mailbox_name("Projects/2026"), "Projects/2026");
        assert_eq!(display_mailbox_name(&encode_mailbox_name("台北")), "台北");
    }

    #[test]
    fn undecodable_names_are_shown_as_sent() {
        assert_eq!(display_mailbox_name("Entwürfe"), "Entwürfe");
        assert_eq!(display_mailbox_name("Broken&"), "Broken&");
    }

    proptest! {
        #[test]
        fn encoded_names_round_trip(name in "\\PC*") {
            let encoded = encodify::utf7::IMAP.encode(&name);
            prop_assert!(encoded.is_ascii());
            prop_assert_eq!(display_mailbox_name(&encoded), name.clone());
            prop_assert_eq!(encodify::utf7::IMAP.decode(&encoded).ok(), Some(name));
        }

        #[test]
        fn decoding_never_panics(name in "\\PC*") {
            let _ = display_mailbox_name(&name);
        }
    }
}
