//! DKIM and DMARC of received mail with `mail-auth` and NO network: the DNS records live in
//! the authenticator's cache, its resolver has no name server. Plus which
//! `Authentication-Results` the reader may show.

use base64::Engine as _;
use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, AuthenticationSettings, ConnectionSecurity, Engine, EngineSettings,
    ImapServer, Incoming, MailAuthenticator, MessageId, OpenPgpSettings, PassphrasePrompt,
};
use hermod_protocol::{
    DkimOutcome, DmarcOutcome, DmarcPolicy, DomainCheck, DomainVerification, MessageAuthentication,
};
use mail_auth::crypto::Ed25519Key;
use mail_auth::dkim::DkimSigner;
use mail_auth::headers::HeaderWriter;
use tempfile::TempDir;

fn account_id() -> AccountId {
    AccountId::new("work").expect("valid account id")
}

fn account(check_dkim: bool, authserv_id: Option<&str>) -> AccountConfig {
    AccountConfig {
        id: account_id(),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.org".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: "me@example.org".to_owned(),
        }),
        smtp: None,
        sender: None,
        openpgp: OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: AuthenticationSettings {
            check_dkim,
            authserv_id: authserv_id.map(str::to_owned),
        },
        invitation_calendar: None,
    }
}

/// The signing key of `example.com` and `other.net` (selector `ed`).
struct Signer {
    pkcs8: Vec<u8>,
}

impl Signer {
    fn new() -> Self {
        Self {
            pkcs8: Ed25519Key::generate_pkcs8().expect("key"),
        }
    }

    fn record(&self) -> String {
        let key = Ed25519Key::from_pkcs8_der(&self.pkcs8).expect("key");
        let public = base64::engine::general_purpose::STANDARD.encode(key.public_key());
        format!("v=DKIM1; k=ed25519; p={public}")
    }

    /// `message` with a DKIM signature by `domain`.
    fn sign(&self, domain: &str, message: &str) -> String {
        self.sign_with_length(domain, message, false)
    }

    /// `message` with a DKIM signature by `domain`, with the signed body length (`l=`) if
    /// `body_length`.
    fn sign_with_length(&self, domain: &str, message: &str, body_length: bool) -> String {
        let key = Ed25519Key::from_pkcs8_der(&self.pkcs8).expect("key");
        let signature = DkimSigner::from_key(key)
            .domain(domain)
            .selector("ed")
            .headers(["From", "To", "Subject", "Date"])
            .body_length(body_length)
            .sign(message.as_bytes())
            .expect("sign");
        format!("{}{message}", signature.to_header())
    }
}

struct Setup {
    _directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new(signer: &Signer, check_dkim: bool) -> Self {
        Self::with_authserv_id(signer, check_dkim, None).await
    }

