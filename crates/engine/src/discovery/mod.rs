//! Finding the server settings of a mail address for the add-account dialog. Only the domain
//! is looked up (the domain's own autoconfig request names the address, as the format asks);
//! the first trustworthy answer wins:
//!
//! 1. the domain's autoconfig file over HTTPS (`autoconfig.<domain>` and its `.well-known`
//!    path), never plain HTTP;
//! 2. its DNS SRV records (RFC 6186, RFC 8314);
//! 3. Thunderbird's provider database at Mozilla, for the domain and else for the registrable
//!    domain of its mail exchanger (hosted domains of Google, Microsoft and others), unless
//!    the user turned that off: it tells Mozilla the domain;
//! 4. a guess: common host names and the domain's first mail exchangers that answer a TLS
//!    probe (a hosted domain's own names often carry only the hoster's certificate).
//!
//! Nothing here logs in or touches a password; the user sees and confirms what was found.
//! Plaintext servers are never offered, implicit TLS goes before STARTTLS, and hosts outside
//! the address's domain (and, for the database's entry of that domain, the provider's) are
//! listed for a warning (see `trust`). Everything is time limited ([`net::Limits`]).

mod address;
mod autoconfig;
mod net;
#[cfg(any(test, feature = "test-dns"))]
mod planted;
mod probe;
mod srv;
pub(crate) mod trust;

#[cfg(any(test, feature = "test-dns"))]
pub use planted::PlantedDns;

use crate::error::Error;
use address::{MailAddress, host_name};
use autoconfig::{ProviderConfig, ServerEntry, Socket};
use hermod_protocol::{
    Attempt, Discovery, DiscoveryStep, FoundDav, FoundServer, FoundSettings, MailProtocol,
    SettingsSource, SignIn, StepOutcome,
};
use net::{Dns, Failure, Fetched, Limits, Network};
use srv::{Offer, Service};
use url::Url;

/// Thunderbird's provider database (ISPDB); the domain is appended.
const PROVIDER_DATABASE: &str = "https://autoconfig.thunderbird.net/v1.1/";

/// Finds server settings; one per search or kept for many.
pub struct Discoverer {
    network: Network,
    provider_database: Url,
}

impl std::fmt::Debug for Discoverer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Discoverer")
    }
}

impl Discoverer {
    /// With the system's DNS resolver; connects to public addresses only.
    pub fn system() -> Result<Self, Error> {
        let limits = Limits::default();
        let dns = Dns::system(limits.request).map_err(Error::Discovery)?;
        Self::with(dns, false, limits)
    }

    /// With planted DNS answers only (tests): also connects to the test servers on this
    /// machine, nowhere else.
    #[cfg(any(test, feature = "test-dns"))]
    pub fn planted(dns: PlantedDns) -> Result<Self, Error> {
        Self::with(
            Dns::Planted(std::sync::Arc::new(dns)),
            true,
            Limits::default(),
        )
    }

    fn with(dns: Dns, allow_loopback: bool, limits: Limits) -> Result<Self, Error> {
        Ok(Self {
            network: Network::new(dns, allow_loopback, limits).map_err(Error::Discovery)?,
            provider_database: Url::parse(PROVIDER_DATABASE)
                .map_err(|error| Error::Discovery(error.to_string()))?,
        })
    }

    #[cfg(test)]
    fn with_limits(mut self, limits: Limits) -> Self {
        self.network.limits = limits;
        self
    }

    /// Searches settings for `address`; `provider_database` allows step 3. `progress` hears
    /// each step as it starts.
    pub async fn discover(
        &self,
        address: &str,
        provider_database: bool,
        progress: &(dyn Fn(&DiscoveryStep) + Send + Sync),
    ) -> Result<Discovery, Error> {
        let parsed = MailAddress::parse(address).ok_or_else(|| {
            Error::InvalidAddress(format!("{} is not a mail address", address.trim()))
        })?;
        let mut search = Search {
            discoverer: self,
            address: parsed,
            attempts: Vec::new(),
            current: None,
            exchangers: None,
            progress,
        };
        let deadline = tokio::time::Instant::now() + self.network.limits.lookup;
        let looked_up = Box::pin(search.look_up(provider_database));
        let found = match tokio::time::timeout_at(deadline, looked_up).await {
            Ok(Some(found)) => Some(found),
            Ok(None) => Box::pin(search.guess()).await,
            Err(_) => {
                search.finish(StepOutcome::Failed("timed out".to_owned()));
                Box::pin(search.guess()).await
            }
        };
        Ok(Discovery {
            address: address.trim().to_owned(),
            settings: found,
            attempts: search.attempts,
        })
    }
}

