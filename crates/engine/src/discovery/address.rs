//! The address a search starts from: its local part and its domain (IDNA, lower case).

/// A mail address split for discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MailAddress {
    pub local: String,
    /// The domain in ASCII (punycode), lower case, without a trailing dot.
    pub domain: String,
}

impl MailAddress {
    /// Splits `text` at its last `@`; None unless it has a non-empty local part and a domain
    /// with at least two labels that are valid host name labels.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (local, domain) = text.rsplit_once('@')?;
        if local.is_empty()
            || local.len() > 64
            || local
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return None;
        }
        let domain = host_name(domain.trim_end_matches('.'))?;
        domain.contains('.').then(|| Self {
            local: local.to_owned(),
            domain,
        })
    }

    /// `local@domain`.
    pub(crate) fn address(&self) -> String {
        format!("{}@{}", self.local, self.domain)
    }
}

/// `name` as an ASCII host name (IDNA), lower case, if it is one: labels of letters, digits
/// and hyphens, none empty or longer than 63, at most 253 in all. IP addresses are not host
/// names here.
pub(crate) fn host_name(name: &str) -> Option<String> {
    let ascii = idna::domain_to_ascii(name).ok()?;
    let valid = !ascii.is_empty()
        && ascii.len() <= 253
        && ascii.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
        && ascii.parse::<std::net::Ipv4Addr>().is_err()
        // The top-level label of a host name is never all digits.
        && !ascii
            .rsplit('.')
            .next()
            .is_some_and(|top| top.chars().all(|character| character.is_ascii_digit()));
    valid.then_some(ascii)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_split_at_the_last_at_and_domains_become_ascii() {
        let address = MailAddress::parse("  Ada.L@Example.COM. ").unwrap();
        assert_eq!(address.local, "Ada.L");
        assert_eq!(address.domain, "example.com");
        assert_eq!(address.address(), "Ada.L@example.com");
        let international = MailAddress::parse("jörg@bücher.example").unwrap();
        assert_eq!(international.domain, "xn--bcher-kva.example");
        assert_eq!(
            MailAddress::parse("\"a@b\"@example.org").unwrap().domain,
            "example.org"
        );
    }

    #[test]
    fn malformed_addresses_are_refused() {
        for text in [
            "",
            "ada",
            "@example.com",
            "ada@",
            "ada@localhost",
            "ada@192.168.1.1",
            "ada@[127.0.0.1]",
            "ada@exa mple.com",
            "ada@-example.com",
            "a da@example.com",
            "ada@example..com",
        ] {
            assert_eq!(MailAddress::parse(text), None, "{text}");
        }
    }

    #[test]
    fn host_names_are_checked() {
        assert_eq!(
            host_name("IMAP.Example.org").as_deref(),
            Some("imap.example.org")
        );
        assert_eq!(host_name("10.0.0.1"), None);
        assert_eq!(host_name("evil.example/path"), None);
        assert_eq!(host_name("host_name.example"), None);
        assert_eq!(host_name(&"a".repeat(64)), None);
    }
}
