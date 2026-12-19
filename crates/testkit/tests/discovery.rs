//! Mail server discovery against the real Dovecot and Postfix (docker-mailserver): an HTTPS
//! autoconfig server on this machine (certificate from the test CA) publishes their settings
//! for `example.test`, planted DNS points `autoconfig.example.test` at it, and the account made
//! from what was found logs in and syncs. No real DNS, no internet.
//!
//! `scripts/integration.sh discovery`
#![cfg(feature = "it")]

use hermod_engine::{
    AccountConfig, ConnectionSecurity, Discoverer, ImapServer, Incoming, PlantedDns, Sender,
    SmtpServer,
};
use hermod_protocol::{FoundServer, MailProtocol, SettingsSource, SignIn};
use hermod_testkit::accounts::{Passwords, account_id, engine, mail_to, subjects};
use hermod_testkit::ca;
use hermod_testkit::mail::{self, DOMAIN, PASSWORD};
use std::net::SocketAddr;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// The autoconfig file of `example.test`: the container's IMAP and submission ports on
/// `localhost`, the user name the whole address.
fn autoconfig(server: &mail::MailServer) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<clientConfig version="1.1"><emailProvider id="{DOMAIN}">
  <domain>{DOMAIN}</domain><displayName>Testkit Mail</displayName>
  <incomingServer type="imap"><hostname>localhost</hostname><port>{}</port><socketType>SSL</socketType>
    <username>%EMAILADDRESS%</username><authentication>password-cleartext</authentication></incomingServer>
  <incomingServer type="imap"><hostname>localhost</hostname><port>{}</port><socketType>plain</socketType>
    <username>%EMAILADDRESS%</username></incomingServer>
  <outgoingServer type="smtp"><hostname>localhost</hostname><port>{}</port><socketType>STARTTLS</socketType>
    <username>%EMAILADDRESS%</username><authentication>password-cleartext</authentication></outgoingServer>
</emailProvider></clientConfig>"#,
        server.imaps, server.imap, server.submission
    )
}

/// An HTTPS server for `autoconfig.example.test` that answers every request with `body`.
async fn autoconfig_server(body: String) -> SocketAddr {
    let name = format!("autoconfig.{DOMAIN}");
    let (chain, key) = ca::certificate_for(&[&name]);
    let chain = chain.into_iter().map(CertificateDer::from).collect();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key));
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .expect("server configuration");
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, body) = (acceptor.clone(), body.clone());
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                }
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    address
}

fn security(server: &FoundServer) -> ConnectionSecurity {
    if server.starttls {
        ConnectionSecurity::StartTls
    } else {
        ConnectionSecurity::Tls
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn settings_found_by_autoconfig_log_in_and_sync() {
    let server = mail::shared().await;
    let user = "ada";
    server
        .deliver(user, "INBOX", &mail_to(user, "Found you"))
        .await;
    let autoconfig = autoconfig_server(autoconfig(server)).await;
    let dns = PlantedDns::new().endpoint(&format!("autoconfig.{DOMAIN}"), 443, autoconfig);
    let discoverer = Discoverer::planted(dns).expect("discoverer");

    let address = mail::address(user);
    let discovery = discoverer
        .discover(&address, false, &|_| {})
        .await
        .expect("discovery");
    let found = discovery.settings.expect("settings found");
    assert_eq!(found.source, SettingsSource::Domain(DOMAIN.to_owned()));
    assert_eq!(found.sign_in, SignIn::Password);
    // `localhost` is not part of example.test: the dialog would warn before saving.
    assert_eq!(found.foreign_hosts, ["localhost"]);
    let incoming = found.incoming.expect("incoming server");
    assert_eq!(
        (incoming.protocol, incoming.port, incoming.starttls),
        (MailProtocol::Imap, server.imaps, false),
        "implicit TLS, never the plain entry"
    );
    assert_eq!(incoming.username, address);
    let smtp = found.smtp.expect("submission server");

    let account = AccountConfig {
        id: account_id(),
        incoming: Incoming::Imap(ImapServer {
            host: incoming.host.clone(),
            port: incoming.port,
            security: security(&incoming),
            username: incoming.username.clone(),
        }),
        smtp: Some(SmtpServer {
            host: smtp.host.clone(),
            port: smtp.port,
            security: security(&smtp),
            username: smtp.username.clone(),
        }),
        sender: Some(Sender {
            name: None,
            email: address.clone(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
    };
    let data = TempDir::new().expect("data directory");
    let passwords = Passwords::new(PASSWORD);
    let engine = engine(data.path(), account, Arc::clone(&passwords));
    engine.sync(&account_id()).await.expect("sync");
    assert_eq!(subjects(&engine, "INBOX").await, ["Found you"]);
    assert_eq!(passwords.rejected(), Vec::<String>::new());
    engine.shutdown().await;
}
