//! S/MIME end to end: compose, sign and encrypt, send through the fake server, fetch it back,
//! verify and decrypt, with real gpgsm and the fictional test PKI of hermod-gpg's fixtures, in a
//! throwaway `GNUPGHOME` (never the user's keybox; its agent is stopped on drop). Skipped when
//! gpgsm is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, Error, GpgBackend,
    GpgsmBackend, ImapServer, Incoming, MessageId, OpenPgpSettings, PassphrasePrompt, Protection,
    ProtectionScheme, SchemeChoice, SendOptions, Sender, SmimeSettings, SmtpServer,
};
use hermod_gpg::CryptoBackend;
use hermod_imap::SpecialUse;
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::{
    CertificateChain, DisplayMessage, EncryptionSummary, RecipientKeyState, RemoteImageLoad,
    RevocationStatus, SignatureLevel,
};
use tempfile::TempDir;

const OWNER: &str = "owner@example.invalid";
const ALICE: &str = "alice@example.invalid";
const MALLORY: &str = "mallory@example.invalid";
const SECRET: &str = "ZEBRA-42 is the secret";

const SIGN: Protection = Protection {
    scheme: ProtectionScheme::Smime,
    sign: true,
    encrypt: false,
};
const ENCRYPT: Protection = Protection {
    scheme: ProtectionScheme::Smime,
    sign: false,
    encrypt: true,
};
const SIGN_AND_ENCRYPT: Protection = Protection {
    scheme: ProtectionScheme::Smime,
    sign: true,
    encrypt: true,
};

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../gpg/tests/fixtures/smime");
    std::fs::read(path.join(name)).expect("fixture")
}

/// A temporary `GnuPG` home with the test root trusted and the owner's PKCS#12 imported; its
/// pinentry answers with the fixtures' passphrase. Daemons stopped on drop.
struct Home {
    gpgsm: PathBuf,
    directory: hermod_gpg::testing::TestHome,
}

impl Home {
    async fn new() -> Option<Self> {
        let home = Self::without_own_certificate().await?;
        home.import_own_certificate().await;
        Some(home)
    }

    /// The test root trusted, but no certificate of the owner.
    async fn without_own_certificate() -> Option<Self> {
        let gpgsm = hermod_gpg::find_gpgsm(None, &hermod_gpg::SystemEnvironment)?;
        let directory = hermod_gpg::testing::TestHome::answering("hs", "hermod-test");
        let home = Self { gpgsm, directory };
        let root = home.backend().import(&fixture("root.pem")).await.ok()?;
        let trustlist = format!("{} S\n", root.fingerprints[0]);
        std::fs::write(home.path().join("trustlist.txt"), trustlist).expect("trustlist");
        home.import("intermediate.pem").await;
        Some(home)
    }

    async fn import_own_certificate(&self) {
        self.backend()
            .import_pkcs12(&fixture("owner.p12"), PassphrasePrompt::Allow)
            .await
            .expect("PKCS#12 import");
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn backend(&self) -> GpgsmBackend {
        GpgsmBackend::discover(Some(&self.gpgsm), Some(self.path().to_path_buf()))
            .expect("gpgsm backend")
    }

    /// Imports a certificate fixture; returns its fingerprint.
    async fn import(&self, name: &str) -> String {
        let summary = self.backend().import(&fixture(name)).await.expect("import");
        summary.fingerprints[0].clone()
    }

    fn gpgconf(&self, arguments: &[&str]) {
        let _ = Command::new(self.gpgsm.with_file_name("gpgconf"))
            .arg("--homedir")
            .arg(self.path())
            .args(arguments)
            .status();
    }

    fn delete(&self, fingerprint: &str) {
        let status = Command::new(&self.gpgsm)
            .arg("--homedir")
            .arg(self.path())
            .args(["--batch", "--yes", "--pinentry-mode", "error"])
            .args(["--delete-keys", fingerprint])
            .status()
            .expect("gpgsm runs");
        assert!(status.success());
    }
}

fn account_id() -> AccountId {
    AccountId::new("work").expect("valid account id")
}

fn account() -> AccountConfig {
    AccountConfig {
        id: account_id(),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.invalid".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: OWNER.to_owned(),
        }),
        smtp: Some(SmtpServer {
            host: "smtp.example.invalid".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: OWNER.to_owned(),
        }),
        sender: Some(Sender {
            name: Some("Owner".to_owned()),
            email: OWNER.to_owned(),
        }),
        openpgp: OpenPgpSettings::default(),
        smime: SmimeSettings {
            preferred: true,
            ..SmimeSettings::default()
        },
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
    }
}