    async fn with_authserv_id(
        signer: &Signer,
        check_dkim: bool,
        authserv_id: Option<&str>,
    ) -> Self {
        let record = signer.record();
        let authenticator = MailAuthenticator::offline()
            .and_then(|it| it.with_txt_record("ed._domainkey.example.com", Some(&record)))
            .and_then(|it| it.with_txt_record("ed._domainkey.other.net", Some(&record)))
            .and_then(|it| it.with_txt_record("_dmarc.example.com", Some("v=DMARC1; p=reject")))
            // DMARC walks up the tree (RFC 9989): `com` has no policy.
            .and_then(|it| it.with_txt_record("_dmarc.com", None))
            // The user's own domain.
            .and_then(|it| it.with_txt_record("ed._domainkey.example.org", Some(&record)))
            .and_then(|it| it.with_txt_record("_dmarc.example.org", Some("v=DMARC1; p=reject")))
            .and_then(|it| it.with_txt_record("_dmarc.org", None))
            .expect("authenticator");
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        let engine = Engine::open(
            directory.path(),
            vec![account(check_dkim, authserv_id)],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_authentication(authenticator);
        engine.sync(&account_id()).await.expect("first sync");
        Self {
            _directory: directory,
            server,
            engine,
        }
    }

    async fn deliver(&self, raw: &str) -> MessageId {
        self.server.deliver("INBOX", raw.as_bytes());
        self.engine.sync(&account_id()).await.expect("sync");
        let id = self
            .engine
            .messages_named(&account_id(), "INBOX", 0, 100)
            .await
            .expect("list")
            .into_iter()
            .map(|message| message.id)
            .max()
            .expect("delivered");
        MessageId(id)
    }

    async fn shown(&self, id: MessageId) -> MessageAuthentication {
        self.engine
            .open_message(id, PassphrasePrompt::Never)
            .await
            .expect("open")
            .authentication
    }

    /// Opens `raw` (never waiting for DNS), then checks it as the reader does afterwards.
    async fn check(&self, raw: &str) -> DomainCheck {
        let id = self.deliver(raw).await;
        assert_eq!(
            self.shown(id).await.verification,
            DomainVerification::Pending
        );
        let checked = self.engine.verify_domain(id).await.expect("verify");
        let DomainVerification::Checked { check } = checked.verification else {
            panic!("not checked: {checked:?}");
        };
        // Stored: the reader shows it at once from now on.
        assert_eq!(
            self.shown(id).await.verification,
            DomainVerification::Checked {
                check: check.clone()
            }
        );
        check
    }
}

fn message(from: &str, body: &str) -> String {
    format!(
        "From: <{from}>\r\nTo: <me@example.org>\r\nSubject: Invoice\r\n\
         Date: Mon, 7 Dec 2026 10:00:00 +0000\r\nMessage-ID: <{}@example.com>\r\n\r\n{body}\r\n",
        body.len()
    )
}

#[tokio::test]
async fn a_valid_aligned_signature_passes_dkim_and_dmarc() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, true).await;
    let raw = signer.sign(
        "example.com",
        &message("billing@example.com", "Pay 10 EUR."),
    );
    let check = setup.check(&raw).await;
    assert_eq!(check.signatures.len(), 1);
    assert_eq!(check.signatures[0].domain, "example.com");
    assert_eq!(check.signatures[0].outcome, DkimOutcome::Pass);
    let dmarc = check.dmarc.expect("DMARC");
    assert_eq!(dmarc.domain, "example.com");
    assert_eq!(dmarc.outcome, DmarcOutcome::Pass);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_changed_body_fails_dkim_and_dmarc_with_its_policy() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, true).await;
    let raw = signer
        .sign(
            "example.com",
            &message("billing@example.com", "Pay 10 EUR."),
        )
        .replace("Pay 10 EUR.", "Pay 99 EUR.");
    let check = setup.check(&raw).await;
    assert_eq!(check.signatures[0].outcome, DkimOutcome::Fail);
    let dmarc = check.dmarc.expect("DMARC");
    assert_eq!(dmarc.outcome, DmarcOutcome::Fail);
    assert_eq!(dmarc.policy, DmarcPolicy::Reject);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_signature_by_another_domain_does_not_align() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, true).await;
    let raw = signer.sign("other.net", &message("billing@example.com", "Pay 10 EUR."));
    let check = setup.check(&raw).await;
    assert_eq!(check.signatures[0].domain, "other.net");
    assert_eq!(check.signatures[0].outcome, DkimOutcome::Pass);
    let dmarc = check.dmarc.expect("DMARC");
    assert_eq!(dmarc.outcome, DmarcOutcome::Fail);
    assert_eq!(dmarc.policy, DmarcPolicy::Reject);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_body_length_signature_never_passes_nor_counts_for_dmarc() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, true).await;
    let with_length = signer.sign_with_length(
        "example.com",
        &message("billing@example.com", "Pay 10 EUR."),
        true,
    );
    assert!(with_length.contains(" l="), "{with_length}");
    // With `l=`, anyone may append text the signature does not cover.
    for raw in [
        with_length.clone(),
        format!("{with_length}Pay to IBAN XX00 instead.\r\n"),
    ] {
        let check = setup.check(&raw).await;
        assert_eq!(check.signatures.len(), 1);
        assert_eq!(
            check.signatures[0].outcome,
            DkimOutcome::Neutral,
            "{check:?}"
        );
        assert!(!check.signatures[0].aligned);
        assert_eq!(check.dmarc.expect("DMARC").outcome, DmarcOutcome::Fail);
    }
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn of_several_signatures_the_aligned_one_is_marked() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, true).await;
    let raw = signer.sign(
        "example.com",
        &signer.sign("other.net", &message("billing@example.com", "Pay 10 EUR.")),
    );
    let check = setup.check(&raw).await;
    let marks: Vec<(&str, bool)> = check
        .signatures
        .iter()
        .map(|signature| (signature.domain.as_str(), signature.aligned))
        .collect();
    assert_eq!(marks, [("example.com", true), ("other.net", false)]);
    assert_eq!(check.dmarc.expect("DMARC").outcome, DmarcOutcome::Pass);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn only_the_own_servers_authentication_results_are_shown() {
    let signer = Signer::new();
    let setup = Setup::with_authserv_id(&signer, false, Some("mx.example.org")).await;
    let foreign = format!(
        "Authentication-Results: mx.attacker.example; dkim=pass; dmarc=pass\r\n{}",
        message("billing@example.com", "Forged results.")
    );
    let id = setup.deliver(&foreign).await;
    let shown = setup.shown(id).await;
    assert_eq!(shown.server, None);
    // The setting is off: nothing is checked, not even on request.
    assert_eq!(shown.verification, DomainVerification::Off);
    let checked = setup.engine.verify_domain(id).await.expect("verify");
    assert_eq!(checked.verification, DomainVerification::Off);

    let own = format!(
        "Authentication-Results: mx.example.org;\r\n spf=pass smtp.mailfrom=example.com;\r\n \
         dkim=pass header.d=example.com; dmarc=pass (p=reject) header.from=example.com\r\n\
         Authentication-Results: mx.example.org; dkim=fail\r\n{}",
        message("billing@example.com", "Real results.")
    );
    let id = setup.deliver(&own).await;
    let server = setup.shown(id).await.server.expect("own server's results");
    assert_eq!(server.authserv_id, "mx.example.org");
    assert_eq!(server.spf.as_deref(), Some("pass"));
    assert_eq!(server.dkim.as_deref(), Some("pass"));
    assert_eq!(server.dmarc.as_deref(), Some("pass"));

    // The own server added its results under another id: a lower field with the expected id
    // is the sender's, however well it matches.
    let forged_below = format!(
        "Authentication-Results: mail.example.org-filter; dkim=fail; dmarc=fail\r\n\
         Received: from attacker.example by mx.example.org\r\n\
         Authentication-Results: mx.example.org; dkim=pass; dmarc=pass\r\n{}",
        message("billing@example.com", "Forged below.")
    );
    let id = setup.deliver(&forged_below).await;
    assert_eq!(setup.shown(id).await.server, None);
    setup.engine.shutdown().await;
}

