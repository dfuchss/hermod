//! Remote images through the engine: blocked by default, listed senders only when their
//! domain is verified, and never anything fetched from this machine or a private network.
//! The image addresses here are refused before any connection (loopback, documentation
//! ranges), so nothing leaves the machine.

use hermod_engine::fake::{FakeConnector, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, ImapServer, Incoming,
    MessageId,
};
use hermod_protocol::{
    RemoteImageLoad, RemoteImageRule, RemoteImageScope, RemoteImageSettings, RemoteImageState,
    RemoteImages,
};
use tempfile::TempDir;

fn account_id() -> AccountId {
    AccountId::new("work").expect("valid account id")
}

fn account() -> AccountConfig {
    AccountConfig {
        id: account_id(),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.org".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: "me@example.org".to_owned(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings {
            authserv_id: Some("mx.example.org".to_owned()),
            ..hermod_engine::AuthenticationSettings::default()
        },
        invitation_calendar: None,
        smtp: None,
        sender: None,
    }
}

const HTML: &str = r#"<p>Sale!</p><img src="https://127.0.0.1:9/logo.png" alt="Logo"><img src="https://203.0.113.7/banner.png"><img src="https://pixel.example/o.gif" width="1" height="1">"#;

/// HTML mail from the shop; `verified`: the user's own server found DMARC passing.
fn newsletter(subject: &str, verified: bool) -> Vec<u8> {
    let results = if verified {
        "Authentication-Results: mx.example.org; dkim=pass header.d=shop.example; \
         dmarc=pass header.from=shop.example\r\n"
    } else {
        ""
    };
    format!(
        "{results}From: Shop <news@shop.example>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Message-ID: <{subject}@shop.example>\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{HTML}\r\n"
    )
    .into_bytes()
}

async fn setup() -> (TempDir, Engine<FakeConnector>, MessageId, MessageId) {
    let server = FakeServer::new(QRESYNC);
    server.deliver("INBOX", &newsletter("verified", true));
    server.deliver("INBOX", &newsletter("forged", false));
    let directory = TempDir::new().expect("temp dir");
    let engine = Engine::open(
        directory.path(),
        vec![account()],
        FakeConnector(server),
        EngineSettings::default(),
    )
    .expect("open engine");
    engine.sync(&account_id()).await.expect("sync");
    let listed = engine
        .messages_named(&account_id(), "INBOX", 0, 10)
        .await
        .expect("list");
    let id = |subject: &str| {
        listed
            .iter()
            .find(|message| message.subject.as_deref() == Some(subject))
            .map(|message| MessageId(message.id))
            .expect("delivered")
    };
    let (verified, forged) = (id("verified"), id("forged"));
    (directory, engine, verified, forged)
}

fn assert_no_remote_address(html: Option<&str>) {
    let html = html.expect("HTML");
    for leaked in ["hermod-remote", "127.0.0.1", "203.0.113.7", "pixel.example"] {
        assert!(!html.contains(leaked), "{leaked} in {html}");
    }
}

#[tokio::test]
async fn remote_images_are_blocked_until_loaded_and_load_only_through_checks() {
    let (_directory, engine, verified, _) = setup().await;
    let opened = engine.message(verified).await.unwrap();
    // The tracking pixel does not count.
    assert_eq!(
        opened.remote_images,
        RemoteImages {
            count: 2,
            shown: 0,
            state: RemoteImageState::Blocked,
        }
    );
    assert_no_remote_address(opened.sanitized_html.as_deref());
    assert!(
        opened
            .sanitized_html
            .as_deref()
            .unwrap()
            .contains("alt=\"Logo\"")
    );

    // Loaded once: fetched by the engine, which refuses this machine and reserved ranges.
    let loaded = engine
        .load_remote_images(verified, RemoteImageLoad::Once)
        .await
        .unwrap();
    assert_eq!(loaded.remote_images.state, RemoteImageState::Loaded);
    assert_eq!(loaded.remote_images.shown, 0);
    assert_no_remote_address(loaded.sanitized_html.as_deref());
}

#[tokio::test]
async fn a_listed_sender_loads_only_with_a_verified_domain() {
    let (_directory, engine, verified, forged) = setup().await;
    engine
        .allow_remote_images("News@Shop.example", RemoteImageScope::Sender)
        .await
        .unwrap();
    assert_eq!(
        engine.message(verified).await.unwrap().remote_images.state,
        RemoteImageState::Listed
    );
    let loaded = engine
        .load_remote_images(verified, RemoteImageLoad::Listed)
        .await
        .unwrap();
    assert_eq!(loaded.remote_images.state, RemoteImageState::Loaded);
    assert_no_remote_address(loaded.sanitized_html.as_deref());

    // The same From without a passing DKIM signature of its domain may be forged.
    let refused = engine
        .load_remote_images(forged, RemoteImageLoad::Listed)
        .await
        .unwrap();
    assert_eq!(refused.remote_images.state, RemoteImageState::Unverified);
    assert_no_remote_address(refused.sanitized_html.as_deref());

    // Taken off the list, nothing loads on its own any more.
    let rules = engine.remote_image_rules().await.unwrap();
    assert_eq!(
        rules,
        [RemoteImageRule {
            scope: RemoteImageScope::Sender,
            value: "news@shop.example".to_owned(),
        }]
    );
    engine
        .set_remote_image_rule(&rules[0], false)
        .await
        .unwrap();
    let blocked = engine
        .load_remote_images(verified, RemoteImageLoad::Listed)
        .await
        .unwrap();
    assert_eq!(blocked.remote_images.state, RemoteImageState::Blocked);
}

#[tokio::test]
async fn whole_domains_can_be_listed_and_http_allowed() {
    let (_directory, engine, verified, _) = setup().await;
    engine
        .allow_remote_images("news@shop.example", RemoteImageScope::Domain)
        .await
        .unwrap();
    assert_eq!(
        engine.remote_image_rules().await.unwrap(),
        [RemoteImageRule {
            scope: RemoteImageScope::Domain,
            value: "shop.example".to_owned(),
        }]
    );
    assert_eq!(
        engine.message(verified).await.unwrap().remote_images.state,
        RemoteImageState::Listed
    );
    assert!(
        engine
            .allow_remote_images("not an address", RemoteImageScope::Sender)
            .await
            .is_err()
    );
    assert_eq!(
        engine.remote_image_settings().await.unwrap(),
        RemoteImageSettings { allow_http: false }
    );
    engine
        .set_remote_image_settings(RemoteImageSettings { allow_http: true })
        .await
        .unwrap();
    assert!(engine.remote_image_settings().await.unwrap().allow_http);
}