struct Setup {
    directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
    home: Home,
}

impl Setup {
    async fn new() -> Option<Self> {
        Self::with_openpgp(None).await
    }

    /// `None` (test skipped) without gpgsm.
    async fn with_openpgp(openpgp: Option<GpgBackend>) -> Option<Self> {
        Self::with_home(Home::new().await?, openpgp).await
    }

    async fn with_home(home: Home, openpgp: Option<GpgBackend>) -> Option<Self> {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_special_mailbox("Sent", SpecialUse::Sent);
        let mut engine = Engine::open(
            directory.path(),
            vec![account()],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_smime(home.backend());
        if let Some(openpgp) = openpgp {
            engine = engine.with_crypto(openpgp);
        }
        engine.sync(&account_id()).await.expect("first sync");
        Some(Self {
            directory,
            server,
            engine,
            home,
        })
    }

    async fn send(&self, draft: Draft, protection: Protection) -> Result<(), Error> {
        let options = SendOptions {
            protection,
            ..SendOptions::default()
        };
        self.engine.send(&account_id(), draft, options).await?;
        self.engine.sync(&account_id()).await.expect("sync");
        Ok(())
    }

    fn last_sent(&self) -> String {
        let sent = self.server.sent_mail();
        sent.last().expect("sent mail").raw.clone()
    }

    async fn deliver(&self, raw: &[u8]) -> MessageId {
        self.server.deliver("INBOX", raw);
        self.engine.sync(&account_id()).await.expect("sync");
        self.engine
            .messages_named(&account_id(), "INBOX", 0, 100)
            .await
            .expect("list")
            .into_iter()
            .map(|message| MessageId(message.id))
            .max_by_key(|id| id.0)
            .expect("delivered message")
    }

    /// Delivers `raw` to INBOX and opens it as the reader does (never asking).
    async fn receive(&self, raw: &[u8]) -> DisplayMessage {
        let id = self.deliver(raw).await;
        self.open(id, PassphrasePrompt::Never).await
    }

    async fn open(&self, id: MessageId, prompt: PassphrasePrompt) -> DisplayMessage {
        self.engine
            .open_message(id, prompt)
            .await
            .expect("open message")
    }

    async fn sent_folder_count(&self) -> usize {
        self.engine
            .messages_named(&account_id(), "Sent", 0, 100)
            .await
            .expect("Sent")
            .len()
    }

    async fn state_of(&self, address: &str) -> RecipientKeyState {
        let keys = self
            .engine
            .recipient_keys(
                &account_id(),
                ProtectionScheme::Smime,
                &[address.to_owned()],
            )
            .await
            .expect("recipient keys");
        keys[0].state.clone()
    }

    /// Whether any file of the data directory (index, WAL, blobs) contains `marker`.
    fn on_disk(&self, marker: &str) -> bool {
        files(self.directory.path()).into_iter().any(|file| {
            std::fs::read(&file).is_ok_and(|bytes| {
                bytes
                    .windows(marker.len())
                    .any(|window| window == marker.as_bytes())
            })
        })
    }
}

fn files(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).expect("read dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.push(path);
        }
    }
    found
}

fn draft(to: &[&str], bcc: &[&str], body: &str) -> Draft {
    let mailboxes = |addresses: &[&str]| -> Vec<Mailbox> {
        addresses
            .iter()
            .map(|address| Mailbox {
                name: None,
                email: (*address).to_owned(),
            })
            .collect()
    };
    Draft {
        to: mailboxes(to),
        bcc: mailboxes(bcc),
        subject: "Quarterly numbers".to_owned(),
        body_markdown: body.to_owned(),
        ..Draft::default()
    }
}

