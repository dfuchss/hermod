//! Discovery against test servers on this machine: an HTTPS server with a certificate from a
//! throwaway CA (trusted through `hermod_core::test_roots`), TLS mail greeters, and planted
//! DNS answers that point every name at them. Nothing here reaches the internet: names
//! without a planted answer do not resolve.

use super::*;
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// Every name the test servers answer for.
const NAMES: &[&str] = &[
    "autoconfig.example.com",
    "example.com",
    "autoconfig.thunderbird.net",
    "imap.example.com",
    "mail.example.com",
    "smtp.example.com",
    "elsewhere.example.org",
    "attacker.example",
];

/// A certificate chain and its key.
type Identity = (Vec<CertificateDer<'static>>, Vec<u8>);

/// The names of a hoster's own certificate, which its customers' domains also present.
const HOSTER_NAMES: &[&str] = &["*.hosting.example"];

/// The identities of the test servers (for [`NAMES`] and for [`HOSTER_NAMES`]), from a CA
/// this process trusts.
fn identities() -> &'static [Identity; 2] {
    static IDENTITIES: OnceLock<[Identity; 2]> = OnceLock::new();
    IDENTITIES.get_or_init(|| {
        use rcgen::{
            BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
            KeyPair, KeyUsagePurpose,
        };
        let validity = |params: &mut CertificateParams| {
            // Apple's verifier refuses server certificates valid for longer than 825 days.
            let today = chrono::Utc::now().date_naive();
            let from = today - chrono::Days::new(1);
            let until = today + chrono::Days::new(30);
            let date = |day: chrono::NaiveDate| {
                use chrono::Datelike;
                rcgen::date_time_ymd(
                    day.year(),
                    u8::try_from(day.month()).unwrap(),
                    u8::try_from(day.day()).unwrap(),
                )
            };
            params.not_before = date(from);
            params.not_after = date(until);
        };
        let ca_key = KeyPair::generate().unwrap();
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.distinguished_name
            .push(DnType::CommonName, "Hermod discovery test CA");
        ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        validity(&mut ca);
        let ca_certificate = ca.self_signed(&ca_key).unwrap();
        hermod_core::test_roots::trust(ca_certificate.der().to_vec());
        let issuer = Issuer::new(ca, ca_key);
        let leaf = |names: &[&str]| {
            let key = KeyPair::generate().unwrap();
            let owned: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
            let mut leaf = CertificateParams::new(owned).unwrap();
            leaf.distinguished_name.push(DnType::CommonName, names[0]);
            leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
            leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            validity(&mut leaf);
            let certificate = leaf.signed_by(&key, &issuer).unwrap();
            (
                vec![certificate.der().clone(), ca_certificate.der().clone()],
                key.serialize_der(),
            )
        };
        [leaf(NAMES), leaf(HOSTER_NAMES)]
    })
}

/// A TLS acceptor with the certificate for [`NAMES`].
fn acceptor() -> TlsAcceptor {
    acceptor_of(&identities()[0])
}

/// A TLS acceptor with the hoster's certificate ([`HOSTER_NAMES`]).
fn hoster_acceptor() -> TlsAcceptor {
    acceptor_of(&identities()[1])
}

fn acceptor_of((chain, key): &Identity) -> TlsAcceptor {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.clone()));
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain.clone(), key)
        .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

