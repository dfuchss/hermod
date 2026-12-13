//! Autocrypt Level 1 end to end with real gpg in throwaway homes (`TestHome`): keys from
//! headers are used unverified and never imported, older headers change nothing, a new key for
//! a pinned address is a key change, gossip counts only from signed encrypted mail, and
//! outgoing mail carries a minimal key. Skipped when gpg is not installed.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use base64::Engine as _;
use mail_auth::crypto::Ed25519Key;
use mail_auth::dkim::DkimSigner;
use mail_auth::headers::HeaderWriter;

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, AutocryptMode, ConnectionSecurity, Engine, EngineSettings, Error,
    GpgBackend, ImapServer, Incoming, MailAuthenticator, MessageId, OpenPgpSettings,
    PassphrasePrompt, Protection, ProtectionScheme, SendOptions, Sender, SmtpServer,
};
use hermod_gpg::{CryptoBackend, Fingerprint};
use hermod_imap::SpecialUse;
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::{
    AutocryptRecommendation, DisplayMessage, DmarcOutcome, DomainVerification, KeySource,
    RecipientKeyState, SignatureLevel,
};
use tempfile::TempDir;

const ME: &str = "alice@example.org";
const BOB: &str = "bob@example.org";
const CAROL: &str = "carol@example.org";
const DAVE: &str = "dave@example.org";

const SIGN_AND_ENCRYPT: Protection = Protection {
    scheme: ProtectionScheme::OpenPgp,
    sign: true,
    encrypt: true,
};

/// A `GnuPG` home of its own (`TestHome`: no pinentry, daemons stopped on drop).
struct Home {
    gpg: PathBuf,
    directory: hermod_gpg::testing::TestHome,
}

impl Home {
    fn new() -> Option<Self> {
        let gpg = hermod_gpg::find_gpg(None, &hermod_gpg::SystemEnvironment)?;
        let directory = hermod_gpg::testing::TestHome::new("ac");
        Some(Self { gpg, directory })
    }

    fn backend(&self) -> GpgBackend {
        GpgBackend::discover(Some(&self.gpg), Some(self.directory.path().to_path_buf()))
            .expect("gpg backend")
    }

    fn gpg(&self, arguments: &[&str], input: &[u8]) -> Vec<u8> {
        let mut child = Command::new(&self.gpg)
            .arg("--homedir")
            .arg(self.directory.path())
            .args(["--batch", "--no-tty", "--yes", "--pinentry-mode", "error"])
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gpg runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input)
            .expect("write stdin");
        let output = child.wait_with_output().expect("gpg finishes");
        assert!(
            output.status.success(),
            "gpg {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    /// Generates a key without passphrase; returns its fingerprint.
    fn generate(&self, user_id: &str) -> String {
        let status = self.gpg(
            &[
                "--status-fd",
                "1",
                "--passphrase",
                "",
                "--pinentry-mode",
                "loopback",
                "--quick-gen-key",
                user_id,
                "default",
                "default",
                "never",
            ],
            b"",
        );
        String::from_utf8(status)
            .expect("UTF-8 status")
            .lines()
            .find_map(|line| line.strip_prefix("[GNUPG:] KEY_CREATED "))
            .and_then(|rest| rest.split_whitespace().nth(1))
            .expect("KEY_CREATED")
            .to_owned()
    }

    /// The minimal key of `fingerprint` for an `Autocrypt` header of `address`.
    async fn autocrypt_key(&self, fingerprint: &str, address: &str) -> Vec<u8> {
        let fingerprint = Fingerprint::parse(fingerprint).expect("fingerprint");
        self.backend()
            .export_autocrypt_key(&fingerprint, address)
            .await
            .expect("export")
    }

    fn public_key(&self, fingerprint: &str) -> Vec<u8> {
        self.gpg(&["--export", fingerprint], b"")
    }
}

/// Someone else with a key in a home of their own.
struct Peer {
    home: Home,
    fingerprint: String,
    address: &'static str,
}

impl Peer {
    fn new(name: &str, address: &'static str) -> Option<Self> {
        let home = Home::new()?;
        let fingerprint = home.generate(&format!("{name} <{address}>"));
        Some(Self {
            home,
            fingerprint,
            address,
        })
    }