#[tokio::test]
async fn a_signed_message_verifies_and_tampering_breaks_it() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .send(draft(&[ALICE], &[], "Signed by the owner.\n"), SIGN)
        .await
        .expect("send");
    let sent = setup.last_sent();
    assert!(sent.contains("application/pkcs7-signature"), "{sent}");
    assert!(sent.contains("micalg=\"sha-256\""), "{sent}");

    let shown = setup.receive(sent.as_bytes()).await;
    let signature = shown.security.signature.expect("signature");
    assert_eq!(signature.scheme, ProtectionScheme::Smime);
    assert_eq!(
        signature.level,
        SignatureLevel::Verified,
        "{}",
        signature.reason
    );
    assert_eq!(signature.sender.as_deref(), Some(OWNER));
    let certificate = signature.certificate.expect("certificate status");
    assert_eq!(certificate.chain, CertificateChain::Trusted);
    assert_eq!(certificate.revocation, RevocationStatus::Off);
    assert!(
        certificate
            .issuer
            .is_some_and(|issuer| issuer.contains("Intermediate"))
    );
    assert!(shown.body_text.contains("Signed by the owner."));

    let tampered = sent.replace("Signed by the owner.", "Signed by the 0wner.");
    let shown = setup.receive(tampered.as_bytes()).await;
    let signature = shown.security.signature.expect("signature");
    assert_eq!(
        signature.level,
        SignatureLevel::Invalid,
        "{}",
        signature.reason
    );
}

#[tokio::test]
async fn sign_and_encrypt_round_trips_without_plaintext_on_disk() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup.home.import("alice.pem").await;
    setup
        .send(draft(&[ALICE], &[], SECRET), SIGN_AND_ENCRYPT)
        .await
        .expect("send");
    let sent = setup.last_sent();
    assert!(sent.contains("smime-type=\"enveloped-data\""), "{sent}");
    assert!(!sent.contains("ZEBRA"));

    // The owner reads the copy (encrypted to the owner too).
    let shown = setup.receive(sent.as_bytes()).await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    assert_eq!(
        shown.security.encryption_scheme,
        Some(ProtectionScheme::Smime)
    );
    let signature = shown.security.signature.expect("inner signature");
    assert_eq!(
        signature.level,
        SignatureLevel::Verified,
        "{}",
        signature.reason
    );
    assert!(shown.body_text.contains("ZEBRA-42"), "{}", shown.body_text);
    assert!(!setup.on_disk("ZEBRA-42"));
    // The recipient's certificate is pinned once used.
    assert!(matches!(
        setup.state_of(ALICE).await,
        RecipientKeyState::Ready { .. }
    ));

    let only_encrypted = draft(&[ALICE], &[], "Encrypted only, ZEBRA-43.\n");
    setup.send(only_encrypted, ENCRYPT).await.expect("send");
    let shown = setup.receive(setup.last_sent().as_bytes()).await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    assert_eq!(shown.security.signature, None);
    assert!(!setup.on_disk("ZEBRA-43"));
}

#[tokio::test]
async fn bcc_recipients_get_their_own_copy() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup.home.import("alice.pem").await;
    setup.home.import("wrong-email.pem").await;
    setup
        .send(draft(&[ALICE], &[MALLORY], SECRET), SIGN_AND_ENCRYPT)
        .await
        .expect("send");
    let sent = setup.server.sent_mail();
    assert_eq!(sent.len(), 2);
    let (visible, hidden) = (&sent[0], &sent[1]);
    assert_eq!(visible.recipients, vec![ALICE.to_owned()]);
    assert_eq!(hidden.recipients, vec![MALLORY.to_owned()]);
    for copy in [visible, hidden] {
        assert!(!copy.raw.contains("mallory"), "{}", copy.raw);
        // A header line: the base64 of the encrypted body holds "Bcc" now and then.
        assert!(
            !copy
                .raw
                .lines()
                .any(|line| line.to_ascii_lowercase().starts_with("bcc:")),
            "{}",
            copy.raw
        );
    }
    let message_id = |raw: &str| {
        raw.lines()
            .find(|line| line.starts_with("Message-ID:"))
            .map(str::to_owned)
    };
    assert_eq!(message_id(&visible.raw), message_id(&hidden.raw));
    // Each copy is encrypted to its recipients and the owner only.
    let enveloped = |raw: &str| {
        hermod_mime::security_structure(raw.as_bytes())
            .wrapped
            .expect("enveloped")
            .data
    };
    for copy in [visible, hidden] {
        let decrypted = setup
            .home
            .backend()
            .decrypt(&enveloped(&copy.raw), PassphrasePrompt::Never)
            .await
            .expect("owner decrypts");
        assert_eq!(
            decrypted.encrypted_to.len(),
            2,
            "{:?}",
            decrypted.encrypted_to
        );
    }
    // Sent keeps one copy: the one for the visible recipients.
    assert_eq!(setup.sent_folder_count().await, 1);
}