/// What the HTTPS test server answers: status, headers and body for a host and a path with
/// its query.
type Route = dyn Fn(&str, &str) -> (u16, Vec<(&'static str, String)>, Vec<u8>) + Send + Sync;

/// An HTTPS server that answers by `route` and records each request (host and path).
struct HttpsServer {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
}

impl HttpsServer {
    async fn start(
        route: impl Fn(&str, &str) -> (u16, Vec<(&'static str, String)>, Vec<u8>)
        + Send
        + Sync
        + 'static,
    ) -> Self {
        let route: Arc<Route> = Arc::new(route);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let acceptor = acceptor();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (route, recorded, acceptor) =
                    (Arc::clone(&route), Arc::clone(&recorded), acceptor.clone());
                tokio::spawn(async move {
                    let Ok(stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let service =
                        service_fn(move |request: http::Request<hyper::body::Incoming>| {
                            let host = request
                                .headers()
                                .get(http::header::HOST)
                                .and_then(|value| value.to_str().ok())
                                .unwrap_or_default()
                                .to_owned();
                            let path = request
                                .uri()
                                .path_and_query()
                                .map_or_else(String::new, ToString::to_string);
                            recorded.lock().unwrap().push(format!("{host}{path}"));
                            let (status, headers, body) = route(&host, &path);
                            let mut response = http::Response::builder().status(status);
                            for (name, value) in headers {
                                response = response.header(name, value);
                            }
                            let response = response.body(Full::new(Bytes::from(body))).unwrap();
                            async move { Ok::<_, Infallible>(response) }
                        });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Self { address, requests }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// Planted DNS with every name of the certificate pointing at this server on port 443.
    fn dns(&self) -> PlantedDns {
        NAMES.iter().fold(PlantedDns::new(), |dns, name| {
            dns.endpoint(name, 443, self.address)
        })
    }
}

/// A TLS server that greets each connection with `greeting` and then answers each line it
/// reads with `reply` (for SMTP's EHLO).
async fn mail_server(greeting: &'static str, reply: &'static str) -> SocketAddr {
    mail_server_with(acceptor(), greeting, reply).await
}

/// [`mail_server`] with the certificate of `acceptor`.
async fn mail_server_with(
    acceptor: TlsAcceptor,
    greeting: &'static str,
    reply: &'static str,
) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                let _ = stream.write_all(greeting.as_bytes()).await;
                let mut buffer = [0_u8; 512];
                while let Ok(read) = stream.read(&mut buffer).await {
                    if read == 0 || stream.write_all(reply.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    address
}

fn ok(body: &str) -> (u16, Vec<(&'static str, String)>, Vec<u8>) {
    (
        200,
        vec![("content-type", "text/xml".to_owned())],
        body.as_bytes().to_vec(),
    )
}

fn missing() -> (u16, Vec<(&'static str, String)>, Vec<u8>) {
    (404, Vec::new(), Vec::new())
}

fn redirect(to: &str) -> (u16, Vec<(&'static str, String)>, Vec<u8>) {
    (302, vec![("location", to.to_owned())], Vec::new())
}

fn config(imap_host: &str, authentication: &[&str]) -> String {
    let methods = authentication
        .iter()
        .fold(String::new(), |methods, method| {
            methods + "<authentication>" + method + "</authentication>"
        });
    format!(
        r#"<?xml version="1.0"?>
<clientConfig version="1.1"><emailProvider id="example.com">
  <domain>example.com</domain><displayName>Example Mail</displayName>
  <incomingServer type="pop3"><hostname>pop.example.com</hostname><port>995</port><socketType>SSL</socketType><username>%EMAILADDRESS%</username></incomingServer>
  <incomingServer type="imap"><hostname>{imap_host}</hostname><port>143</port><socketType>STARTTLS</socketType><username>%EMAILLOCALPART%</username>{methods}</incomingServer>
  <incomingServer type="imap"><hostname>{imap_host}</hostname><port>993</port><socketType>SSL</socketType><username>%EMAILLOCALPART%</username>{methods}</incomingServer>
  <incomingServer type="imap"><hostname>plain.example.com</hostname><port>143</port><socketType>plain</socketType></incomingServer>
  <outgoingServer type="smtp"><hostname>smtp.example.com</hostname><port>465</port><socketType>SSL</socketType><username>%EMAILADDRESS%</username></outgoingServer>
</emailProvider>
<calendar type="caldav"><serverURL>https://dav.example.com/dav</serverURL></calendar>
</clientConfig>"#
    )
}

fn quick() -> Limits {
    Limits {
        request: Duration::from_millis(800),
        lookup: Duration::from_secs(4),
        probe: Duration::from_millis(800),
    }
}

async fn discover(dns: PlantedDns, provider_database: bool) -> Discovery {
    let steps = Mutex::new(Vec::new());
    let discoverer = Discoverer::planted(dns).unwrap().with_limits(quick());
    let discovery = discoverer
        .discover(
            " ada@Example.com ",
            provider_database,
            &|step: &DiscoveryStep| {
                steps.lock().unwrap().push(step.clone());
            },
        )
        .await
        .unwrap();
    let announced = steps.into_inner().unwrap();
    let tried: Vec<DiscoveryStep> = discovery
        .attempts
        .iter()
        .map(|attempt| attempt.step.clone())
        .collect();
    assert_eq!(announced, tried, "every announced step has an outcome");
    discovery
}

fn outcomes(discovery: &Discovery) -> Vec<(DiscoveryStep, StepOutcome)> {
    discovery
        .attempts
        .iter()
        .map(|attempt| (attempt.step.clone(), attempt.outcome.clone()))
        .collect()
}

fn domain_step() -> DiscoveryStep {
    DiscoveryStep::Domain("example.com".to_owned())
}

#[tokio::test]
async fn the_domains_autoconfig_wins_and_prefers_imap_over_tls() {
    let server = HttpsServer::start(|host, path| match (host, path) {
        ("autoconfig.example.com", path)
            if path.starts_with("/mail/config-v1.1.xml?emailaddress=ada%40example.com") =>
        {
            ok(&config("imap.example.com", &["password-cleartext"]))
        }
        _ => missing(),
    })
    .await;
    let discovery = discover(server.dns(), true).await;
    assert_eq!(outcomes(&discovery), [(domain_step(), StepOutcome::Found)]);
    let settings = discovery.settings.unwrap();
    assert_eq!(
        settings.source,
        SettingsSource::Domain("example.com".to_owned())
    );
    assert_eq!(settings.provider.as_deref(), Some("Example Mail"));
    let incoming = settings.incoming.unwrap();
    assert_eq!(
        (
            incoming.protocol,
            incoming.host.as_str(),
            incoming.port,
            incoming.starttls
        ),
        (MailProtocol::Imap, "imap.example.com", 993, false)
    );
    assert_eq!(incoming.username, "ada");
    let smtp = settings.smtp.unwrap();
    assert_eq!(
        (smtp.port, smtp.starttls, smtp.username.as_str()),
        (465, false, "ada@example.com")
    );
    assert_eq!(settings.sign_in, SignIn::Password);
    assert_eq!(settings.foreign_hosts, Vec::<String>::new());
    assert_eq!(settings.dav.unwrap().url, "https://dav.example.com/dav");
    assert_eq!(discovery.address, "ada@Example.com");
}

#[tokio::test]
async fn the_well_known_file_is_used_when_the_subdomain_has_none() {
    let server = HttpsServer::start(|host, path| match (host, path) {
        ("example.com", "/.well-known/autoconfig/mail/config-v1.1.xml") => {
            ok(&config("imap.example.com", &[]))
        }
        _ => missing(),
    })
    .await;
    let discovery = discover(server.dns(), true).await;
    assert_eq!(
        discovery.settings.unwrap().source,
        SettingsSource::Domain("example.com".to_owned())
    );
}

#[tokio::test]
async fn a_host_outside_the_domain_is_flagged_even_if_it_is_the_mail_exchangers() {
    let server = HttpsServer::start(|host, _| match host {
        "autoconfig.example.com" => ok(&config("imap.attacker.example", &[])),
        _ => missing(),
    })
    .await;
    let discovery = discover(server.dns(), true).await;
    assert_eq!(
        discovery.settings.unwrap().foreign_hosts,
        ["imap.attacker.example"]
    );
    let hosted = discover(
        server.dns().mx("example.com", 10, "mx1.attacker.example."),
        true,
    )
    .await;
    // MX records can be forged as easily as the rest of DNS: they vouch for nothing.
    assert_eq!(
        hosted.settings.unwrap().foreign_hosts,
        ["imap.attacker.example"]
    );
}

#[tokio::test]
async fn srv_targets_outside_the_domain_are_flagged_even_with_a_matching_mx() {
    let server = HttpsServer::start(|_, _| missing()).await;
    // A forged answer: SRV and MX both point at the attacker.
    let dns = server
        .dns()
        .srv(
            "_imaps._tcp.example.com",
            [0, 0, 993],
            "imap.attacker.example.",
        )
        .srv(
            "_submissions._tcp.example.com",
            [0, 0, 465],
            "smtp.example.com.",
        )
        .mx("example.com", 10, "mx.attacker.example.");
    let discovery = discover(dns, false).await;
    let settings = discovery.settings.unwrap();
    assert_eq!(settings.source, SettingsSource::Dns);
    assert_eq!(settings.foreign_hosts, ["imap.attacker.example"]);
}

#[tokio::test]
async fn a_mail_exchanger_name_cannot_point_the_database_request_elsewhere() {
    let server = HttpsServer::start(|host, _| match host {
        "attacker.example" => ok(&config("imap.attacker.example", &[])),
        _ => missing(),
    })
    .await;
    // A DNS label may hold any octet: "//attacker" is written `\/\/attacker`, which a URL
    // reads as "//attacker", a scheme-relative address.
    let dns = server.dns().mx("example.com", 10, r"\/\/attacker.example.");
    let discovery = discover(dns, true).await;
    assert!(
        server
            .requests()
            .iter()
            .all(|request| !request.starts_with("attacker.example")),
        "{:?}",
        server.requests()
    );
    assert_eq!(discovery.settings, None);
}

#[tokio::test]
async fn oauth_only_providers_are_reported_and_app_passwords_noticed() {
    let server = HttpsServer::start(|host, _| match host {
        "autoconfig.example.com" => ok(&config("imap.example.com", &["OAuth2"])),
        _ => missing(),
    })
    .await;
    let settings = discover(server.dns(), true).await.settings.unwrap();
    // A server that takes a password goes first: the POP3 server (no <authentication> means
    // a password) wins over IMAP with OAuth2 only.
    assert_eq!(settings.sign_in, SignIn::Password);
    assert_eq!(settings.incoming.unwrap().protocol, MailProtocol::Pop3);

    let oauth_only = r#"<clientConfig><emailProvider>
        <incomingServer type="imap"><hostname>imap.example.com</hostname><port>993</port><socketType>SSL</socketType><authentication>OAuth2</authentication></incomingServer>
    </emailProvider></clientConfig>"#;
    let server = HttpsServer::start(move |host, _| match host {
        "autoconfig.example.com" => ok(oauth_only),
        _ => missing(),
    })
    .await;
    let settings = discover(server.dns(), true).await.settings.unwrap();
    assert_eq!(settings.sign_in, SignIn::OAuthOnly);

    let server = HttpsServer::start(|host, _| match host {
        "autoconfig.example.com" => ok(&config(
            "imap.example.com",
            &["OAuth2", "password-cleartext"],
        )),
        _ => missing(),
    })
    .await;
    let settings = discover(server.dns(), true).await.settings.unwrap();
    assert_eq!(settings.sign_in, SignIn::AppPassword);
    assert_eq!(settings.incoming.unwrap().port, 993);
}

#[tokio::test]
async fn google_servers_found_through_dns_want_an_app_password() {
    for (host, expected) in [
        ("imap.gmail.com", SignIn::AppPassword),
        ("imap.googlemail.com", SignIn::AppPassword),
        ("imap.notgmail.com", SignIn::Password),
    ] {
        let server = HttpsServer::start(|_, _| missing()).await;
        let target = format!("{host}.");
        let dns = server
            .dns()
            .srv("_imaps._tcp.example.com", [0, 0, 993], &target);
        let settings = discover(dns, false).await.settings.unwrap();
        assert_eq!(settings.sign_in, expected, "{host}");
        // Still outside the address's domain, so still to be confirmed.
        assert_eq!(settings.foreign_hosts, [host]);
    }
}

#[tokio::test]
async fn srv_records_come_second_with_tls_first() {
    let server = HttpsServer::start(|_, _| missing()).await;
    let dns = server
        .dns()
        .srv("_imaps._tcp.example.com", [0, 0, 0], ".")
        .srv("_imap._tcp.example.com", [10, 0, 143], "imap.example.com.")
        .srv("_pop3s._tcp.example.com", [0, 0, 995], "pop.example.com.")
        .srv(
            "_submissions._tcp.example.com",
            [20, 0, 465],
            "backup.example.com.",
        )
        .srv(
            "_submissions._tcp.example.com",
            [10, 0, 465],
            "smtp.example.com.",
        )
        .srv(
            "_submission._tcp.example.com",
            [0, 0, 587],
            "smtp.example.com.",
        );
    let discovery = discover(dns, true).await;
    assert_eq!(
        outcomes(&discovery),
        [
            (domain_step(), StepOutcome::NotFound),
            (
                DiscoveryStep::Dns("example.com".to_owned()),
                StepOutcome::Found
            )
        ]
    );
    let settings = discovery.settings.unwrap();
    assert_eq!(settings.source, SettingsSource::Dns);
    let incoming = settings.incoming.unwrap();
    // `_imaps` is "not offered", so STARTTLS on `_imap`, still before POP3.
    assert_eq!(
        (incoming.protocol, incoming.host.as_str(), incoming.starttls),
        (MailProtocol::Imap, "imap.example.com", true)
    );
    let smtp = settings.smtp.unwrap();
    assert_eq!(
        (smtp.host.as_str(), smtp.port, smtp.starttls),
        ("smtp.example.com", 465, false)
    );
    assert_eq!(incoming.username, "ada@example.com");
}

#[tokio::test]
async fn the_provider_database_comes_third_then_by_mail_exchanger() {
    let server = HttpsServer::start(|host, path| match (host, path) {
        ("autoconfig.thunderbird.net", "/v1.1/hosted.example") => ok(r#"<clientConfig><emailProvider id="hosted.example">
            <domain>hosted.example</domain><domain>elsewhere.example.org</domain><displayName>Hosted</displayName>
            <incomingServer type="imap"><hostname>imap.elsewhere.example.org</hostname><port>993</port><socketType>SSL</socketType><username>%EMAILADDRESS%</username></incomingServer>
        </emailProvider></clientConfig>"#),
        _ => missing(),
    })
    .await;
    let dns = server.dns().mx("example.com", 5, "aspmx.l.hosted.example.");
    let discovery = discover(dns, true).await;
    assert_eq!(
        outcomes(&discovery),
        [
            (domain_step(), StepOutcome::NotFound),
            (
                DiscoveryStep::Dns("example.com".to_owned()),
                StepOutcome::NotFound
            ),
            (
                DiscoveryStep::ProviderDatabase("example.com".to_owned()),
                StepOutcome::NotFound
            ),
            (
                DiscoveryStep::ProviderDatabase("hosted.example".to_owned()),
                StepOutcome::Found
            ),
        ]
    );
    let settings = discovery.settings.unwrap();
    assert_eq!(
        settings.source,
        SettingsSource::ProviderDatabase("hosted.example".to_owned())
    );
    // Found through the MX, which can be forged: the entry's domains are not trusted.
    assert_eq!(settings.foreign_hosts, ["imap.elsewhere.example.org"]);
    // Only the domain went to the database, never the address.
    assert!(
        server
            .requests()
            .iter()
            .filter(|request| request.starts_with("autoconfig.thunderbird.net"))
            .all(|request| !request.contains("ada")),
        "{:?}",
        server.requests()
    );
}

#[tokio::test]
async fn the_database_entry_of_the_domain_itself_vouches_for_its_provider() {
    let server = HttpsServer::start(|host, path| match (host, path) {
        ("autoconfig.thunderbird.net", "/v1.1/example.com") => ok(r#"<clientConfig><emailProvider id="example.com">
            <domain>example.com</domain><domain>elsewhere.example.org</domain>
            <incomingServer type="imap"><hostname>imap.elsewhere.example.org</hostname><port>993</port><socketType>SSL</socketType></incomingServer>
        </emailProvider></clientConfig>"#),
        _ => missing(),
    })
    .await;
    let settings = discover(server.dns(), true).await.settings.unwrap();
    assert_eq!(
        settings.source,
        SettingsSource::ProviderDatabase("example.com".to_owned())
    );
    assert_eq!(settings.foreign_hosts, Vec::<String>::new());
}

#[tokio::test]
async fn without_the_provider_database_the_guess_follows_dns() {
    let server = HttpsServer::start(|_, _| missing()).await;
    let imap = mail_server("* OK IMAP4rev1 ready\r\n", "").await;
    let smtp = mail_server(
        "220 smtp.example.com ESMTP\r\n",
        "250-smtp.example.com\r\n250 AUTH PLAIN\r\n",
    )
    .await;
    let dns = server
        .dns()
        .endpoint("imap.example.com", 993, imap)
        .endpoint("smtp.example.com", 465, smtp);
    let discovery = discover(dns, false).await;
    assert_eq!(
        outcomes(&discovery),
        [
            (domain_step(), StepOutcome::NotFound),
            (
                DiscoveryStep::Dns("example.com".to_owned()),
                StepOutcome::NotFound
            ),
            (
                DiscoveryStep::Guess("example.com".to_owned()),
                StepOutcome::Found
            ),
        ]
    );
    assert!(
        server
            .requests()
            .iter()
            .all(|request| !request.starts_with("autoconfig.thunderbird.net")),
        "the database was asked though it is off"
    );
    let settings = discovery.settings.unwrap();
    assert_eq!(settings.source, SettingsSource::Guess);
    assert_eq!(settings.incoming.unwrap().host, "imap.example.com");
    let smtp = settings.smtp.unwrap();
    assert_eq!((smtp.port, smtp.starttls), (465, false));
}

#[tokio::test]
async fn nothing_found_anywhere_leaves_the_form_to_the_user() {
    let server = HttpsServer::start(|_, _| missing()).await;
    // Something that is not a mail server listens on the guessed IMAP name.
    let http = mail_server("HTTP/1.1 400 Bad Request\r\n", "").await;
    let discovery = discover(server.dns().endpoint("imap.example.com", 993, http), true).await;
    assert_eq!(discovery.settings, None);
    assert_eq!(
        discovery
            .attempts
            .last()
            .map(|attempt| attempt.outcome.clone()),
        Some(StepOutcome::NotFound)
    );
}

#[tokio::test]
async fn private_addresses_are_never_contacted() {
    let dns = PlantedDns::new()
        .endpoint(
            "autoconfig.example.com",
            443,
            "10.0.0.1:443".parse().unwrap(),
        )
        .endpoint("example.com", 443, "192.168.1.1:443".parse().unwrap())
        .endpoint(
            "imap.example.com",
            993,
            "169.254.169.254:993".parse().unwrap(),
        );
    let discovery = discover(dns, false).await;
    assert_eq!(
        discovery.attempts[0].outcome,
        StepOutcome::Failed("autoconfig.example.com is not on the public internet".to_owned())
    );
    assert_eq!(discovery.settings, None);
}

#[tokio::test]
async fn redirects_are_followed_over_https_only_and_at_most_three_times() {
    let server = HttpsServer::start(|host, path| match (host, path) {
        ("autoconfig.example.com", _) => redirect("https://elsewhere.example.org/hop/1"),
        ("elsewhere.example.org", "/hop/1") => redirect("/hop/2"),
        ("elsewhere.example.org", "/hop/2") => ok(&config("imap.example.com", &[])),
        _ => missing(),
    })
    .await;
    let discovery = discover(server.dns(), false).await;
    assert_eq!(discovery.attempts[0].outcome, StepOutcome::Found);

    let insecure = HttpsServer::start(|host, _| match host {
        "autoconfig.example.com" => redirect("http://elsewhere.example.org/config.xml"),
        _ => missing(),
    })
    .await;
    let discovery = discover(insecure.dns(), false).await;
    assert_eq!(
        discovery.attempts[0].outcome,
        StepOutcome::Failed("a redirect to a non-https address was refused".to_owned())
    );
    assert!(
        insecure
            .requests()
            .iter()
            .all(|request| !request.contains("config.xml")),
        "{:?}",
        insecure.requests()
    );

    let endless = HttpsServer::start(|host, path| match host {
        "autoconfig.example.com" => redirect(&format!("{path}x")),
        _ => missing(),
    })
    .await;
    let discovery = discover(endless.dns(), false).await;
    assert_eq!(
        discovery.attempts[0].outcome,
        StepOutcome::Failed("too many redirects".to_owned())
    );
    assert_eq!(endless.requests().len(), net::MAX_REDIRECTS + 1 + 1);
}

#[tokio::test]
async fn large_and_hostile_files_fail_the_step() {
    let server = HttpsServer::start(|host, _| match host {
        "autoconfig.example.com" => ok(&"x".repeat(net::MAX_BODY + 1)),
        "example.com" => ok("<!DOCTYPE clientConfig [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><clientConfig>&x;</clientConfig>"),
        _ => missing(),
    })
    .await;
    let discovery = discover(server.dns(), false).await;
    assert_eq!(
        discovery.attempts[0].outcome,
        StepOutcome::Failed("the answer is larger than 1 MiB".to_owned())
    );
}

#[tokio::test]
async fn a_silent_server_times_out_and_the_search_goes_on() {
    let silent = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = silent.local_addr().unwrap();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            open.push(stream);
        }
    });
    let dns = PlantedDns::new()
        .endpoint("autoconfig.example.com", 443, address)
        .endpoint("example.com", 443, address)
        .endpoint("imap.example.com", 993, address);
    let started = tokio::time::Instant::now();
    let discovery = discover(dns, false).await;
    assert_eq!(
        discovery.attempts[0].outcome,
        StepOutcome::Failed("timed out".to_owned())
    );
    assert_eq!(discovery.settings, None);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn the_whole_lookup_has_a_time_limit() {
    let silent = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = silent.local_addr().unwrap();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            open.push(stream);
        }
    });
    let dns = PlantedDns::new()
        .endpoint("autoconfig.example.com", 443, address)
        .endpoint("autoconfig.thunderbird.net", 443, address);
    let discoverer = Discoverer::planted(dns).unwrap().with_limits(Limits {
        request: Duration::from_secs(30),
        lookup: Duration::from_millis(500),
        probe: Duration::from_millis(300),
    });
    let discovery = discoverer
        .discover("ada@example.com", true, &|_: &DiscoveryStep| {})
        .await
        .unwrap();
    assert_eq!(
        outcomes(&discovery),
        [
            (domain_step(), StepOutcome::Failed("timed out".to_owned())),
            (
                DiscoveryStep::Guess("example.com".to_owned()),
                StepOutcome::NotFound
            ),
        ]
    );
}

#[tokio::test]
async fn a_malformed_address_is_refused_before_any_lookup() {
    let discoverer = Discoverer::planted(PlantedDns::new()).unwrap();
    let result = discoverer
        .discover("not an address", true, &|_: &DiscoveryStep| {
            panic!("no step for a malformed address")
        })
        .await;
    assert!(matches!(result, Err(Error::InvalidAddress(_))));
}

/// A submission server on a plain connection that offers STARTTLS (or not) and then speaks
/// SMTP over TLS.
async fn starttls_server(offer: bool) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let acceptor = acceptor();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let mut buffer = [0_u8; 512];
                let _ = stream.write_all(b"220 smtp.example.com ESMTP\r\n").await;
                let _ = stream.read(&mut buffer).await;
                let features: &[u8] = if offer {
                    b"250-smtp.example.com\r\n250 STARTTLS\r\n"
                } else {
                    b"250 smtp.example.com\r\n"
                };
                let _ = stream.write_all(features).await;
                let _ = stream.read(&mut buffer).await;
                let _ = stream.write_all(b"220 go ahead\r\n").await;
                let Ok(mut secured) = acceptor.accept(stream).await else {
                    return;
                };
                while let Ok(read) = secured.read(&mut buffer).await {
                    if read == 0
                        || secured
                            .write_all(b"250 smtp.example.com\r\n")
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
    address
}

#[tokio::test]
async fn the_guess_takes_submission_with_starttls_only_if_offered() {
    let server = HttpsServer::start(|_, _| missing()).await;
    let imap = mail_server("* OK ready\r\n", "").await;
    let offering = starttls_server(true).await;
    let dns = server
        .dns()
        .endpoint("mail.example.com", 993, imap)
        .endpoint("smtp.example.com", 587, offering);
    let settings = discover(dns, false).await.settings.unwrap();
    assert_eq!(settings.incoming.unwrap().host, "mail.example.com");
    let smtp = settings.smtp.unwrap();
    assert_eq!((smtp.port, smtp.starttls), (587, true));

    let refusing = starttls_server(false).await;
    let dns = server
        .dns()
        .endpoint("imap.example.com", 993, imap)
        .endpoint("smtp.example.com", 587, refusing);
    let settings = discover(dns, false).await.settings.unwrap();
    assert_eq!(settings.smtp, None, "no submission without STARTTLS");
}

/// A hoster's machine as a hosted domain sees it: IMAP on 993 and submission on 465, with the
/// hoster's certificate only. Planted under `names` (both ports).
async fn hoster_machine(dns: PlantedDns, names: &[&str]) -> PlantedDns {
    let imap = mail_server_with(hoster_acceptor(), "* OK IMAP4rev1 ready\r\n", "").await;
    let smtp = mail_server_with(
        hoster_acceptor(),
        "220 mx1.hosting.example ESMTP\r\n",
        "250-mx1.hosting.example\r\n250 AUTH PLAIN\r\n",
    )
    .await;
    names.iter().fold(dns, |dns, name| {
        dns.endpoint(name, 993, imap).endpoint(name, 465, smtp)
    })
}

#[tokio::test]
async fn a_hosted_domain_is_found_through_its_mail_exchanger_for_confirmation() {
    let server = HttpsServer::start(|_, _| missing()).await;
    // mail.example.com is the hoster's machine, presenting the hoster's certificate.
    let dns = server.dns().mx("example.com", 10, "mail.example.com.").mx(
        "example.com",
        20,
        "MX1.hosting.example.",
    );
    let dns = hoster_machine(dns, &["mail.example.com", "mx1.hosting.example"]).await;
    let discovery = discover(dns, true).await;
    assert_eq!(
        discovery
            .attempts
            .last()
            .map(|attempt| attempt.step.clone()),
        Some(DiscoveryStep::Guess("example.com".to_owned()))
    );
    let settings = discovery.settings.unwrap();
    assert_eq!(settings.source, SettingsSource::Guess);
    let incoming = settings.incoming.unwrap();
    assert_eq!(
        (incoming.host.as_str(), incoming.port),
        ("mx1.hosting.example", 993)
    );
    assert_eq!(incoming.username, "ada@example.com");
    let smtp = settings.smtp.unwrap();
    assert_eq!(
        (smtp.host.as_str(), smtp.port, smtp.starttls),
        ("mx1.hosting.example", 465, false)
    );
    assert_eq!(settings.foreign_hosts, ["mx1.hosting.example"]);
}

#[tokio::test]
async fn a_mail_exchanger_without_a_valid_certificate_is_never_offered() {
    let server = HttpsServer::start(|_, _| missing()).await;
    // Neither name is in the hoster's certificate.
    let dns = server.dns().mx("example.com", 10, "mail.example.com.").mx(
        "example.com",
        20,
        "mx.other.example.",
    );
    let dns = hoster_machine(dns, &["mail.example.com", "mx.other.example"]).await;
    let discovery = discover(dns, false).await;
    assert_eq!(discovery.settings, None);
}

#[tokio::test]
async fn the_domains_own_names_go_before_its_mail_exchangers() {
    let server = HttpsServer::start(|_, _| missing()).await;
    let imap = mail_server("* OK IMAP4rev1 ready\r\n", "").await;
    let dns = server.dns().endpoint("imap.example.com", 993, imap).mx(
        "example.com",
        10,
        "mx1.hosting.example.",
    );
    let dns = hoster_machine(dns, &["mx1.hosting.example"]).await;
    let settings = discover(dns, false).await.settings.unwrap();
    assert_eq!(settings.incoming.unwrap().host, "imap.example.com");
    // Only the submission server comes from the exchanger, and only it is to confirm.
    assert_eq!(settings.smtp.unwrap().host, "mx1.hosting.example");
    assert_eq!(settings.foreign_hosts, ["mx1.hosting.example"]);
}

#[tokio::test]
async fn only_the_first_mail_exchangers_are_probed() {
    let server = HttpsServer::start(|_, _| missing()).await;
    let dns = server
        .dns()
        .mx("example.com", 10, "mx0.hosting.example.")
        .mx("example.com", 20, "mx2.hosting.example.")
        .mx("example.com", 30, "mx1.hosting.example.");
    let dns = hoster_machine(dns, &["mx1.hosting.example"]).await;
    assert_eq!(probe::MAX_EXCHANGERS, 2);
    assert_eq!(discover(dns, false).await.settings, None);
}

/// An IPv6 loopback address whose connections never complete, as on a network with IPv6
/// addresses but no IPv6 route: its listener accepts nothing and its queue is full, so Linux
/// drops further connection requests (macOS and Windows refuse them, which cannot stand in for
/// a dead route).
#[cfg(target_os = "linux")]
async fn unreachable_v6() -> SocketAddr {
    let socket = tokio::net::TcpSocket::new_v6().unwrap();
    socket.bind("[::1]:0".parse().unwrap()).unwrap();
    let address = socket.local_addr().unwrap();
    let listener = socket.listen(0).unwrap();
    let mut queued = Vec::new();
    while let Ok(connected) = tokio::time::timeout(
        Duration::from_millis(200),
        tokio::net::TcpStream::connect(address),
    )
    .await
    {
        queued.push(connected.unwrap());
    }
    tokio::spawn(async move {
        let _kept = (listener, queued);
        std::future::pending::<()>().await;
    });
    address
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_unreachable_ipv6_address_does_not_hide_the_ipv4_one() {
    let server = HttpsServer::start(|_, _| missing()).await;
    let unreachable = unreachable_v6().await;
    let dns = server
        .dns()
        .mx("example.com", 10, "mx1.hosting.example.")
        .endpoint("mx1.hosting.example", 993, unreachable)
        .endpoint("mx1.hosting.example", 465, unreachable);
    let dns = hoster_machine(dns, &["mx1.hosting.example"]).await;
    let settings = discover(dns, false).await.settings.unwrap();
    assert_eq!(settings.incoming.unwrap().host, "mx1.hosting.example");
    assert_eq!(settings.smtp.unwrap().host, "mx1.hosting.example");
}
