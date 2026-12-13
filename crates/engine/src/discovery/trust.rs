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

/// Whether `name` is an IP address (an IPv6 one possibly in brackets), which has no domain.
fn is_ip(name: &str) -> bool {
    let name = name.trim_start_matches('[').trim_end_matches(']');
    name.parse::<std::net::IpAddr>().is_ok()
}

/// The registrable domain of `name` if its public suffix is on the list: a name under an
/// unknown suffix (the list's `*` rule gives every last label one, `1.10` for `192.168.1.10`)
/// has no registrable domain to share with another.
fn listed_registrable(name: &str) -> Option<String> {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    psl::suffix(name.as_bytes())
        .filter(psl::Suffix::is_known)
        .and_then(|_| psl::domain_str(&name))
        .map(str::to_owned)
}

/// Whether `host` lies within `domain`: the same name, a name below it, or a name of the same
/// registrable domain (of a listed public suffix). A public suffix (`co.uk`) contains nothing,
/// and an IP address is within nothing.
pub(crate) fn within(host: &str, domain: &str) -> bool {
    if is_ip(host) || is_ip(domain) {
        return false;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    if registrable(&domain).is_none() {
        return false;
    }
    host == domain
        || host
            .strip_suffix(domain.as_str())
            .is_some_and(|below| below.ends_with('.'))
        || listed_registrable(&host)
            .is_some_and(|other| listed_registrable(&domain).is_some_and(|own| other == own))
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

    #[test]
    fn an_ip_address_is_within_nothing() {
        assert!(!within("192.168.1.10", "192.168.1.20"));
        assert!(!within("192.168.1.10", "192.168.1.10"));
        assert!(!within("10.0.0.1", "example.com"));
        assert!(!within("example.com", "10.0.0.1"));
        assert!(!within("[::1]", "[::1]"));
        assert!(!within("::2", "::1"));
        assert_eq!(
            foreign_hosts(["192.168.1.10"], &trusted(&["1.10"])),
            ["192.168.1.10"]
        );
    }

    #[test]
    fn a_name_under_an_unknown_suffix_trusts_only_itself_and_what_is_below() {
        assert!(within("a.example.invalid", "example.invalid"));
        assert!(within("example.invalid", "example.invalid"));
        // Not a sibling: the list does not know the suffix, so nothing says who owns it.
        assert!(!within("a.example.invalid", "b.example.invalid"));
        assert!(!within("host.zzzz", "other.zzzz"));
    }

    #[test]
    fn users_of_a_shared_suffix_do_not_trust_each_other() {
        assert!(!within("bar.github.io", "foo.github.io"));
        assert!(within("api.foo.github.io", "foo.github.io"));
    }

    #[test]
    fn mail_servers_under_an_unknown_suffix_or_by_address_need_confirmation() {
        // What mail discovery asks: the servers found for an address of `mail.example.invalid`.
        let domains = trusted(&["mail.example.invalid"]);
        // Below the address's own domain: fine, whatever the suffix.
        assert_eq!(
            foreign_hosts(["imap.mail.example.invalid"], &domains),
            Vec::<String>::new()
        );
        // A sibling name proves nothing when the suffix is not on the list (the wildcard rule
        // would make every `.invalid` name one registrable domain).
        assert_eq!(
            foreign_hosts(["imap.other.invalid"], &domains),
            ["imap.other.invalid"]
        );
        assert_eq!(
            foreign_hosts(["imap.example.invalid"], &domains),
            ["imap.example.invalid"]
        );
        // A server named by its address is never inside a domain.
        assert_eq!(
            foreign_hosts(["10.0.0.5"], &trusted(&["0.5"])),
            ["10.0.0.5"]
        );
        // A listed suffix still lets siblings of the provider through.
        assert_eq!(
            foreign_hosts(["imap.example.com"], &trusted(&["smtp.example.com"])),
            Vec::<String>::new()
        );
    }
}