#[tokio::test]
async fn signatures_from_other_clients_get_honest_verdicts() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let verdict = |shown: DisplayMessage| shown.security.signature.expect("signature");

    let good = verdict(setup.receive(&fixture("alice-signed.eml")).await);
    assert_eq!(good.level, SignatureLevel::Verified, "{}", good.reason);
    // Its certificate came with the signature and is pinned for Alice now.
    assert!(matches!(
        setup.state_of(ALICE).await,
        RecipientKeyState::Ready { .. }
    ));

    let x_form = String::from_utf8(fixture("alice-signed.eml"))
        .expect("ASCII")
        .replace(
            "application/pkcs7-signature",
            "application/x-pkcs7-signature",
        );
    let x_form = verdict(setup.receive(x_form.as_bytes()).await);
    assert_eq!(x_form.level, SignatureLevel::Verified, "{}", x_form.reason);

    let wrong_email = verdict(setup.receive(&fixture("wrong-email.eml")).await);
    assert_eq!(wrong_email.level, SignatureLevel::Warning);
    assert!(
        wrong_email.reason.contains("sender"),
        "{}",
        wrong_email.reason
    );

    let untrusted = verdict(setup.receive(&fixture("untrusted-ca.eml")).await);
    assert_eq!(
        untrusted.level,
        SignatureLevel::Warning,
        "{}",
        untrusted.reason
    );
    let chain = |summary: &hermod_protocol::SignatureSummary| {
        summary.certificate.as_ref().expect("certificate").chain
    };
    assert_eq!(chain(&untrusted), CertificateChain::Untrusted);

    let expired = verdict(setup.receive(&fixture("expired.eml")).await);
    assert_eq!(expired.level, SignatureLevel::Warning, "{}", expired.reason);
    assert_eq!(chain(&expired), CertificateChain::Expired);

    let opaque = setup.receive(&fixture("opaque-signed.eml")).await;
    assert!(
        opaque.body_text.contains("a fictional signed test message"),
        "{}",
        opaque.body_text
    );
    let opaque = verdict(opaque);
    assert_eq!(opaque.level, SignatureLevel::Verified, "{}", opaque.reason);
}

#[tokio::test]
async fn decrypts_mail_encrypted_by_openssl() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    for (name, without_integrity) in [
        ("openssl-enveloped.eml", true),
        ("openssl-authenveloped.eml", false),
    ] {
        let id = setup.deliver(&fixture(name)).await;
        let shown = setup.open(id, PassphrasePrompt::Allow).await;
        let locked = matches!(&shown.security.encryption, EncryptionSummary::Locked { reason, .. }
            if reason.contains("could not be decrypted"));
        if !without_integrity && locked && !ksba_must_read_openssl_gcm() {
            // An older libksba may fail to read OpenSSL's AES-GCM parameters.
            continue;
        }
        assert_eq!(
            shown.security.encryption,
            EncryptionSummary::Decrypted,
            "{name}"
        );
        assert_eq!(
            shown.security.without_integrity, without_integrity,
            "{name}"
        );
        assert!(shown.body_text.contains("fictional encrypted"), "{name}");
    }
}

/// Whether gpgsm's libksba is one (1.9 or later) that must read OpenSSL's AES-GCM
/// `AuthEnvelopedData`: 1.9.2 (macOS) reads it, 1.8.0 (Fedora 45) fails with "error getting IV:
/// Buffer too short", and Hermod shows the message as locked; what older ones read differs from
/// version to version.
fn ksba_must_read_openssl_gcm() -> bool {
    let Some(gpgsm) = hermod_gpg::find_gpgsm(None, &hermod_gpg::SystemEnvironment) else {
        return false;
    };
    let output = Command::new(gpgsm)
        .arg("--version")
        .output()
        .expect("gpgsm --version");
    let version = String::from_utf8_lossy(&output.stdout);
    let Some(ksba) = version
        .lines()
        .find_map(|line| line.strip_prefix("libksba "))
    else {
        return false;
    };
    let mut parts = ksba
        .trim()
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (1, 9)
}