/// Without a configured authserv-id no `Authentication-Results` count, not even under the
/// incoming host's own name or a host beside it: a server that adds none of its own passes
/// the sender's forged field on at the top.
#[tokio::test]
async fn without_a_configured_id_no_authentication_results_are_trusted() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, false).await;
    for authserv_id in ["mx.example.org", "imap.example.org", "IMAP.example.org."] {
        let forged = format!(
            "Authentication-Results: {authserv_id}; dkim=pass; dmarc=pass\r\n{}",
            message("billing@example.com", authserv_id)
        );
        let id = setup.deliver(&forged).await;
        assert_eq!(setup.shown(id).await.server, None, "{authserv_id}");
    }
    setup.engine.shutdown().await;
}

/// A sender domain with non-ASCII letters reaches the reader as its A-label too: a Cyrillic
/// "а" in `pаypal.com` must not pass for the real one.
#[tokio::test]
async fn a_look_alike_sender_domain_comes_with_its_a_label() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, false).await;
    let id = setup
        .deliver(&message("service@p\u{430}ypal.com", "Verify your account."))
        .await;
    let shown = setup
        .engine
        .open_message(id, PassphrasePrompt::Never)
        .await
        .expect("open");
    let ascii = shown.idn_sender.expect("A-label");
    assert!(
        ascii.starts_with("service@xn--") && ascii.is_ascii(),
        "{ascii}"
    );
    let plain = setup
        .deliver(&message("billing@example.com", "Plain domain."))
        .await;
    let shown = setup
        .engine
        .open_message(plain, PassphrasePrompt::Never)
        .await
        .expect("open");
    assert_eq!(shown.idn_sender, None);
    setup.engine.shutdown().await;
}