/// One search under way.
struct Search<'a> {
    discoverer: &'a Discoverer,
    address: MailAddress,
    attempts: Vec<Attempt>,
    /// The step running now.
    current: Option<DiscoveryStep>,
    /// The domain's mail exchangers, once looked up.
    exchangers: Option<Vec<String>>,
    progress: &'a (dyn Fn(&DiscoveryStep) + Send + Sync),
}

impl Search<'_> {
    fn start(&mut self, step: DiscoveryStep) {
        (self.progress)(&step);
        self.current = Some(step);
    }

    fn finish(&mut self, outcome: StepOutcome) {
        if let Some(step) = self.current.take() {
            self.attempts.push(Attempt { step, outcome });
        }
    }

    /// Finishes the current step with what `found` says.
    fn conclude(&mut self, found: Result<Option<FoundSettings>, String>) -> Option<FoundSettings> {
        match found {
            Ok(Some(settings)) => {
                self.finish(StepOutcome::Found);
                Some(settings)
            }
            Ok(None) => {
                self.finish(StepOutcome::NotFound);
                None
            }
            Err(reason) => {
                self.finish(StepOutcome::Failed(reason));
                None
            }
        }
    }

    /// Steps 1 to 3.
    async fn look_up(&mut self, provider_database: bool) -> Option<FoundSettings> {
        let domain = self.address.domain.clone();
        self.start(DiscoveryStep::Domain(domain.clone()));
        let found = self.domain_files().await;
        if let Some(settings) = self.conclude(found) {
            return Some(settings);
        }
        self.start(DiscoveryStep::Dns(domain.clone()));
        let found = self.srv_records().await;
        if let Some(settings) = self.conclude(found) {
            return Some(settings);
        }
        if !provider_database {
            return None;
        }
        self.start(DiscoveryStep::ProviderDatabase(domain.clone()));
        let found = self.provider_entry(&domain, true).await;
        if let Some(settings) = self.conclude(found) {
            return Some(settings);
        }
        // Only a host name: DNS allows any octet in a label, and `\/\/evil.example` would
        // make the database's address scheme-relative.
        let exchanger = self.mail_exchangers().await.into_iter().next()?;
        let provider = trust::registrable(&host_name(&exchanger)?)?;
        if trust::registrable(&domain).as_deref() == Some(provider.as_str()) {
            return None;
        }
        self.start(DiscoveryStep::ProviderDatabase(provider.clone()));
        // Found through DNS, which can be forged: the entry's domains are not the user's.
        let found = self.provider_entry(&provider, false).await;
        self.conclude(found)
    }

    /// Step 1: the domain's own autoconfig files, both at once; the first one wins.
    async fn domain_files(&mut self) -> Result<Option<FoundSettings>, String> {
        let domain = &self.address.domain;
        let mut subdomain =
            Url::parse(&format!("https://autoconfig.{domain}/mail/config-v1.1.xml"))
                .map_err(|error| error.to_string())?;
        subdomain
            .query_pairs_mut()
            .append_pair("emailaddress", &self.address.address());
        let well_known = Url::parse(&format!(
            "https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"
        ))
        .map_err(|error| error.to_string())?;
        let network = &self.discoverer.network;
        let (first, second) = tokio::join!(network.fetch(subdomain), network.fetch(well_known));
        let source = SettingsSource::Domain(domain.clone());
        let mut failure = None;
        for fetched in [first, second] {
            match read_config(fetched) {
                Ok(Some(config)) => {
                    if let Some(settings) = self.settings_of(&config, source.clone(), &[]) {
                        return Ok(Some(settings));
                    }
                }
                Ok(None) => {}
                Err(reason) => failure = failure.or(Some(reason)),
            }
        }
        failure.map_or(Ok(None), Err)
    }

    /// Step 3: the provider database's entry for `domain`; its own domains are trusted if
    /// `own` (the entry is the address's domain's, not one found through its MX).
    async fn provider_entry(
        &mut self,
        domain: &str,
        own: bool,
    ) -> Result<Option<FoundSettings>, String> {
        let database = &self.discoverer.provider_database;
        let url = host_name(domain)
            .and_then(|name| database.join(&name).ok())
            .filter(|url| url.origin() == database.origin())
            .ok_or_else(|| format!("{domain} is not a domain name"))?;
        let Some(config) = read_config(self.discoverer.network.fetch(url).await)? else {
            return Ok(None);
        };
        let trusted = if own {
            config.domains.clone()
        } else {
            Vec::new()
        };
        let source = SettingsSource::ProviderDatabase(domain.to_owned());
        Ok(self.settings_of(&config, source, &trusted))
    }

    /// Settings from an autoconfig file, if it names a usable incoming server (or says the
    /// provider takes `OAuth2` only); `trusted` are the provider's domains when the source is
    /// curated.
    fn settings_of(
        &self,
        config: &ProviderConfig,
        source: SettingsSource,
        trusted: &[String],
    ) -> Option<FoundSettings> {
        let (incoming, sign_in) = choose(&config.incoming, &self.address)?;
        let smtp = choose(&config.outgoing, &self.address).map(|(server, _)| server);
        let dav = config.dav.iter().find_map(|entry| {
            let url = autoconfig::substitute(&entry.url, &self.address)?;
            let parsed = Url::parse(&url).ok()?;
            (parsed.scheme() == "https" && host_name(parsed.host_str()?).is_some()).then(|| {
                FoundDav {
                    url,
                    username: entry
                        .username
                        .as_deref()
                        .and_then(|name| autoconfig::substitute(name, &self.address))
                        .unwrap_or_else(|| self.address.address()),
                }
            })
        });
        let mut settings = FoundSettings {
            source,
            provider: config.name.clone(),
            incoming: Some(incoming),
            smtp,
            sign_in,
            foreign_hosts: Vec::new(),
            dav,
        };
        settings.foreign_hosts = self.foreign_hosts(&settings, trusted);
        Some(settings)
    }

    /// Step 2: SRV records, all services at once.
    async fn srv_records(&mut self) -> Result<Option<FoundSettings>, String> {
        let domain = self.address.domain.clone();
        let dns = &self.discoverer.network.dns;
        let lookup = |service: Service| {
            let name = format!("{}.{domain}.", service.label);
            async move { (service, dns.srv(&name).await) }
        };
        let [imaps, imap, pop3s] = srv::INCOMING;
        let [submissions, submission] = srv::OUTGOING;
        let (imaps, imap, pop3s, submissions, submission) = tokio::join!(
            lookup(imaps),
            lookup(imap),
            lookup(pop3s),
            lookup(submissions),
            lookup(submission)
        );
        let incoming = [imaps, imap, pop3s];
        if let Some(reason) = incoming
            .iter()
            .all(|(_, answer)| answer.is_err())
            .then(|| incoming[0].1.clone().err())
            .flatten()
        {
            return Err(reason);
        }
        let Some(incoming) = first_offered(&incoming, &self.address) else {
            return Ok(None);
        };
        let smtp = first_offered(&[submissions, submission], &self.address);
        let sign_in = sign_in_at(&incoming.host);
        let mut settings = FoundSettings {
            source: SettingsSource::Dns,
            provider: None,
            incoming: Some(incoming),
            smtp,
            sign_in,
            foreign_hosts: Vec::new(),
            dav: None,
        };
        // RFC 6186: a target outside the domain is confirmed by the user (DNS can be forged).
        settings.foreign_hosts = self.foreign_hosts(&settings, &[]);
        Ok(Some(settings))
    }

    /// Step 4: probes of common host names and of the mail exchangers, after the others (and
    /// outside their time limit).
    async fn guess(&mut self) -> Option<FoundSettings> {
        let domain = self.address.domain.clone();
        self.start(DiscoveryStep::Guess(domain.clone()));
        let exchangers: Vec<String> = self
            .mail_exchangers()
            .await
            .iter()
            .filter_map(|exchanger| host_name(exchanger))
            .collect();
        let (incoming, smtp) = probe::guess(&self.discoverer.network, &domain, &exchangers).await;
        let username = self.address.address();
        let server = |answered: probe::Answered| FoundServer {
            protocol: answered.protocol,
            host: answered.host,
            port: answered.port,
            starttls: answered.starttls,
            username: username.clone(),
        };
        let found = incoming.map(|incoming| {
            let mut settings = FoundSettings {
                source: SettingsSource::Guess,
                provider: None,
                incoming: Some(server(incoming)),
                smtp: smtp.map(server),
                sign_in: SignIn::Password,
                foreign_hosts: Vec::new(),
                dav: None,
            };
            // A mail exchanger outside the domain is the user's to confirm (MX can be forged).
            settings.foreign_hosts = self.foreign_hosts(&settings, &[]);
            settings
        });
        self.conclude(Ok(found))
    }

    /// The domain's mail exchangers (none if that fails), looked up once per search.
    async fn mail_exchangers(&mut self) -> Vec<String> {
        if let Some(known) = &self.exchangers {
            return known.clone();
        }
        let found = self
            .discoverer
            .network
            .dns
            .mx(&self.address.domain)
            .await
            .unwrap_or_default();
        self.exchangers = Some(found.clone());
        found
    }

    /// The hosts of `settings` outside the address's domain and `trusted`. Nothing found
    /// through DNS (MX) is trusted: without DNSSEC it can be forged along with SRV records.
    fn foreign_hosts(&self, settings: &FoundSettings, trusted: &[String]) -> Vec<String> {
        let dav_host = settings
            .dav
            .as_ref()
            .and_then(|dav| Url::parse(&dav.url).ok()?.host_str().map(str::to_owned));
        let hosts: Vec<String> = [&settings.incoming, &settings.smtp]
            .into_iter()
            .flatten()
            .map(|server| server.host.clone())
            .chain(dav_host)
            .collect();
        let mut domains = vec![self.address.domain.clone()];
        domains.extend_from_slice(trusted);
        trust::foreign_hosts(hosts.iter().map(String::as_str), &domains)
    }
}