/// `EnvelopedData` has no integrity protection: someone on the way can change the plaintext
/// blindly (CBC gadgets) to make HTML send it out (EFAIL). Its content is text only: no HTML,
/// and no remote images, not even on request.
#[tokio::test]
async fn enveloped_data_without_integrity_is_shown_as_text_only() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let entity = "Content-Type: text/html; charset=utf-8\r\n\r\n\
     <p>HTML-SECRET</p><img src=\"https://203.0.113.7/beacon.png\" alt=\"x\">\r\n";
    let raw = enveloped(&setup, entity);
    let id = setup.deliver(raw.as_bytes()).await;
    let shown = setup.open(id, PassphrasePrompt::Allow).await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    assert!(shown.security.without_integrity);
    assert_eq!(shown.sanitized_html, None);
    assert!(
        shown.body_text.contains("HTML-SECRET"),
        "{}",
        shown.body_text
    );
    let loaded = setup
        .engine
        .load_remote_images(MessageId(shown.id), RemoteImageLoad::Once)
        .await
        .expect("load");
    assert_eq!(loaded.sanitized_html, None);
    assert_eq!(loaded.remote_images.shown, 0);
}

/// A mail from Alice to the owner with `entity` in `EnvelopedData`, as gpgsm encrypts.
fn enveloped(setup: &Setup, entity: &str) -> String {
    let output = Command::new(&setup.home.gpgsm)
        .arg("--homedir")
        .arg(setup.home.path())
        .args(["--batch", "--no-tty", "--pinentry-mode", "error"])
        .args(["--recipient", OWNER, "--encrypt", "--output", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write as _;
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(entity.as_bytes())?;
            child.wait_with_output()
        })
        .expect("gpgsm encrypts");
    assert!(output.status.success());
    let body = String::from_utf8(hermod_mime::smime_enveloped_body(&output.stdout)).expect("ASCII");
    format!("From: <{ALICE}>\r\nTo: <{OWNER}>\r\nSubject: CBC\r\nMIME-Version: 1.0\r\n{body}")
}

/// Nor does content without integrity offer attachments: a CBC gadget could build a part
/// of its own (an HTML file that sends the plaintext out when opened).
#[tokio::test]
async fn enveloped_data_without_integrity_offers_no_attachments() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let entity = "Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
     --b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nTEXT-SECRET\r\n\
     --b\r\nContent-Type: text/html\r\nContent-Disposition: attachment; filename=\"x.html\"\r\n\r\n\
     <img src=\"https://203.0.113.7/beacon.png\">\r\n--b--\r\n";
    let id = setup.deliver(enveloped(&setup, entity).as_bytes()).await;
    let shown = setup.open(id, PassphrasePrompt::Allow).await;
    assert!(shown.security.without_integrity);
    assert!(
        shown.body_text.contains("TEXT-SECRET"),
        "{}",
        shown.body_text
    );
    assert_eq!(shown.attachments, []);
    for part in 0..8 {
        assert!(
            setup
                .engine
                .attachment(id, part, PassphrasePrompt::Allow)
                .await
                .is_err(),
            "part {part}"
        );
    }
    let all = setup
        .engine
        .attachments(id, PassphrasePrompt::Allow)
        .await
        .expect("attachments");
    assert_eq!(all.len(), 0);
}

#[tokio::test]
async fn the_passphrase_is_only_asked_for_on_request() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .send(draft(&[OWNER], &[], "To myself.\n"), ENCRYPT)
        .await
        .expect("send");
    // The agent forgets the cached passphrase.
    setup.home.gpgconf(&["--kill", "gpg-agent"]);
    let id = setup.deliver(setup.last_sent().as_bytes()).await;
    let shown = setup.open(id, PassphrasePrompt::Never).await;
    assert_eq!(
        shown.security.encryption,
        EncryptionSummary::Locked {
            reason: "It is encrypted to your key, whose passphrase is needed to decrypt it."
                .to_owned(),
            needs_passphrase: true,
        }
    );
    assert_eq!(shown.body_text, "");
    let shown = setup.open(id, PassphrasePrompt::Allow).await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    assert!(shown.body_text.contains("To myself."));
}

/// Checking a file stores nothing: a good signature in it pins no certificate, so a later
/// certificate of the signer is no key change.
#[tokio::test]
async fn checking_a_file_pins_no_certificate() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let checked = setup
        .engine
        .check_message(&fixture("alice-signed.eml"), Some(&account_id()))
        .await
        .expect("check");
    let signature = checked.signature.expect("signature");
    assert_eq!(
        signature.level,
        SignatureLevel::Verified,
        "{}",
        signature.reason
    );
    setup
        .home
        .delete(&signature.fingerprint.expect("signer fingerprint"));
    let renewed = setup.home.import("alice-renewed.pem").await;
    let RecipientKeyState::Ready { key } = setup.state_of(ALICE).await else {
        panic!("expected the renewed certificate without a key change");
    };
    assert_eq!(key.fingerprint, renewed);
}

