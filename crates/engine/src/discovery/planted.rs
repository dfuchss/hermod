//! Planted DNS answers for tests (feature `test-dns`): names and ports point at test servers
//! on this machine, SRV and MX records are made up, and nothing else resolves, so a search
//! never reaches the internet. A discoverer with them also connects to loopback addresses;
//! it never reaches the app or the CLI (scripts/check.sh).

use super::srv::SrvRecord;
use std::collections::HashMap;
use std::net::SocketAddr;

/// The answers a planted resolver gives.
#[derive(Debug, Default)]
pub struct PlantedDns {
    addresses: HashMap<(String, u16), Vec<SocketAddr>>,
    srv: HashMap<String, Vec<SrvRecord>>,
    mx: HashMap<String, Vec<(u16, String)>>,
}

fn key(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

impl PlantedDns {
    pub fn new() -> Self {
        Self::default()
    }

    /// `host` on `port` is reached at `address` (e.g. a test server's `127.0.0.1:54321`).
    #[must_use]
    pub fn endpoint(mut self, host: &str, port: u16, address: SocketAddr) -> Self {
        self.addresses
            .entry((key(host), port))
            .or_default()
            .push(address);
        self
    }

    /// An SRV record of `name` (`_imaps._tcp.example.com`) with priority, weight and port;
    /// the target "." says "not offered".
    #[must_use]
    pub fn srv(mut self, name: &str, [priority, weight, port]: [u16; 3], target: &str) -> Self {
        self.srv.entry(key(name)).or_default().push(SrvRecord {
            priority,
            weight,
            port,
            target: target.to_owned(),
        });
        self
    }

    /// A mail exchanger of `domain`.
    #[must_use]
    pub fn mx(mut self, domain: &str, preference: u16, exchange: &str) -> Self {
        self.mx
            .entry(key(domain))
            .or_default()
            .push((preference, exchange.to_owned()));
        self
    }

    pub(crate) fn addresses(&self, host: &str, port: u16) -> Vec<SocketAddr> {
        self.addresses
            .get(&(key(host), port))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn srv_records(&self, name: &str) -> Vec<SrvRecord> {
        self.srv.get(&key(name)).cloned().unwrap_or_default()
    }

    pub(crate) fn mx_records(&self, domain: &str) -> Vec<(u16, String)> {
        self.mx.get(&key(domain)).cloned().unwrap_or_default()
    }
}