    async fn header(&self, mutual: bool) -> String {
        let keydata = self
            .home
            .autocrypt_key(&self.fingerprint, self.address)
            .await;
        hermod_mime::autocrypt_header_value(self.address, mutual, &keydata)
    }
}

fn account_id() -> AccountId {
    AccountId::new("work").expect("valid account id")
}

fn account(autocrypt: AutocryptMode) -> AccountConfig {
    AccountConfig {
        id: account_id(),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.org".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: ME.to_owned(),
        }),
        smtp: Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: ME.to_owned(),
        }),
        sender: Some(Sender {
            name: Some("Alice".to_owned()),
            email: ME.to_owned(),
        }),
        openpgp: OpenPgpSettings {
            autocrypt,
            ..OpenPgpSettings::default()
        },
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings {
            authserv_id: Some(AUTHSERV_ID.to_owned()),
            ..hermod_engine::AuthenticationSettings::default()
        },
        invitation_calendar: None,
    }
}

/// The user's own receiving server.
const AUTHSERV_ID: &str = "mx.example.org";

/// The DKIM key of `example.org` (selector `ed`), the same for every test.
fn signing_key() -> Ed25519Key {
    static PKCS8: OnceLock<Vec<u8>> = OnceLock::new();
    let pkcs8 = PKCS8.get_or_init(|| Ed25519Key::generate_pkcs8().expect("key"));
    Ed25519Key::from_pkcs8_der(pkcs8).expect("key")
}

/// The DNS records of `example.org`: its DKIM key and a DMARC policy.
fn authenticator() -> MailAuthenticator {
    let public = base64::engine::general_purpose::STANDARD.encode(signing_key().public_key());
    MailAuthenticator::offline()
        .and_then(|it| {
            it.with_txt_record(
                "ed._domainkey.example.org",
                Some(&format!("v=DKIM1; k=ed25519; p={public}")),
            )
        })
        .and_then(|it| it.with_txt_record("_dmarc.example.org", Some("v=DMARC1; p=reject")))
        .and_then(|it| it.with_txt_record("_dmarc.org", None))
        .expect("authenticator")
}

/// `raw` with a DKIM signature by `example.org` over `headers`.
fn signed(raw: &str, headers: &[&str]) -> String {
    let signature = DkimSigner::from_key(signing_key())
        .domain("example.org")
        .selector("ed")
        .headers(headers.iter().copied())
        .sign(raw.as_bytes())
        .expect("sign");
    format!("{}{raw}", signature.to_header())
}

/// `raw` as `example.org` signs it, its `Autocrypt` header included.
fn authenticated(raw: &str) -> String {
    signed(raw, &["From", "To", "Subject", "Date", "Autocrypt"])
}

struct Setup {
    _directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
    home: Home,
    fingerprint: String,
}