#[tokio::test]
async fn a_changed_certificate_blocks_sending_until_confirmed() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let old = setup.home.import("alice.pem").await;
    setup
        .send(draft(&[ALICE], &[], "First.\n"), ENCRYPT)
        .await
        .expect("send");
    // Alice's old certificate is gone, a new one is there.
    setup.home.delete(&old);
    let new = setup.home.import("alice-renewed.pem").await;
    let RecipientKeyState::Changed {
        pinned, candidate, ..
    } = setup.state_of(ALICE).await
    else {
        panic!("expected a changed certificate");
    };
    assert_eq!(pinned, old);
    assert_eq!(candidate.fingerprint, new);
    let refused = setup.send(draft(&[ALICE], &[], "Second.\n"), ENCRYPT).await;
    assert!(
        matches!(refused, Err(Error::RecipientKeys(_))),
        "{refused:?}"
    );
    assert_eq!(setup.server.sent_mail().len(), 1);

    setup
        .engine
        .pin_recipient_key(ProtectionScheme::Smime, ALICE, &new)
        .await
        .expect("confirm");
    setup
        .send(draft(&[ALICE], &[], "Second.\n"), ENCRYPT)
        .await
        .expect("send after confirming");
    assert_eq!(setup.server.sent_mail().len(), 2);
}

#[tokio::test]
async fn a_certificate_of_an_untrusted_ca_is_no_recipient() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup.home.import("rogue-alice.pem").await;
    assert_eq!(setup.state_of(ALICE).await, RecipientKeyState::Missing);
}

impl Home {
    /// Trusts the second test CA (of the certificates with an address in the subject only).
    async fn trust_second_ca(&self) {
        let root = self.import("crl-root.pem").await;
        let trustlist =
            std::fs::read_to_string(self.path().join("trustlist.txt")).expect("trustlist");
        std::fs::write(
            self.path().join("trustlist.txt"),
            format!("{trustlist}{root} S\n"),
        )
        .expect("trustlist");
    }
}

#[tokio::test]
async fn an_address_in_the_common_name_is_not_the_signers_address() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup.home.trust_second_ca().await;
    let verdict = |shown: DisplayMessage| shown.security.signature.expect("signature");

    let common_name = verdict(setup.receive(&fixture("cn-only.eml")).await);
    assert_eq!(
        common_name.level,
        SignatureLevel::Warning,
        "{}",
        common_name.reason
    );
    assert!(
        common_name.reason.contains("sender"),
        "{}",
        common_name.reason
    );
    // RFC 8550: the emailAddress attribute of the subject is an address of the certificate.
    let email_attribute = verdict(setup.receive(&fixture("dn-email.eml")).await);
    assert_eq!(
        email_attribute.level,
        SignatureLevel::Verified,
        "{}",
        email_attribute.reason
    );
}

/// A gpg home with one `OpenPGP` key for `address` (no passphrase); stopped on drop.
struct GpgHome {
    gpg: PathBuf,
    directory: hermod_gpg::testing::TestHome,
}

impl GpgHome {
    fn new(address: &str) -> Option<Self> {
        let gpg = hermod_gpg::find_gpg(None, &hermod_gpg::SystemEnvironment)?;
        let directory = hermod_gpg::testing::TestHome::new("hg");
        let home = Self { gpg, directory };
        home.generate(address);
        Some(home)
    }

    /// Makes a key (with its secret key) for `address`.
    fn generate(&self, address: &str) {
        let status = Command::new(&self.gpg)
            .arg("--homedir")
            .arg(self.directory.path())
            .args(["--batch", "--passphrase", "", "--pinentry-mode", "loopback"])
            .args(["--quick-gen-key", address, "default", "default", "never"])
            .status()
            .expect("gpg runs");
        assert!(status.success());
    }

    fn backend(&self) -> GpgBackend {
        GpgBackend::discover(Some(&self.gpg), Some(self.directory.path().to_path_buf()))
            .expect("gpg backend")
    }
}