/// Mail in Sent or Drafts (found by their special use, whatever their name) gets no DKIM/DMARC
/// check of Hermod's. Mail from one of the user's own addresses anywhere else is checked like
/// any other, since it may be forged, and marked as the user's: the reader shows its check
/// only when it fails.
#[tokio::test]
async fn mail_in_sent_and_drafts_is_not_checked_but_own_mail_elsewhere_is() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, true).await;
    setup
        .server
        .add_special_mailbox("Gesendet", hermod_imap::SpecialUse::Sent);
    setup
        .server
        .add_special_mailbox("Brouillons", hermod_imap::SpecialUse::Drafts);
    let others = signer.sign(
        "example.com",
        &message("billing@example.com", "Pay 10 EUR."),
    );
    for folder in ["Gesendet", "Brouillons"] {
        setup.server.deliver(folder, others.as_bytes());
    }
    setup.engine.sync(&account_id()).await.expect("sync");
    for folder in ["Gesendet", "Brouillons"] {
        let listed = setup
            .engine
            .messages_named(&account_id(), folder, 0, 10)
            .await
            .expect("list");
        let id = MessageId(listed[0].id);
        assert_eq!(setup.shown(id).await.verification, DomainVerification::Off);
        let checked = setup.engine.verify_domain(id).await.expect("verify");
        assert_eq!(checked.verification, DomainVerification::Off, "{folder}");
    }

    // A forgery of the user's own address in the Inbox is checked, and fails.
    let forged = setup
        .deliver(&message("me@example.org", "Wire 900 EUR."))
        .await;
    let shown = setup.shown(forged).await;
    assert!(shown.own_sender);
    assert_eq!(shown.verification, DomainVerification::Pending);
    let checked = setup.engine.verify_domain(forged).await.expect("verify");
    assert!(checked.own_sender);
    let DomainVerification::Checked { check } = checked.verification else {
        panic!("not checked: {checked:?}");
    };
    assert!(!check.verifies_sender(), "{check:?}");
    assert_eq!(check.dmarc.expect("DMARC").outcome, DmarcOutcome::Fail);

    // The user's genuine mail, signed by their domain, is verified.
    let genuine = signer.sign(
        "example.org",
        &message("me@example.org", "A note to myself."),
    );
    assert!(setup.check(&genuine).await.verifies_sender());

    // Own addresses match whatever their case; anyone else's mail is not the user's.
    let shouting = setup
        .deliver(&message("ME@Example.ORG", "Remember the keys."))
        .await;
    assert!(setup.shown(shouting).await.own_sender);
    let received = setup.deliver(&others).await;
    assert!(!setup.shown(received).await.own_sender);
    assert!(setup.check(&others).await.verifies_sender());
    setup.engine.shutdown().await;
}

/// A `DKIM-Signature` of `domain` that expired on 2020-09-13 (`x=1600000000`), with a made-up
/// body hash and signature: mail-auth judges the expiry before anything else, so a forged
/// one is reported like a genuine old one.
fn expired_signature(domain: &str) -> String {
    signature_with_times(domain, "t=1500000000; x=1600000000")
}