impl Setup {
    async fn new(autocrypt: AutocryptMode) -> Option<Self> {
        let home = Home::new()?;
        let fingerprint = home.generate(&format!("Alice <{ME}>"));
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_special_mailbox("Sent", SpecialUse::Sent);
        let engine = Engine::open(
            directory.path(),
            vec![account(autocrypt)],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_crypto(home.backend())
        .with_authentication(authenticator());
        engine.sync(&account_id()).await.expect("first sync");
        Some(Self {
            _directory: directory,
            server,
            engine,
            home,
            fingerprint,
        })
    }

    async fn send(&self, to: &[&str], protection: Protection) -> Result<String, Error> {
        let draft = Draft {
            to: to
                .iter()
                .map(|address| Mailbox {
                    name: None,
                    email: (*address).to_owned(),
                })
                .collect(),
            subject: "Lunch".to_owned(),
            body_markdown: "AUTOCRYPT-BODY-MARKER\n".to_owned(),
            ..Draft::default()
        };
        let options = SendOptions {
            protection,
            ..SendOptions::default()
        };
        self.engine.send(&account_id(), draft, options).await?;
        self.engine.sync(&account_id()).await.expect("sync");
        Ok(self.server.sent_mail().last().expect("sent").raw.clone())
    }

    /// Delivers `raw` to INBOX as the own server found it authenticated, syncs and opens it,
    /// and checks its domain as the reader does.
    async fn receive(&self, raw: &str) -> DisplayMessage {
        self.receive_as_is(&authenticated(raw)).await
    }

    /// Delivers `raw` to INBOX as it is, syncs and opens it, and checks its domain.
    async fn receive_as_is(&self, raw: &str) -> DisplayMessage {
        self.server.deliver("INBOX", raw.as_bytes());
        self.engine.sync(&account_id()).await.expect("sync");
        let id = self.newest().await;
        let shown = self
            .engine
            .open_message(id, PassphrasePrompt::Never)
            .await
            .expect("open");
        self.engine.verify_domain(id).await.expect("verify");
        shown
    }

    /// The newest message in INBOX.
    async fn newest(&self) -> MessageId {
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

    async fn state_of(&self, address: &str) -> RecipientKeyState {
        self.engine
            .recipient_keys(
                &account_id(),
                ProtectionScheme::OpenPgp,
                &[address.to_owned()],
            )
            .await
            .expect("recipient keys")
            .remove(0)
            .state
    }

    async fn in_keyring(&self, fingerprint: &str) -> bool {
        self.home
            .backend()
            .list_keys(false)
            .await
            .expect("list keys")
            .iter()
            .any(|key| key.fingerprint == fingerprint)
    }
}

fn now() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs(),
    )
    .expect("time")
}

fn rfc2822(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .expect("date")
        .to_rfc2822()
}

/// A plain message from `from` with an optional `Autocrypt` header, dated `date`.
fn mail(from: &str, autocrypt: Option<&str>, date: i64) -> String {
    let header = autocrypt.map_or_else(String::new, |value| format!("Autocrypt: {value}\r\n"));
    format!(
        "From: <{from}>\r\nTo: <{ME}>\r\nDate: {}\r\nSubject: Hi\r\nMessage-ID: <{date}.{}@example.org>\r\n{header}\r\nHello.\r\n",
        rfc2822(date),
        from.len() + header.len(),
    )
}