/// The scheme follows the recipients' keys; the user may switch, and is asked about mixed
/// recipients, only while both schemes are usable (an own key, or a key of every recipient).
#[tokio::test]
async fn mixed_recipients_make_the_user_choose_the_scheme() {
    const BOB: &str = "bob@example.invalid";
    let Some(gpg_home) = GpgHome::new(BOB) else {
        return;
    };
    let Some(setup) = Setup::with_openpgp(Some(gpg_home.backend())).await else {
        return;
    };
    setup.home.import("alice.pem").await;
    let choice = |addresses: &[&str]| {
        let addresses: Vec<String> = addresses.iter().map(|&a| a.to_owned()).collect();
        let engine = &setup.engine;
        async move {
            engine
                .scheme_choice(&account_id(), &addresses)
                .await
                .expect("choice")
        }
    };
    let use_scheme = |scheme, automatic, switchable| SchemeChoice::Use {
        scheme,
        automatic,
        switchable,
    };
    // No own OpenPGP key yet: OpenPGP is usable only when every recipient has a key.
    assert_eq!(
        choice(&[ALICE, BOB]).await,
        use_scheme(ProtectionScheme::Smime, true, false)
    );
    assert_eq!(
        choice(&[BOB]).await,
        use_scheme(ProtectionScheme::OpenPgp, true, true)
    );
    assert_eq!(
        choice(&[ALICE]).await,
        use_scheme(ProtectionScheme::Smime, true, false)
    );
    assert_eq!(
        choice(&["nobody@example.invalid"]).await,
        use_scheme(ProtectionScheme::Smime, true, false)
    );

    gpg_home.generate(OWNER);
    assert_eq!(
        choice(&[ALICE, BOB]).await,
        SchemeChoice::Ask {
            openpgp_only: vec![BOB.to_owned()],
            smime_only: vec![ALICE.to_owned()],
        }
    );
    // Nobody with a key: the account's preference, and the user may switch.
    assert_eq!(
        choice(&["nobody@example.invalid"]).await,
        use_scheme(ProtectionScheme::Smime, false, true)
    );
}

/// Without an own certificate, mail can be encrypted to the recipients' certificates only
/// (the owner cannot read it, not even in Sent); signing still needs the own certificate.
#[tokio::test]
async fn mail_is_encrypted_to_the_recipients_only_without_an_own_certificate() {
    let Some(home) = Home::without_own_certificate().await else {
        return;
    };
    let Some(setup) = Setup::with_home(home, None).await else {
        return;
    };
    setup.home.import("alice.pem").await;
    let crypto = setup
        .engine
        .sender_crypto(&account_id(), ProtectionScheme::Smime)
        .await
        .expect("sender crypto");
    assert!(crypto.no_own_key && crypto.problem.is_some(), "{crypto:?}");
    assert!(
        setup
            .send(draft(&[ALICE], &[], SECRET), SIGN_AND_ENCRYPT)
            .await
            .is_err(),
        "signing needs an own certificate"
    );
    setup
        .send(draft(&[ALICE], &[], SECRET), ENCRYPT)
        .await
        .expect("send");
    let sent = setup.last_sent();
    assert!(sent.contains("smime-type=\"enveloped-data\""), "{sent}");
    assert!(!sent.contains("ZEBRA"));

    // Even with the owner's certificate (and its passphrase) here now, the message stays
    // closed: it was not encrypted to the owner.
    setup.home.import_own_certificate().await;
    let id = setup.deliver(sent.as_bytes()).await;
    let shown = setup.open(id, PassphrasePrompt::Allow).await;
    assert!(
        matches!(shown.security.encryption, EncryptionSummary::Locked { .. }),
        "{:?}",
        shown.security.encryption
    );
    assert!(!shown.body_text.contains("ZEBRA"));
}

#[tokio::test]
async fn protected_headers_round_trip_and_a_forged_from_is_flagged() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .send(draft(&[ALICE], &[], "Signed headers.\n"), SIGN)
        .await
        .expect("send");
    let sent = setup.last_sent();
    assert!(sent.contains("hp=\"clear\""), "{sent}");
    let shown = setup.receive(sent.as_bytes()).await;
    let protection = shown.header_protection.expect("protected headers");
    assert!(protection.signed && !protection.encrypted);
    assert_eq!(protection.from_mismatch, None);

    let forged = outer_header(&sent, "From", &format!("<{MALLORY}>"));
    let shown = setup.receive(forged.as_bytes()).await;
    let protection = shown.header_protection.expect("protected headers");
    let mismatch = protection.from_mismatch.expect("From mismatch");
    assert!(mismatch.outer.contains(MALLORY), "{mismatch:?}");
    assert!(mismatch.protected.contains(OWNER), "{mismatch:?}");

    setup.home.import("alice.pem").await;
    let mut secret = draft(&[ALICE], &[], "Encrypted headers.\n");
    secret.subject = "Takeover of Zanzibar Corp".to_owned();
    setup.send(secret, SIGN_AND_ENCRYPT).await.expect("send");
    let sent = setup.last_sent();
    assert!(sent.contains("\r\nSubject: [...]\r\n"), "{sent}");
    let shown = setup.receive(sent.as_bytes()).await;
    assert_eq!(shown.subject.as_deref(), Some("Takeover of Zanzibar Corp"));
    let protection = shown.header_protection.expect("protected headers");
    assert!(protection.encrypted && protection.signed);
    assert_eq!(protection.changed, Vec::<String>::new());
    assert_eq!(
        setup.engine.search("Zanzibar", 10).await.expect("search"),
        []
    );
    assert!(!setup.on_disk("Zanzibar"));
}

