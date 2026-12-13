//! Plain connections without TLS, to this computer only: what the explicit account setting
//! `security = "insecure-plain-loopback"` allows, for servers in local test containers
//! (`scripts/dev-servers.sh`). There is no other way to turn TLS off.
//!
//! A host qualifies only if every address it resolves to is a loopback address (`127.0.0.0/8`
//! or `::1`; IPv4-mapped and unspecified addresses do not count). The connection then goes to
//! exactly the addresses that were checked, so a name that resolves elsewhere, now or a moment
//! later, never receives a password in the clear.

use std::net::{IpAddr, SocketAddr};

/// Why a plain connection was refused.
#[derive(Debug, thiserror::Error)]
pub enum LoopbackError {
    #[error(
        "{host} is not this computer ({found}); connections without TLS may only go to \
         loopback addresses"
    )]
    NotLoopback { host: String, found: String },
    #[error("{host} cannot be resolved: {source}")]
    Resolve {
        host: String,
        source: std::io::Error,
    },
}

/// Whether `ip` is a loopback address: `127.0.0.0/8` or `::1`. `::ffff:127.0.0.1`, `0.0.0.0`
/// and `::` are not, even where an operating system would route them to this computer.
pub fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_loopback(),
    }
}

/// `addresses` (what `host` resolved to) if there is at least one and all are loopback
/// addresses.
pub fn loopback_only(
    host: &str,
    addresses: Vec<SocketAddr>,
) -> Result<Vec<SocketAddr>, LoopbackError> {
    if !addresses.is_empty() && addresses.iter().all(|address| is_loopback(address.ip())) {
        return Ok(addresses);
    }
    let found = if addresses.is_empty() {
        "no address".to_owned()
    } else {
        addresses
            .iter()
            .map(|address| address.ip().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(LoopbackError::NotLoopback {
        host: host.to_owned(),
        found,
    })
}

/// Resolves `host:port`; succeeds only with loopback addresses (see [`loopback_only`]).
/// Connect to the returned addresses, never to `host` again.
pub async fn resolve_loopback(host: &str, port: u16) -> Result<Vec<SocketAddr>, LoopbackError> {
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|source| LoopbackError::Resolve {
            host: host.to_owned(),
            source,
        })?;
    loopback_only(host, addresses.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(ip: &str) -> SocketAddr {
        SocketAddr::new(ip.parse().unwrap(), 143)
    }

    #[test]
    fn loopback_addresses_pass() {
        for ip in ["127.0.0.1", "127.8.9.10", "::1", "0:0:0:0:0:0:0:1"] {
            assert!(loopback_only("host", vec![address(ip)]).is_ok(), "{ip}");
        }
        let both = vec![address("::1"), address("127.0.0.1")];
        assert_eq!(loopback_only("localhost", both.clone()).unwrap(), both);
    }

    #[test]
    fn other_addresses_are_refused() {
        for ip in [
            "0.0.0.0",
            "::",
            "::ffff:127.0.0.1",
            "::127.0.0.1",
            "fe80::1",
            "10.0.0.1",
            "192.0.2.1",
            "2001:db8::1",
        ] {
            let error = loopback_only("host", vec![address(ip)]).unwrap_err();
            assert!(
                error.to_string().contains("not this computer"),
                "{ip}: {error}"
            );
        }
    }

    /// A name that resolves to this computer and somewhere else, or to nothing.
    #[test]
    fn names_resolving_elsewhere_are_refused() {
        let mixed = vec![address("127.0.0.1"), address("203.0.113.5")];
        let error = loopback_only("rebind.example", mixed).unwrap_err();
        assert!(error.to_string().contains("203.0.113.5"), "{error}");
        assert!(loopback_only("empty.example", Vec::new()).is_err());
    }

    #[tokio::test]
    async fn resolving_checks_the_real_addresses() {
        assert!(resolve_loopback("localhost", 1).await.is_ok());
        assert!(resolve_loopback("127.0.0.1", 1).await.is_ok());
        assert!(resolve_loopback("::1", 1).await.is_ok());
        for host in ["0.0.0.0", "::ffff:127.0.0.1", "192.0.2.1", "2001:db8::1"] {
            assert!(
                matches!(
                    resolve_loopback(host, 1).await,
                    Err(LoopbackError::NotLoopback { .. })
                ),
                "{host}"
            );
        }
        // Brackets are URL syntax, not a host: macOS and Linux do not resolve "[::1]" (Windows
        // reads it as ::1, which is loopback all the same). A name that does not resolve is
        // refused.
        #[cfg(not(windows))]
        assert!(resolve_loopback("[::1]", 1).await.is_err());
        assert!(resolve_loopback("no-such-host.invalid", 1).await.is_err());
    }
}