/// The sign-in an incoming server found without a provider's description takes: Google's
/// servers want an app password.
fn sign_in_at(host: &str) -> SignIn {
    if ["gmail.com", "googlemail.com"]
        .iter()
        .any(|google| trust::within(host, google))
    {
        SignIn::AppPassword
    } else {
        SignIn::Password
    }
}

/// The autoconfig file a fetch got: None if there is none, an error if it failed or is not
/// a usable file.
fn read_config(fetched: Result<Fetched, Failure>) -> Result<Option<ProviderConfig>, String> {
    match fetched {
        Ok(Fetched::Body(body)) => autoconfig::parse(&body)
            .map(Some)
            .map_err(|error| error.to_string()),
        Ok(Fetched::Missing) | Err(Failure::NoAddress(_)) => Ok(None),
        Err(failure) => Err(failure.to_string()),
    }
}

/// The best usable server of `entries` and how to sign in to it: no plaintext, a valid host
/// name, IMAP before POP3, TLS before STARTTLS; a server that takes a password before one that
/// only takes `OAuth2`.
fn choose(entries: &[ServerEntry], address: &MailAddress) -> Option<(FoundServer, SignIn)> {
    let rank = |entry: &ServerEntry| {
        (
            !entry.authentication.password,
            entry.protocol == MailProtocol::Pop3,
            entry.socket != Socket::Tls,
        )
    };
    let mut usable: Vec<&ServerEntry> = entries
        .iter()
        .filter(|entry| entry.socket != Socket::Plain)
        .filter(|entry| entry.authentication.password || entry.authentication.oauth2)
        .collect();
    usable.sort_by_key(|entry| rank(entry));
    usable.into_iter().find_map(|entry| {
        let host = host_name(&autoconfig::substitute(&entry.host, address)?)?;
        let username = entry
            .username
            .as_deref()
            .map_or_else(
                || Some(address.address()),
                |name| autoconfig::substitute(name, address),
            )
            .unwrap_or_default();
        let sign_in = match (entry.authentication.password, entry.authentication.oauth2) {
            (true, false) => SignIn::Password,
            (true, true) => SignIn::AppPassword,
            (false, _) => SignIn::OAuthOnly,
        };
        Some((
            FoundServer {
                protocol: entry.protocol,
                host,
                port: entry.port,
                starttls: entry.socket == Socket::StartTls,
                username,
            },
            sign_in,
        ))
    })
}

/// The first service (in the given order) whose SRV records name a server.
fn first_offered(
    answers: &[(Service, Result<Vec<srv::SrvRecord>, String>)],
    address: &MailAddress,
) -> Option<FoundServer> {
    answers.iter().find_map(|(service, records)| {
        let records = records.as_ref().ok()?;
        match srv::order(records, &mut srv::random_up_to) {
            Offer::Servers(servers) => servers.into_iter().next().map(|(host, port)| FoundServer {
                protocol: service.protocol,
                host,
                port,
                starttls: service.starttls,
                username: address.address(),
            }),
            Offer::None | Offer::NotOffered => None,
        }
    })
}

#[cfg(test)]
mod tests;