/// `raw` with the value of its first (outer) `name` header field replaced.
fn outer_header(raw: &str, name: &str, value: &str) -> String {
    let prefix = format!("{name}: ");
    let start = raw
        .match_indices(&prefix)
        .find(|(index, _)| *index == 0 || raw[..*index].ends_with('\n'))
        .expect("header field")
        .0;
    let end = start + raw[start..].find("\r\n").expect("line end");
    format!("{}{prefix}{value}{}", &raw[..start], &raw[end..])
}

/// With S/MIME, a draft that will be encrypted is sealed to the owner's own certificate: the
/// copy in Drafts and the files on disk hold only enveloped data under a header that names
/// the sender alone (no recipients, Bcc, thread or subject), and opening it decrypts it.
#[tokio::test]
async fn an_smime_draft_is_sealed_to_the_own_certificate() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .server
        .add_special_mailbox("Drafts", SpecialUse::Drafts);
    setup.engine.sync(&account_id()).await.expect("sync");
    let mut sealed = draft(&[ALICE], &[MALLORY], SECRET);
    sealed.subject = "ZEBRA-SUBJECT".to_owned();
    sealed.in_reply_to = Some("thread@example.invalid".to_owned());
    sealed.references = vec!["thread@example.invalid".to_owned()];
    let options = SendOptions {
        protection: SIGN_AND_ENCRYPT,
        ..SendOptions::default()
    };
    let id = setup
        .engine
        .save_draft(&account_id(), None, sealed.clone(), options)
        .await
        .expect("save");
    setup.engine.sync(&account_id()).await.expect("replay");

    let uids = setup.server.uids("Drafts");
    assert_eq!(uids.len(), 1);
    let copy = String::from_utf8(setup.server.raw("Drafts", uids[0]).expect("copy")).expect("utf8");
    assert!(copy.contains("smime-type=\"enveloped-data\""), "{copy}");
    let (header, _) = copy.split_once("\r\n\r\n").expect("header");
    assert!(header.contains("Subject: [...]"), "{header}");
    for leak in ["ZEBRA", ALICE, MALLORY, "thread@example.invalid"] {
        assert!(!copy.contains(leak), "{leak} on the server: {copy}");
        assert!(!setup.on_disk(leak), "{leak} on disk");
    }
    for field in ["To:", "Cc:", "Bcc:", "In-Reply-To:", "References:"] {
        assert!(!header.contains(field), "{field} outside: {header}");
    }

    let opened = setup.engine.draft(id).await.expect("decrypts");
    assert_eq!(
        opened.draft,
        Draft {
            from: Some(Mailbox {
                name: Some("Owner".to_owned()),
                email: "owner@example.invalid".to_owned(),
            }),
            ..sealed
        }
    );
    assert_eq!(opened.options.protection, SIGN_AND_ENCRYPT);
}

#[tokio::test]
async fn imports_a_pkcs12_file_and_names_its_certificate() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let imported = setup
        .engine
        .import_smime_certificate(&fixture("owner.p12"))
        .await
        .expect("PKCS#12 import");
    assert!(imported.subject.contains("CN="), "{imported:?}");
    assert!(imported.issuer.is_some() && imported.expires.is_some());
    let own = setup
        .home
        .backend()
        .list_keys(true)
        .await
        .expect("secret keys");
    assert!(
        own.iter()
            .any(|key| key.fingerprint == imported.fingerprint)
    );
    assert!(
        setup
            .engine
            .import_smime_certificate(b"no certificate")
            .await
            .is_err()
    );
}