#[tokio::test]
async fn an_autocrypt_key_encrypts_unverified_and_stays_out_of_the_keyring() {
    let Some(setup) = Setup::new(AutocryptMode::On).await else {
        return;
    };
    let bob = Peer::new("Bob", BOB).expect("gpg");
    // An Autocrypt header for Bob in mail from Carol counts for nobody.
    let bobs_header = bob.header(false).await;
    setup
        .receive(&mail(CAROL, Some(&bobs_header), now() - 200))
        .await;
    assert_eq!(setup.state_of(BOB).await, RecipientKeyState::Missing);
    assert_eq!(setup.state_of(CAROL).await, RecipientKeyState::Missing);
    // Malformed headers are ignored too.
    setup
        .receive(&mail(
            BOB,
            Some("addr=bob@example.org; keydata=!!!"),
            now() - 150,
        ))
        .await;
    assert_eq!(setup.state_of(BOB).await, RecipientKeyState::Missing);

    setup
        .receive(&mail(BOB, Some(&bobs_header), now() - 100))
        .await;
    let RecipientKeyState::Ready { key } = setup.state_of(BOB).await else {
        panic!("no Autocrypt key for Bob");
    };
    assert_eq!(key.fingerprint, bob.fingerprint);
    assert_eq!(key.source, KeySource::Autocrypt);
    assert!(!key.verified, "an Autocrypt key is never verified");
    let advice = setup
        .engine
        .autocrypt_advice(&account_id(), &[BOB.to_owned()])
        .await
        .expect("advice");
    assert_eq!(advice.recommendation, AutocryptRecommendation::Available);

    let sent = setup.send(&[BOB], SIGN_AND_ENCRYPT).await.expect("send");
    assert!(!sent.contains("AUTOCRYPT-BODY-MARKER"));
    let start = sent.find("-----BEGIN PGP MESSAGE-----").expect("armor");
    let end = sent.find("-----END PGP MESSAGE-----").expect("armor end");
    let plaintext = bob
        .home
        .gpg(&["--decrypt"], &sent.as_bytes()[start..end + 25]);
    assert!(String::from_utf8_lossy(&plaintext).contains("AUTOCRYPT-BODY-MARKER"));
    assert!(!setup.in_keyring(&bob.fingerprint).await);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn mail_in_junk_does_not_change_autocrypt_state() {
    let Some(setup) = Setup::new(AutocryptMode::Mutual).await else {
        return;
    };
    setup.server.add_special_mailbox("Junk", SpecialUse::Junk);
    let bob = Peer::new("Bob", BOB).expect("gpg");
    setup.server.deliver(
        "Junk",
        authenticated(&mail(BOB, Some(&bob.header(true).await), now() - 100)).as_bytes(),
    );
    setup.engine.sync(&account_id()).await.expect("sync");
    let junk = setup
        .engine
        .messages_named(&account_id(), "Junk", 0, 100)
        .await
        .expect("list")[0]
        .id;
    setup
        .engine
        .verify_domain(MessageId(junk))
        .await
        .expect("verify");
    assert_eq!(setup.state_of(BOB).await, RecipientKeyState::Missing);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_account_with_autocrypt_off_does_not_use_autocrypt_keys() {
    let Some(setup) = Setup::new(AutocryptMode::Off).await else {
        return;
    };
    let bob = Peer::new("Bob", BOB).expect("gpg");
    setup
        .receive(&mail(BOB, Some(&bob.header(true).await), now() - 100))
        .await;
    assert_eq!(setup.state_of(BOB).await, RecipientKeyState::Missing);
    let advice = setup
        .engine
        .autocrypt_advice(&account_id(), &[BOB.to_owned()])
        .await
        .expect("advice");
    assert_eq!(advice.recommendation, AutocryptRecommendation::Disable);
    let refused = setup.send(&[BOB], SIGN_AND_ENCRYPT).await;
    assert!(
        matches!(refused, Err(Error::RecipientKeys(_))),
        "{refused:?}"
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn older_headers_change_nothing_and_a_new_key_for_a_pinned_address_is_a_key_change() {
    let Some(setup) = Setup::new(AutocryptMode::Mutual).await else {
        return;
    };
    let bob = Peer::new("Bob", BOB).expect("gpg");
    let new_bob = Peer::new("Bob", BOB).expect("gpg");
    setup
        .receive(&mail(BOB, Some(&bob.header(true).await), now() - 1000))
        .await;
    let advice = setup
        .engine
        .autocrypt_advice(&account_id(), &[BOB.to_owned()])
        .await
        .expect("advice");
    assert_eq!(advice.recommendation, AutocryptRecommendation::Encrypt);
    // Sending pins Bob's Autocrypt key.
    setup.send(&[BOB], SIGN_AND_ENCRYPT).await.expect("send");

    setup
        .receive(&mail(BOB, Some(&new_bob.header(true).await), now() - 5000))
        .await;
    let RecipientKeyState::Ready { key } = setup.state_of(BOB).await else {
        panic!("an older header replaced the key");
    };
    assert_eq!(key.fingerprint, bob.fingerprint);

    setup
        .receive(&mail(BOB, Some(&new_bob.header(true).await), now() - 10))
        .await;
    let RecipientKeyState::Changed {
        pinned, candidate, ..
    } = setup.state_of(BOB).await
    else {
        panic!("a new Autocrypt key was taken without asking");
    };
    assert_eq!(pinned, bob.fingerprint);
    assert_eq!(candidate.fingerprint, new_bob.fingerprint);
    assert!(!candidate.verified);
    let blocked = setup.send(&[BOB], SIGN_AND_ENCRYPT).await;
    assert!(
        matches!(blocked, Err(Error::RecipientKeys(_))),
        "{blocked:?}"
    );

    setup
        .engine
        .pin_recipient_key(ProtectionScheme::OpenPgp, BOB, &new_bob.fingerprint)
        .await
        .expect("confirm the new key");
    setup.send(&[BOB], SIGN_AND_ENCRYPT).await.expect("send");
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_old_message_dated_in_the_future_does_not_replace_a_newer_key() {
    let Some(setup) = Setup::new(AutocryptMode::On).await else {
        return;
    };
    let bob = Peer::new("Bob", BOB).expect("gpg");
    let eve = Peer::new("Bob", BOB).expect("gpg");
    setup
        .receive(&mail(BOB, Some(&bob.header(false).await), now() - 100))
        .await;
    // Arrived long ago, first synced now, dated ten years ahead: it counts as of its arrival.
    let forged = authenticated(&mail(
        BOB,
        Some(&eve.header(false).await),
        now() + 10 * 365 * 86_400,
    ));
    setup
        .server
        .deliver_received("INBOX", forged.as_bytes(), Some(now() - 5000));
    setup.engine.sync(&account_id()).await.expect("sync");
    let id = setup.newest().await;
    setup.engine.verify_domain(id).await.expect("verify");
    let RecipientKeyState::Ready { key } = setup.state_of(BOB).await else {
        panic!("no key for Bob");
    };
    assert_eq!(key.fingerprint, bob.fingerprint);
    setup.engine.shutdown().await;
}

/// An `OpenPGP` message from Bob to Alice, Carol, Dave and himself whose encrypted payload
/// gossips Carol's and Dave's keys; signed by Bob if `signed`.
async fn gossip_mail(setup: &Setup, bob: &Peer, gossip: &[&Peer], signed: bool) -> String {
    gossip_mail_dated(setup, bob, gossip, signed, now() - 60).await
}

/// [`gossip_mail`] with the `Date` `date`.
async fn gossip_mail_dated(
    setup: &Setup,
    bob: &Peer,
    gossip: &[&Peer],
    signed: bool,
    date: i64,
) -> String {
    let mut payload = String::new();
    for peer in gossip {
        let keydata = peer
            .home
            .autocrypt_key(&peer.fingerprint, peer.address)
            .await;
        let value = hermod_mime::autocrypt_header_value(peer.address, false, &keydata);
        payload.push_str("Autocrypt-Gossip: ");
        payload.push_str(&value);
        payload.push_str("\r\n");
    }
    payload.push_str("Content-Type: text/plain; charset=utf-8\r\n\r\nGossip.\r\n");
    bob.home
        .gpg(&["--import"], &setup.home.public_key(&setup.fingerprint));
    let mut arguments = vec!["--trust-model", "always", "--armor", "--recipient", ME];
    if signed {
        arguments.extend(["--local-user", &bob.fingerprint, "--sign"]);
    }
    arguments.push("--encrypt");
    let armored = bob.home.gpg(&arguments, payload.as_bytes());
    format!(
        "From: <{BOB}>\r\nTo: <{ME}>, <{CAROL}>, <{DAVE}>, <{BOB}>\r\nDate: {}\r\nSubject: [...]\r\n\
         MIME-Version: 1.0\r\nContent-Type: multipart/encrypted; \
         protocol=\"application/pgp-encrypted\"; boundary=\"b\"\r\n\r\n--b\r\n\
         Content-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n\r\n--b\r\n\
         Content-Type: application/octet-stream\r\n\r\n{}\r\n--b--\r\n",
        rfc2822(date),
        String::from_utf8(armored).expect("armor"),
    )
}

#[tokio::test]
async fn gossip_counts_only_from_signed_encrypted_mail() {
    let Some(setup) = Setup::new(AutocryptMode::On).await else {
        return;
    };
    let bob = Peer::new("Bob", BOB).expect("gpg");
    let carol = Peer::new("Carol", CAROL).expect("gpg");
    let dave = Peer::new("Dave", DAVE).expect("gpg");
    // Bob's key is in Alice's keyring, so his signature can be checked.
    setup
        .home
        .gpg(&["--import"], &bob.home.public_key(&bob.fingerprint));

    let unsigned = gossip_mail(&setup, &bob, &[&carol], false).await;
    let shown = setup.receive(&unsigned).await;
    assert_eq!(shown.security.signature, None);
    assert_eq!(setup.state_of(CAROL).await, RecipientKeyState::Missing);

    let signed = gossip_mail(&setup, &bob, &[&dave], true).await;
    let shown = setup.receive(&signed).await;
    let signature = shown.security.signature.expect("signature");
    assert_ne!(
        signature.level,
        SignatureLevel::Invalid,
        "{}",
        signature.reason
    );
    assert_eq!(signature.sender.as_deref(), Some(BOB));
    let RecipientKeyState::Ready { key } = setup.state_of(DAVE).await else {
        panic!("gossip from signed encrypted mail was not taken");
    };
    assert_eq!(key.fingerprint, dave.fingerprint);
    assert_eq!(key.source, KeySource::Gossip);
    assert!(!key.verified);
    assert_eq!(setup.state_of(CAROL).await, RecipientKeyState::Missing);
    let advice = setup
        .engine
        .autocrypt_advice(&account_id(), &[DAVE.to_owned()])
        .await
        .expect("advice");
    assert_eq!(advice.recommendation, AutocryptRecommendation::Discourage);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn gossip_about_the_sender_or_dated_in_the_future_is_refused() {
    let Some(setup) = Setup::new(AutocryptMode::On).await else {
        return;
    };
    let bob = Peer::new("Bob", BOB).expect("gpg");
    let other_bob = Peer::new("Bob", BOB).expect("gpg");
    let dave = Peer::new("Dave", DAVE).expect("gpg");
    setup
        .home
        .gpg(&["--import"], &bob.home.public_key(&bob.fingerprint));

    // Dated a day ahead: it would win against later gossip at every opening.
    let ahead = gossip_mail_dated(&setup, &bob, &[&dave], true, now() + 86_400).await;
    let shown = setup.receive(&ahead).await;
    assert!(
        shown
            .security
            .signature
            .is_some_and(|signature| signature.valid)
    );
    assert_eq!(setup.state_of(DAVE).await, RecipientKeyState::Missing);

    // Bob, though among the recipients, cannot gossip a key for himself.
    let about_himself = gossip_mail(&setup, &bob, &[&other_bob], true).await;
    let shown = setup.receive(&about_himself).await;
    assert!(
        shown
            .security
            .signature
            .is_some_and(|signature| signature.valid)
    );
    setup.home.gpg(&["--delete-keys", &bob.fingerprint], b"");
    assert_eq!(setup.state_of(BOB).await, RecipientKeyState::Missing);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn outgoing_mail_carries_a_minimal_key_unless_autocrypt_is_off() {
    let Some(setup) = Setup::new(AutocryptMode::On).await else {
        return;
    };
    // A second user ID must stay out.
    setup.home.gpg(
        &[
            "--quick-add-uid",
            &setup.fingerprint,
            "Alice <alice@private.example>",
        ],
        b"",
    );
    let plain = Protection {
        scheme: ProtectionScheme::OpenPgp,
        sign: false,
        encrypt: false,
    };
    let sent = setup.send(&[BOB], plain).await.expect("send");
    let sighting = hermod_mime::autocrypt_sighting(sent.as_bytes()).expect("sighting");
    let header = sighting.header.expect("Autocrypt header");
    assert_eq!(header.address, ME);
    assert!(!header.mutual);
    let keys = setup
        .home
        .backend()
        .show_keys(&header.keydata)
        .await
        .expect("keydata");
    let [key] = keys.as_slice() else {
        panic!("not one key: {keys:?}");
    };
    assert_eq!(key.fingerprint, setup.fingerprint);
    let emails: Vec<&str> = key.user_ids.iter().map(|id| id.email.as_str()).collect();
    assert_eq!(emails, [ME]);
    assert!(key.can_encrypt);
    assert!(header.keydata.len() < setup.home.public_key(&setup.fingerprint).len());
    setup.engine.shutdown().await;

    let Some(off) = Setup::new(AutocryptMode::Off).await else {
        return;
    };
    let sent = off.send(&[BOB], plain).await.expect("send");
    assert!(!sent.contains("Autocrypt:"), "{sent}");
    off.engine.shutdown().await;
}

/// Anyone can write a `From` and an `Autocrypt` header: a key counts only from mail whose
/// `Autocrypt` header a DKIM signature aligned with the `From` domain covers, never from
/// forged or failing mail, nor on the own server's word alone.
#[tokio::test]
async fn an_autocrypt_key_is_taken_only_from_authenticated_mail() {
    let Some(setup) = Setup::new(AutocryptMode::On).await else {
        return;
    };
    let mallory = Peer::new("Bob", BOB).expect("gpg");
    let forged = mail(BOB, Some(&mallory.header(false).await), now() - 300);
    setup.receive_as_is(&forged).await;
    let failed = format!(
        "Authentication-Results: {AUTHSERV_ID}; dkim=fail; dmarc=fail\r\n{}",
        mail(BOB, Some(&mallory.header(false).await), now() - 200)
    );
    setup.receive_as_is(&failed).await;
    // A field naming another server is the sender's own.
    let foreign = format!(
        "Authentication-Results: mx.attacker.example; dkim=pass; dmarc=pass\r\n{}",
        mail(BOB, Some(&mallory.header(true).await), now() - 150)
    );
    setup.receive_as_is(&foreign).await;
    // The own server's DMARC pass may rest on SPF or on a signature without the header.
    let server_only = format!(
        "Authentication-Results: {AUTHSERV_ID}; spf=pass; dkim=pass; dmarc=pass\r\n{}",
        mail(BOB, Some(&mallory.header(false).await), now() - 140)
    );
    setup.receive_as_is(&server_only).await;
    assert_eq!(setup.state_of(BOB).await, RecipientKeyState::Missing);
    setup.engine.shutdown().await;
}

/// A fresh mail Bob's domain signed, replayed with an `Autocrypt` header the signature does not
/// cover (DKIM and DMARC still pass): its key is not Bob's. Nor is one added above a signed
/// header, as a signature covers only as many instances as its `h=` names.
#[tokio::test]
async fn an_autocrypt_header_outside_the_signature_is_not_learned() {
    let Some(setup) = Setup::new(AutocryptMode::On).await else {
        return;
    };
    let bob = Peer::new("Bob", BOB).expect("gpg");
    let mallory = Peer::new("Bob", BOB).expect("gpg");
    let fresh = signed(
        &mail(BOB, None, now() - 300),
        &["From", "To", "Subject", "Date"],
    );
    let replayed = format!("Autocrypt: {}\r\n{fresh}", mallory.header(false).await);
    setup.receive_as_is(&replayed).await;
    let id = setup.newest().await;
    let authentication = setup.engine.verify_domain(id).await.expect("verify");
    let DomainVerification::Checked { check } = authentication.verification else {
        panic!("not checked: {authentication:?}");
    };
    assert_eq!(
        check.dmarc.expect("DMARC").outcome,
        DmarcOutcome::Pass,
        "the replayed mail is authenticated"
    );
    let added = format!(
        "Autocrypt: {}\r\n{}",
        mallory.header(true).await,
        authenticated(&mail(BOB, Some(&bob.header(false).await), now() - 200))
    );
    setup.receive_as_is(&added).await;
    assert_eq!(setup.state_of(BOB).await, RecipientKeyState::Missing);

    setup
        .receive(&mail(BOB, Some(&bob.header(false).await), now() - 100))
        .await;
    let RecipientKeyState::Ready { key } = setup.state_of(BOB).await else {
        panic!("no Autocrypt key from signed mail");
    };
    assert_eq!(key.fingerprint, bob.fingerprint);
    setup.engine.shutdown().await;
}
