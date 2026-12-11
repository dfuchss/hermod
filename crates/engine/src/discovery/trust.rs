//! Which found hosts lie outside the domains the user already trusts with mail: the address's
//! own domain and, for the provider database's entry of that domain, the provider's. Nothing
//! learnt from DNS (MX, SRV) widens them: without DNSSEC it can be forged. A host outside them
//! is shown to the user before anything is saved, so a hijacked autoconfig file or forged DNS
//! answer cannot quietly send the password elsewhere.

/// The registrable domain of `name` (its public suffix plus one label), from the public
/// suffix list; None for a public suffix itself.
pub(crate) fn registrable(name: &str) -> Option<String> {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    psl::domain_str(&name).map(str::to_owned)
}

/// Whether `host` lies within `domain`: the same name, a name below it, or a name of the same
/// registrable domain. A public suffix (`co.uk`) contains nothing.
pub(crate) fn within(host: &str, domain: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    let Some(own) = registrable(&domain) else {
        return false;
    };
    host == domain
        || host
            .strip_suffix(domain.as_str())
            .is_some_and(|below| below.ends_with('.'))
        || registrable(&host).is_some_and(|other| other == own)
}

/// The hosts outside every `trusted` domain, each once, in order.
pub(crate) fn foreign_hosts<'a>(
    hosts: impl IntoIterator<Item = &'a str>,
    trusted: &[String],
) -> Vec<String> {
    let mut foreign: Vec<String> = Vec::new();
    for host in hosts {
        let host = host.to_ascii_lowercase();
        if !trusted.iter().any(|domain| within(&host, domain)) && !foreign.contains(&host) {
            foreign.push(host);
        }
    }
    foreign
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trusted(domains: &[&str]) -> Vec<String> {
        domains.iter().map(|domain| (*domain).to_owned()).collect()
    }

    #[test]
    fn registrable_domains_follow_the_public_suffix_list() {
        assert_eq!(
            registrable("aspmx.l.google.com.").as_deref(),
            Some("google.com")
        );
        assert_eq!(
            registrable("example-com.mail.protection.outlook.com").as_deref(),
            Some("outlook.com")
        );
        assert_eq!(
            registrable("mx.example.co.uk").as_deref(),
            Some("example.co.uk")
        );
        assert_eq!(registrable("co.uk"), None);
        // The list is lower case: an upper-case name still finds its multi-level suffix.
        assert_eq!(
            registrable("MX.Example.CO.UK.").as_deref(),
            Some("example.co.uk")
        );
        assert_eq!(
            registrable("mail.xn--bcher-kva.xn--p1ai").as_deref(),
            Some("xn--bcher-kva.xn--p1ai")
        );
    }

    #[test]
    fn hosts_in_the_domain_or_its_registrable_domain_are_inside() {
        let domains = trusted(&["mail.example.com"]);
        assert_eq!(
            foreign_hosts(["imap.mail.example.com", "smtp.example.com"], &domains),
            Vec::<String>::new()
        );
        assert!(within("Example.com.", "example.com"));
    }

    #[test]
    fn hosts_elsewhere_are_foreign_once_each() {
        let domains = trusted(&["example.com"]);
        assert_eq!(
            foreign_hosts(
                [
                    "imap.attacker.example",
                    "smtp.attacker.example",
                    "imap.attacker.example"
                ],
                &domains
            ),
            ["imap.attacker.example", "smtp.attacker.example"]
        );
        // A look-alike suffix is not below the domain.
        assert_eq!(
            foreign_hosts(["mail.notexample.com"], &domains),
            ["mail.notexample.com"]
        );
    }

    #[test]
    fn the_mail_exchanger_and_provider_domains_count_as_trusted() {
        let domains = trusted(&["example.org", "google.com", "googlemail.com"]);
        assert_eq!(
            foreign_hosts(["imap.gmail.com"], &domains),
            ["imap.gmail.com"]
        );
        assert_eq!(
            foreign_hosts(["imap.googlemail.com", "smtp.google.com"], &domains),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_public_suffix_trusts_nothing() {
        let domains = trusted(&["co.uk", "github.io"]);
        assert_eq!(foreign_hosts(["evil.co.uk"], &domains), ["evil.co.uk"]);
        // Private suffixes count too: one user's pages are not another's.
        assert_eq!(
            foreign_hosts(["bob.github.io"], &trusted(&["alice.github.io"])),
            ["bob.github.io"]
        );
    }
}