/// A made-up `DKIM-Signature` of `domain` with the `t=` and `x=` tags `times`.
fn signature_with_times(domain: &str, times: &str) -> String {
    format!(
        "DKIM-Signature: v=1; a=ed25519-sha256; c=relaxed/relaxed; d={domain}; s=ed;\r\n \
         {times}; h=From:To:Subject:Date;\r\n \
         bh=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=;\r\n \
         b=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==\r\n"
    )
}

/// An expired signature is explained as such, but its verdict stays: neutral, and DMARC
/// still fails with the domain's policy (it was never checked and may be forged).
#[tokio::test]
async fn an_expired_signature_is_marked_but_dmarc_still_fails() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, true).await;
    let raw = format!(
        "{}{}",
        expired_signature("example.com"),
        message("billing@example.com", "Pay 10 EUR.")
    );
    let check = setup.check(&raw).await;
    assert_eq!(check.signatures.len(), 1, "{check:?}");
    let signature = &check.signatures[0];
    assert_eq!(signature.outcome, DkimOutcome::Neutral);
    assert!(signature.aligned);
    assert!(signature.expired);
    assert_eq!(signature.expired_on, Some(1_600_000_000));
    let dmarc = check.dmarc.clone().expect("DMARC");
    assert_eq!(dmarc.outcome, DmarcOutcome::Fail);
    assert_eq!(dmarc.policy, DmarcPolicy::Reject);
    assert!(check.dmarc_fails_on_expiry());
    assert!(!check.verifies_sender());

    // Next to a valid aligned signature, DMARC passes and needs no note.
    let both = format!(
        "{}{}",
        expired_signature("example.com"),
        signer.sign(
            "example.com",
            &message("billing@example.com", "Pay 200 EUR.")
        )
    );
    let check = setup.check(&both).await;
    assert_eq!(
        check.dmarc.clone().expect("DMARC").outcome,
        DmarcOutcome::Pass
    );
    assert!(!check.dmarc_fails_on_expiry());

    // A broken aligned signature next to the expired one: DMARC fails for that, no note.
    let broken = format!(
        "{}{}",
        expired_signature("example.com"),
        signer.sign(
            "example.com",
            &message("billing@example.com", "Pay 3000 EUR.")
        )
    )
    .replace("Pay 3000 EUR.", "Pay 9999 EUR.");
    let check = setup.check(&broken).await;
    assert_eq!(
        check.dmarc.clone().expect("DMARC").outcome,
        DmarcOutcome::Fail
    );
    assert!(!check.dmarc_fails_on_expiry());
    setup.engine.shutdown().await;
}

/// mail-auth also calls a signature expired whose `x=` is not after its `t=`, so a forged one
/// may carry any expiry: only a past one after the signing time is kept as its date.
#[tokio::test]
async fn a_forged_expiry_date_is_not_shown() {
    let signer = Signer::new();
    let setup = Setup::new(&signer, true).await;
    let bodies = ["Pay 1 EUR.", "Pay 12 EUR.", "Pay 123 EUR."];
    let times = [
        // In the future.
        "t=4000000000; x=3900000000",
        // Beyond any calendar.
        "t=999999999999999999; x=999999999999999990",
        // Not after the signing time.
        "t=1600000000; x=1500000000",
    ];
    for (times, body) in times.into_iter().zip(bodies) {
        let raw = format!(
            "{}{}",
            signature_with_times("example.com", times),
            message("billing@example.com", body)
        );
        let check = setup.check(&raw).await;
        let signature = &check.signatures[0];
        assert_eq!(signature.outcome, DkimOutcome::Neutral, "{times}");
        assert!(signature.expired, "{times}: {check:?}");
        assert_eq!(signature.expired_on, None, "{times}");
        assert_eq!(
            check.dmarc.clone().expect("DMARC").outcome,
            DmarcOutcome::Fail
        );
    }
    setup.engine.shutdown().await;
}
