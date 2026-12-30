//! `OpenPGP` end to end: compose, sign and encrypt, send through the fake server, fetch it back,
//! verify and decrypt, with real gpg in a throwaway `GNUPGHOME` (never the user's keyring; its
//! agent is stopped on drop). Skipped when gpg is not installed.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, Error, GpgBackend,
    ImapServer, Incoming, MessageId, OpenPgpSettings, PassphrasePrompt, Protection,
    ProtectionScheme, SendOptions, Sender, SmtpServer, UndoneSend,
};
use hermod_imap::SpecialUse;
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::{
    DisplayMessage, EncryptionSummary, RecipientKeyState, RemoteImageLoad, RemoteImageState,
    SignatureLevel,
};
use tempfile::TempDir;

const ME: &str = "alice@example.org";
const BOB: &str = "bob@example.org";
const CAROL: &str = "carol@example.org";

/// A temporary `GnuPG` home whose daemons are stopped on drop.
struct Home {
    gpg: PathBuf,
    directory: hermod_gpg::testing::TestHome,
}

impl Home {
    fn new() -> Option<Self> {
        let gpg = hermod_gpg::find_gpg(None, &hermod_gpg::SystemEnvironment)?;
        let directory = hermod_gpg::testing::TestHome::new("hg");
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
        self.generate_protected(user_id, "")
    }

    /// Generates a key with `passphrase`; returns its fingerprint.
    fn generate_protected(&self, user_id: &str, passphrase: &str) -> String {
        let status = self.gpg(
            &[
                "--status-fd",
                "1",
                "--passphrase",
                passphrase,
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

    /// A key made in another home and imported here: unverified in this keyring.
    fn import_foreign_key(&self, user_id: &str) -> String {
        let other = Self::new().expect("gpg");
        let fingerprint = other.generate(user_id);
        let public = other.gpg(&["--armor", "--export", &fingerprint], b"");
        self.gpg(&["--import"], &public);
        fingerprint
    }
}

impl Home {
    /// Whether the agent asked the pinentry for a passphrase (it refuses every request).
    fn asked_for_passphrase(&self) -> bool {
        self.directory
            .pinentry_requests()
            .iter()
            .any(|request| request == "GETPIN")
    }
}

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
        openpgp: OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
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
    /// `None` (test skipped) without gpg. Alice (the account) has a key.
    async fn new() -> Option<Self> {
        Self::with_settings(EngineSettings::default()).await
    }

    async fn with_settings(settings: EngineSettings) -> Option<Self> {
        let home = Home::new()?;
        home.generate(&format!("Alice <{ME}>"));
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_special_mailbox("Sent", SpecialUse::Sent);
        let engine = Engine::open(
            directory.path(),
            vec![account()],
            FakeConnector(server.clone()),
            settings,
        )
        .expect("open engine")
        .with_crypto(home.backend());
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
        self.server
            .sent_mail()
            .last()
            .expect("sent mail")
            .raw
            .clone()
    }

    /// Delivers `raw` to INBOX and opens it as the reader does.
    async fn receive(&self, raw: &[u8]) -> DisplayMessage {
        let uid = self.server.deliver("INBOX", raw);
        self.engine.sync(&account_id()).await.expect("sync");
        let id = self
            .engine
            .messages_named(&account_id(), "INBOX", 0, 100)
            .await
            .expect("list")
            .into_iter()
            .map(|message| MessageId(message.id))
            .max_by_key(|id| id.0)
            .expect("delivered message");
        let _ = uid;
        self.engine
            .open_message(id, PassphrasePrompt::Never)
            .await
            .expect("open message")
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

const SIGN: Protection = Protection {
    scheme: ProtectionScheme::OpenPgp,
    sign: true,
    encrypt: false,
};
const SIGN_AND_ENCRYPT: Protection = Protection {
    scheme: ProtectionScheme::OpenPgp,
    sign: true,
    encrypt: true,
};
const ENCRYPT: Protection = Protection {
    scheme: ProtectionScheme::OpenPgp,
    sign: false,
    encrypt: true,
};
/// Neither signed nor encrypted, in S/MIME, which these setups have no backend for: without
/// an own key of its scheme, such a draft is kept in plaintext.
const UNSEALED: SendOptions = SendOptions {
    original: None,
    protection: Protection {
        scheme: ProtectionScheme::Smime,
        sign: false,
        encrypt: false,
    },
    draft: None,
    unencrypted_chosen: false,
    signature: hermod_protocol::DraftSigned::InText,
};

#[tokio::test]
async fn signed_and_encrypted_mail_round_trips_and_its_plaintext_stays_off_disk() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup.home.generate(&format!("Bob <{BOB}>"));
    let marker = "ROUNDTRIP-PLAINTEXT-MARKER";
    let body = format!("Hi Bob,\n\n{marker}\nFrom here on it is secret.\n");
    setup
        .send(draft(&[BOB], &[], &body), SIGN_AND_ENCRYPT)
        .await
        .expect("send");

    let sent = setup.last_sent();
    assert!(sent.contains("multipart/encrypted"), "{sent}");
    assert!(!sent.contains(marker));
    // The Sent copy is the encrypted message, byte for byte.
    let sent_uid = setup.server.uids("Sent")[0];
    assert_eq!(
        setup.server.raw("Sent", sent_uid).expect("Sent copy"),
        sent.as_bytes()
    );

    let shown = setup.receive(sent.as_bytes()).await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    let signature = shown.security.signature.expect("signature");
    assert_eq!(
        signature.level,
        SignatureLevel::Verified,
        "{}",
        signature.reason
    );
    assert!(shown.body_text.contains(marker), "{}", shown.body_text);
    assert!(shown.body_text.contains("From here on"));

    // Decrypted only for the view: not in the index, the database or the blobs.
    assert_eq!(setup.engine.search(marker, 10).await.expect("search"), []);
    assert!(!setup.on_disk(marker));
    // Bob's key is pinned now that it was used.
    let keys = setup
        .engine
        .recipient_keys(&account_id(), ProtectionScheme::OpenPgp, &[BOB.to_owned()])
        .await
        .expect("keys");
    assert!(matches!(keys[0].state, RecipientKeyState::Ready { .. }));
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn attachments_of_encrypted_mail_are_decrypted_in_memory_and_kept_on_forward() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let marker = "ATTACHED-PLAINTEXT-MARKER";
    let mut message = draft(&[ME], &[], "See the file.\n");
    message.attachments = vec![hermod_mime::OutgoingAttachment {
        filename: "secret.bin".to_owned(),
        mime_type: "application/octet-stream".to_owned(),
        data: marker.as_bytes().to_vec(),
    }];
    setup.send(message, SIGN_AND_ENCRYPT).await.expect("send");
    let sent = setup.last_sent();
    assert!(!sent.contains(marker));

    let shown = setup.receive(sent.as_bytes()).await;
    assert_eq!(shown.attachments.len(), 1, "{:?}", shown.attachments);
    let id = MessageId(shown.id);
    let file = setup
        .engine
        .attachment(id, shown.attachments[0].part, PassphrasePrompt::Never)
        .await
        .expect("attachment");
    assert_eq!(file.filename.as_deref(), Some("secret.bin"));
    assert_eq!(file.data, marker.as_bytes());
    assert_eq!(
        setup
            .engine
            .attachments(id, PassphrasePrompt::Never)
            .await
            .expect("attachments"),
        [file]
    );
    assert!(matches!(
        setup
            .engine
            .attachment(id, 9999, PassphrasePrompt::Never)
            .await,
        Err(Error::UnknownAttachment(_))
    ));

    // A forward takes the decrypted text and file (sent encrypted unless the user says so).
    let forward = setup
        .engine
        .reply_draft(id, hermod_mime::ReplyKind::Forward)
        .await
        .expect("forward");
    assert!(forward.body_markdown.contains("See the file."));
    assert_eq!(forward.attachments.len(), 1);
    assert_eq!(forward.attachments[0].data, marker.as_bytes());
    assert!(hermod_mime::is_encrypted(sent.as_bytes()));
    // Nothing of it was written down.
    assert!(!setup.on_disk(marker));
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_signed_mail_is_green_and_a_changed_body_is_red() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .send(draft(&[BOB], &[], "The meeting is at 10:00.\n"), SIGN)
        .await
        .expect("send");
    let sent = setup.last_sent();
    assert!(sent.contains("multipart/signed"), "{sent}");

    let shown = setup.receive(sent.as_bytes()).await;
    let signature = shown.security.signature.expect("signature");
    assert_eq!(
        signature.level,
        SignatureLevel::Verified,
        "{}",
        signature.reason
    );
    assert_eq!(shown.security.encryption, EncryptionSummary::None);
    assert!(signature.signer.expect("signer").contains(ME));

    let tampered = sent.replace("10:00", "11:00");
    let shown = setup.receive(tampered.as_bytes()).await;
    let signature = shown.security.signature.expect("signature");
    assert_eq!(
        signature.level,
        SignatureLevel::Invalid,
        "{}",
        signature.reason
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_signature_by_someone_else_than_the_sender_is_yellow() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .send(draft(&[BOB], &[], "Signed by Alice.\n"), SIGN)
        .await
        .expect("send");
    let sent = setup.last_sent();
    let (headers, body) = sent.split_once("\r\n\r\n").expect("header block");
    let forged = format!(
        "{}\r\n\r\n{body}",
        headers.replace(&format!("<{ME}>"), "<mallory@example.org>")
    );
    let shown = setup.receive(forged.as_bytes()).await;
    let signature = shown.security.signature.expect("signature");
    assert_eq!(signature.level, SignatureLevel::Warning);
    assert!(signature.reason.contains("sender"), "{}", signature.reason);
    setup.engine.shutdown().await;
}

/// A second `From` mailbox shown first (here only a display name that looks like an address)
/// must not ride on the signer's green verdict.
#[tokio::test]
async fn a_second_from_mailbox_before_the_signer_is_not_green() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .send(draft(&[BOB], &[], "Signed by Alice.\n"), SIGN)
        .await
        .expect("send");
    let sent = setup.last_sent();
    let genuine = setup.receive(sent.as_bytes()).await;
    let signature = genuine.security.signature.expect("signature");
    assert_eq!(signature.level, SignatureLevel::Verified);
    assert_eq!(signature.sender.as_deref(), Some(ME));
    let (headers, body) = sent.split_once("\r\n\r\n").expect("header block");
    for spoof in ["\"ann@example.org\" <>", "Ann Example"] {
        let from = format!("From: {spoof}, Alice <{ME}>");
        let headers: Vec<&str> = headers
            .split("\r\n")
            .map(|line| {
                if line.starts_with("From:") {
                    from.as_str()
                } else {
                    line
                }
            })
            .collect();
        let forged = format!("{}\r\n\r\n{body}", headers.join("\r\n"));
        let shown = setup.receive(forged.as_bytes()).await;
        let signature = shown.security.signature.expect("signature");
        assert_eq!(signature.level, SignatureLevel::Warning, "{spoof}");
        assert_eq!(signature.sender, None, "{spoof}");
    }
    setup.engine.shutdown().await;
}

/// The import command takes no key material: a fingerprint the engine did not itself find for
/// that address on the network is refused (a compromised UI cannot bring keys in).
#[tokio::test]
async fn only_a_key_located_for_the_address_can_be_imported() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let dave = setup.home.import_foreign_key("Dave <dave@example.org>");
    for address in [BOB, "dave@example.org"] {
        let refused = setup.engine.import_recipient_key(address, &dave).await;
        assert!(
            matches!(refused, Err(Error::UnknownFoundKey(_))),
            "{refused:?}"
        );
    }
    let keys = setup
        .engine
        .recipient_keys(&account_id(), ProtectionScheme::OpenPgp, &[BOB.to_owned()])
        .await;
    assert_eq!(keys.expect("keys")[0].state, RecipientKeyState::Missing);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_changed_recipient_key_blocks_sending_until_confirmed() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let old = setup.home.import_foreign_key(&format!("Bob <{BOB}>"));
    setup
        .engine
        .pin_recipient_key(ProtectionScheme::OpenPgp, BOB, &old)
        .await
        .expect("pin old key");
    let new = setup.home.import_foreign_key(&format!("Bob <{BOB}>"));
    // Alice verifies the new key: it is now the clear choice, but not the pinned one.
    setup.home.gpg(&["--quick-lsign-key", &new], b"");

    let blocked = setup
        .send(draft(&[BOB], &[], "hello"), SIGN_AND_ENCRYPT)
        .await;
    assert!(
        matches!(blocked, Err(Error::RecipientKeys(_))),
        "{blocked:?}"
    );
    assert_eq!(setup.server.sent_mail().len(), 0);
    let keys = setup
        .engine
        .recipient_keys(&account_id(), ProtectionScheme::OpenPgp, &[BOB.to_owned()])
        .await
        .expect("keys");
    let RecipientKeyState::Changed {
        pinned,
        pinned_still_usable,
        candidate,
    } = &keys[0].state
    else {
        panic!("not a key change: {keys:?}");
    };
    assert_eq!(pinned, &old);
    assert!(pinned_still_usable);
    assert_eq!(candidate.fingerprint, new);
    assert!(candidate.verified);

    setup
        .engine
        .pin_recipient_key(ProtectionScheme::OpenPgp, BOB, &new)
        .await
        .expect("confirm");
    setup
        .send(draft(&[BOB], &[], "hello"), SIGN_AND_ENCRYPT)
        .await
        .expect("send after confirming");
    assert_eq!(setup.server.sent_mail().len(), 1);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn ambiguous_recipient_keys_block_sending_until_one_is_chosen() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let first = setup.home.import_foreign_key(&format!("Carol <{CAROL}>"));
    setup
        .home
        .import_foreign_key(&format!("Carol (laptop) <{CAROL}>"));

    let blocked = setup
        .send(draft(&[CAROL], &[], "hello"), SIGN_AND_ENCRYPT)
        .await;
    assert!(
        matches!(blocked, Err(Error::RecipientKeys(_))),
        "{blocked:?}"
    );
    let keys = setup
        .engine
        .recipient_keys(
            &account_id(),
            ProtectionScheme::OpenPgp,
            &[CAROL.to_owned()],
        )
        .await
        .expect("keys");
    let RecipientKeyState::Ambiguous { candidates } = &keys[0].state else {
        panic!("not ambiguous: {keys:?}");
    };
    assert_eq!(candidates.len(), 2);
    assert!(candidates.iter().all(|candidate| !candidate.verified));
    // A fingerprint that is not one of Carol's keys cannot be pinned.
    let alice_or_stranger = setup.home.import_foreign_key("Dave <dave@example.org>");
    assert!(
        setup
            .engine
            .pin_recipient_key(ProtectionScheme::OpenPgp, CAROL, &alice_or_stranger)
            .await
            .is_err()
    );

    setup
        .engine
        .pin_recipient_key(ProtectionScheme::OpenPgp, CAROL, &first)
        .await
        .expect("choose");
    setup
        .send(draft(&[CAROL], &[], "hello"), SIGN_AND_ENCRYPT)
        .await
        .expect("send after choosing");
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn bcc_recipients_are_encrypted_to_without_their_key_id() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup.home.generate(&format!("Bob <{BOB}>"));
    let carol = setup.home.generate(&format!("Carol <{CAROL}>"));
    setup
        .send(
            draft(&[BOB], &[CAROL], "for Bob, and Carol in secret"),
            SIGN_AND_ENCRYPT,
        )
        .await
        .expect("send");
    let sent = setup.last_sent();
    let structure = hermod_mime::security_structure(sent.as_bytes());
    let ciphertext = structure.wrapped.expect("encrypted").data;
    // --list-only: no trial decryption for the anonymous recipient, which fails (exit 2)
    // whenever gpg tries a secret key that is not Carol's first.
    let packets = String::from_utf8(
        setup
            .home
            .gpg(&["--list-only", "--list-packets"], &ciphertext),
    )
    .expect("packet listing");
    let listing = String::from_utf8(
        setup
            .home
            .gpg(&["--with-colons", "--list-keys", &carol], b""),
    )
    .expect("listing");
    for subkey_id in listing
        .lines()
        .filter(|line| line.starts_with("sub:"))
        .filter_map(|line| line.split(':').nth(4))
    {
        assert!(
            !packets.contains(subkey_id),
            "Carol's key ID is in the message"
        );
    }
    assert!(packets.contains("keyid 0000000000000000"), "{packets}");
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_encrypted_part_inside_other_content_is_not_decrypted() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let ciphertext = setup.home.gpg(
        &[
            "--armor",
            "--trust-model",
            "always",
            "--encrypt",
            "--recipient",
            ME,
        ],
        b"Content-Type: text/plain\r\n\r\nHIDDEN-EFAIL-MARKER\r\n",
    );
    let encrypted = String::from_utf8(hermod_mime::encrypted_body(&ciphertext)).expect("ASCII");
    let message = format!(
        "From: Mallory <mallory@example.org>\r\nTo: {ME}\r\nSubject: look\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n\
         --outer\r\nContent-Type: text/plain\r\n\r\nVISIBLE-OUTER-TEXT\r\n\
         --outer\r\n{encrypted}\r\n--outer--\r\n"
    );
    let shown = setup.receive(message.as_bytes()).await;
    assert_eq!(shown.security.encryption, EncryptionSummary::NotAutomatic);
    assert!(shown.body_text.contains("VISIBLE-OUTER-TEXT"));
    assert!(!shown.body_text.contains("HIDDEN-EFAIL-MARKER"));
    assert!(
        !shown
            .sanitized_html
            .unwrap_or_default()
            .contains("HIDDEN-EFAIL-MARKER")
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_message_without_integrity_protection_shows_no_plaintext() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/no-mdc");
    let key = std::fs::read(fixtures.join("key.asc")).expect("fixture key");
    setup.home.gpg(&["--import"], &key);
    let ciphertext = std::fs::read(fixtures.join("message.asc")).expect("fixture message");
    let encrypted = String::from_utf8(hermod_mime::encrypted_body(&ciphertext)).expect("ASCII");
    let message = format!(
        "From: Mallory <mallory@example.org>\r\nTo: nomdc@example.org\r\nSubject: old\r\n\
         MIME-Version: 1.0\r\n{encrypted}"
    );
    let shown = setup.receive(message.as_bytes()).await;
    let EncryptionSummary::Locked { reason, .. } = &shown.security.encryption else {
        panic!(
            "decrypted without integrity protection: {:?}",
            shown.security
        );
    };
    assert!(reason.contains("integrity"), "{reason}");
    assert!(!shown.body_text.contains("NOMDC-SECRET-MARKER"));
    assert_eq!(shown.body_text, "");
    assert_eq!(shown.attachments.len(), 0);
    setup.engine.shutdown().await;
}

/// Decrypted mail never loads remote images, not even when the user asks once: they could
/// carry the plaintext out (EFAIL) and tell the sender it was decrypted.
#[tokio::test]
async fn decrypted_mail_never_loads_remote_images() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let entity = "Content-Type: text/html; charset=utf-8\r\n\r\n\
                  <p>Hello</p><img src=\"https://203.0.113.7/beacon.png\" alt=\"x\">\r\n";
    let armored = setup.home.gpg(
        &[
            "--trust-model",
            "always",
            "--armor",
            "--recipient",
            ME,
            "--encrypt",
        ],
        entity.as_bytes(),
    );
    let encrypted = String::from_utf8(hermod_mime::encrypted_body(&armored)).expect("ASCII");
    let message = format!(
        "From: <{BOB}>\r\nTo: <{ME}>\r\nSubject: Beacon\r\nMIME-Version: 1.0\r\n{encrypted}"
    );
    let shown = setup.receive(message.as_bytes()).await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    assert!(!shown.security.without_integrity);
    assert!(shown.sanitized_html.is_some());
    assert_eq!(shown.remote_images.count, 1);
    let loaded = setup
        .engine
        .load_remote_images(MessageId(shown.id), RemoteImageLoad::Once)
        .await
        .expect("load");
    assert_eq!(loaded.remote_images.state, RemoteImageState::Decrypted);
    assert_eq!(loaded.remote_images.shown, 0);
    setup.engine.shutdown().await;
}

/// Sigil's throwaway sender key (`tests/fixtures/sigil`).
const SIGIL_SENDER: &str = "01B77AC75068369D2AE8FDD550B36C825102A6E5";

/// The mails Sigil's `make-test-mails.sh` writes (gpg CLI output wrapped by hand, as
/// Enigmail-era clients do), made with throwaway keys: the owner's secret key is a fixture too.
#[tokio::test]
async fn sigil_test_mails_get_the_expected_verdicts() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sigil");
    let fixture = |name: &str| std::fs::read(fixtures.join(name)).expect("fixture");
    setup
        .home
        .gpg(&["--import"], &fixture("sigil-test-sender.asc"));
    // Alice verified the sender (her key is the only secret key until the owner's comes in).
    setup.home.gpg(&["--quick-lsign-key", SIGIL_SENDER], b"");
    setup.home.gpg(&["--import"], &fixture("owner-secret.asc"));

    let good = setup.receive(&fixture("01-pgpmime-signed-good.eml")).await;
    let signature = good.security.signature.expect("signature");
    assert_eq!(signature.level, SignatureLevel::Verified, "{signature:?}");
    assert_eq!(signature.fingerprint.as_deref(), Some(SIGIL_SENDER));

    let tampered = setup
        .receive(&fixture("02-pgpmime-signed-tampered.eml"))
        .await;
    let level = tampered.security.signature.map(|signature| signature.level);
    assert_eq!(level, Some(SignatureLevel::Invalid));

    let unknown = setup
        .receive(&fixture("03-pgpmime-signed-unknown-key.eml"))
        .await;
    let level = unknown.security.signature.map(|signature| signature.level);
    assert_eq!(level, Some(SignatureLevel::Warning));

    // Inline PGP is never checked or decrypted; inline encryption is pointed out.
    let clearsigned = setup.receive(&fixture("04-inline-clearsigned.eml")).await;
    assert_eq!(clearsigned.security.signature, None);
    assert_eq!(clearsigned.security.encryption, EncryptionSummary::None);
    let inline = setup.receive(&fixture("06-inline-encrypted.eml")).await;
    assert_eq!(inline.security.encryption, EncryptionSummary::NotAutomatic);
    assert!(!inline.body_text.contains("inline PGP encrypted to you"));

    // RFC 3156 6.2: signed and encrypted in one OpenPGP message; the HTML stays sanitised.
    let both = setup
        .receive(&fixture("05-pgpmime-encrypted-signed.eml"))
        .await;
    assert_eq!(both.security.encryption, EncryptionSummary::Decrypted);
    let level = both.security.signature.map(|signature| signature.level);
    assert_eq!(level, Some(SignatureLevel::Verified));
    assert!(both.body_text.contains("PGP/MIME encrypted to you"));
    let html = both.sanitized_html.expect("decrypted HTML");
    assert!(
        !html.contains("https://example.org/sigil-efail-check.png"),
        "{html}"
    );

    let broken = setup
        .receive(&fixture("07-pgpmime-encrypted-tampered.eml"))
        .await;
    assert!(matches!(
        broken.security.encryption,
        EncryptionSummary::Locked { .. }
    ));
    assert!(!broken.body_text.contains("If you can read this"));
    assert_eq!(broken.body_text, "");
    setup.engine.shutdown().await;
}

/// Opening a message as selecting it does never asks for a passphrase (each step through the
/// list would raise a prompt, and mail sent to provoke prompts would flood the user): the
/// message stays locked and says that only the passphrase is missing. Asking happens when the
/// user requests the decryption, and a cancelled prompt leaves the request repeatable.
#[tokio::test]
async fn selecting_encrypted_mail_never_asks_for_the_passphrase() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let locked_key = setup
        .home
        .generate_protected("Locked <locked@example.org>", "a passphrase");
    let arguments = [
        "--trust-model",
        "always",
        "--armor",
        "--encrypt",
        "--recipient",
        &locked_key,
    ];
    let ciphertext = setup
        .home
        .gpg(&arguments, b"Content-Type: text/plain\r\n\r\nsecret\r\n");
    // The agent forgets the passphrase cached when the key was made.
    setup.home.directory.kill_daemons();
    let encrypted = String::from_utf8(hermod_mime::encrypted_body(&ciphertext)).expect("ASCII");
    let message = format!(
        "From: Bob <{BOB}>\r\nTo: locked@example.org\r\nSubject: locked\r\n\
         MIME-Version: 1.0\r\n{encrypted}"
    );
    let needs_passphrase = |shown: &DisplayMessage| {
        matches!(
            shown.security.encryption,
            EncryptionSummary::Locked {
                needs_passphrase: true,
                ..
            }
        )
    };

    let selected = setup.receive(message.as_bytes()).await;
    assert!(needs_passphrase(&selected), "{:?}", selected.security);
    assert_eq!(selected.body_text, "");
    assert!(
        !setup.home.asked_for_passphrase(),
        "selecting the message asked for the passphrase"
    );

    let requested = setup
        .engine
        .open_message(MessageId(selected.id), PassphrasePrompt::Allow)
        .await
        .expect("open message");
    assert!(
        setup.home.asked_for_passphrase(),
        "the requested decryption did not ask"
    );
    assert!(needs_passphrase(&requested), "{:?}", requested.security);
    setup.engine.shutdown().await;
}

/// The app's own flow with no agent running (as after a login): selecting the message tries
/// without a prompt (which starts the agent), then the requested decryption asks once and shows
/// the text at once.
#[tokio::test]
async fn the_first_requested_decryption_succeeds_while_no_agent_ran() {
    decrypt_after_selection(false).await;
}

/// As [`the_first_requested_decryption_succeeds_while_no_agent_ran`], with the agent stopped
/// again between the selection and the request: the request finds no agent either.
#[tokio::test]
async fn the_requested_decryption_succeeds_while_no_agent_runs() {
    decrypt_after_selection(true).await;
}

/// Selects a message to a protected key with no agent running, optionally stops the agent
/// again, then requests the decryption: it asks once and shows the text.
async fn decrypt_after_selection(stop_agent_again: bool) {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let locked_key = setup
        .home
        .generate_protected("Locked <locked@example.org>", "a-passphrase");
    let arguments = [
        "--trust-model",
        "always",
        "--armor",
        "--encrypt",
        "--recipient",
        &locked_key,
    ];
    let ciphertext = setup
        .home
        .gpg(&arguments, b"Content-Type: text/plain\r\n\r\nsecret\r\n");
    setup.home.directory.kill_daemons();
    let encrypted = String::from_utf8(hermod_mime::encrypted_body(&ciphertext)).expect("ASCII");
    let message = format!(
        "From: Bob <{BOB}>\r\nTo: locked@example.org\r\nSubject: locked\r\n\
         MIME-Version: 1.0\r\n{encrypted}"
    );
    let selected = setup.receive(message.as_bytes()).await;
    assert_eq!(selected.body_text, "");
    if stop_agent_again {
        setup.home.directory.kill_daemons();
    }
    setup.home.directory.set_passphrase(Some("a-passphrase"));
    let requested = setup
        .engine
        .open_message(MessageId(selected.id), PassphrasePrompt::Allow)
        .await
        .expect("open message");
    assert!(
        requested.body_text.contains("secret"),
        "{:?}",
        requested.security
    );
    assert_eq!(setup.home.directory.pinentry_requests(), ["GETPIN"]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn signed_mail_carries_its_headers_inside_the_signature() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .send(draft(&[BOB], &[], "Protected headers.\n"), SIGN)
        .await
        .expect("send");
    let sent = setup.last_sent();
    assert!(sent.contains("hp=\"clear\""), "{sent}");
    assert!(sent.contains("\r\nSubject: Quarterly numbers"), "{sent}");

    let shown = setup.receive(sent.as_bytes()).await;
    let protection = shown.header_protection.expect("protected headers");
    assert!(protection.signed && !protection.encrypted);
    assert_eq!(protection.from_mismatch, None);
    assert_eq!(protection.changed, Vec::<String>::new());
    assert_eq!(shown.subject.as_deref(), Some("Quarterly numbers"));

    // Someone changes the outer From and Subject: the reader keeps the outer From, flags the
    // mismatch and shows the signed subject.
    let forged = outer_header(&sent, "From", "<mallory@example.net>");
    let forged = outer_header(&forged, "Subject", "Pay this invoice");
    assert_ne!(forged, sent);
    let shown = setup.receive(forged.as_bytes()).await;
    let protection = shown.header_protection.expect("protected headers");
    let mismatch = protection.from_mismatch.expect("From mismatch");
    assert!(
        mismatch.outer.contains("mallory@example.net"),
        "{mismatch:?}"
    );
    assert!(mismatch.protected.contains(ME), "{mismatch:?}");
    assert!(shown.from.expect("from").contains("mallory@example.net"));
    assert_eq!(protection.changed, ["Subject"]);
    assert_eq!(shown.subject.as_deref(), Some("Quarterly numbers"));
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_encrypted_subject_is_hidden_outside_and_never_indexed() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup.home.generate(&format!("Bob <{BOB}>"));
    let mut message = draft(&[BOB], &[], "Body.\n");
    message.subject = "Merger with Zanzibar Corp".to_owned();
    setup.send(message, SIGN_AND_ENCRYPT).await.expect("send");
    let sent = setup.last_sent();
    assert!(sent.contains("\r\nSubject: [...]\r\n"), "{sent}");
    assert!(!sent.contains("Zanzibar"));

    let shown = setup.receive(sent.as_bytes()).await;
    assert_eq!(shown.subject.as_deref(), Some("Merger with Zanzibar Corp"));
    let protection = shown.header_protection.expect("protected headers");
    assert!(protection.encrypted && protection.signed);
    assert_eq!(protection.from_mismatch, None);
    assert_eq!(protection.changed, Vec::<String>::new());
    let listed = setup
        .engine
        .messages_named(&account_id(), "INBOX", 0, 100)
        .await
        .expect("list");
    assert!(
        listed
            .iter()
            .all(|message| message.subject.as_deref() == Some("[...]"))
    );
    assert_eq!(
        setup.engine.search("Zanzibar", 10).await.expect("search"),
        []
    );
    // An answer starts with the real subject (in memory only), not with `[...]`.
    let reply = setup
        .engine
        .reply_draft(MessageId(shown.id), hermod_mime::ReplyKind::Reply)
        .await
        .expect("reply draft");
    assert_eq!(reply.subject, "Re: Merger with Zanzibar Corp");
    assert!(!setup.on_disk("Zanzibar"));
    setup.engine.shutdown().await;
}

/// Thunderbird before 150 marks the encrypted headers only in the format from before RFC 9788
/// and writes `...` outside.
#[tokio::test]
async fn an_encrypted_subject_in_the_older_format_is_shown_and_answered() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let message = |marker: &str, outer_subject: &str| {
        let entity = format!(
            "Subject: Merger plans\r\nFrom: <{BOB}>\r\nTo: <{ME}>\r\n\
             Content-Type: text/plain; charset=utf-8{marker}\r\n\r\nHello\r\n"
        );
        let armored = setup.home.gpg(
            &[
                "--trust-model",
                "always",
                "--armor",
                "--recipient",
                ME,
                "--encrypt",
            ],
            entity.as_bytes(),
        );
        let encrypted = String::from_utf8(hermod_mime::encrypted_body(&armored)).expect("ASCII");
        format!(
            "From: <{BOB}>\r\nTo: <{ME}>\r\nSubject: {outer_subject}\r\n\
             MIME-Version: 1.0\r\n{encrypted}"
        )
    };
    let marker = "; protected-headers=\"v1\"";

    let shown = setup.receive(message(marker, "...").as_bytes()).await;
    assert_eq!(shown.subject.as_deref(), Some("Merger plans"));
    assert!(shown.header_protection.expect("protected").encrypted);
    let reply = setup
        .engine
        .reply_draft(MessageId(shown.id), hermod_mime::ReplyKind::Reply)
        .await
        .expect("reply draft");
    assert_eq!(reply.subject, "Re: Merger plans");

    // A readable outer subject stays, and so does the placeholder without the marker.
    let shown = setup.receive(message(marker, "Lunch").as_bytes()).await;
    assert_eq!(shown.subject.as_deref(), Some("Lunch"));
    assert_eq!(shown.header_protection, None);
    let shown = setup.receive(message("", "...").as_bytes()).await;
    assert_eq!(shown.subject.as_deref(), Some("..."));
    setup.engine.shutdown().await;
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

/// Delivers a message to INBOX for a reply to point at; returns its id.
async fn original_message(setup: &Setup) -> MessageId {
    setup.server.deliver(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nTo: alice@example.org\r\nSubject: Plans\r\n\
          Message-ID: <plans@example.org>\r\n\r\nShall we?\r\n",
    );
    setup.engine.sync(&account_id()).await.expect("sync");
    let listed = setup
        .engine
        .messages_named(&account_id(), "INBOX", 0, 10)
        .await
        .expect("list");
    MessageId(listed[0].id)
}

fn full_draft(subject: &str, body: &str, bcc: &str) -> Draft {
    Draft {
        to: vec![Mailbox {
            name: Some("Bob".to_owned()),
            email: BOB.to_owned(),
        }],
        cc: vec![Mailbox {
            name: None,
            email: CAROL.to_owned(),
        }],
        bcc: vec![Mailbox {
            name: None,
            email: bcc.to_owned(),
        }],
        subject: subject.to_owned(),
        body_markdown: body.to_owned(),
        html_alternative: true,
        attachments: vec![hermod_mime::OutgoingAttachment {
            filename: "plan.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            data: b"%PDF-1.7 ATTACHED-BYTES".to_vec(),
        }],
        in_reply_to: Some("plans@example.org".to_owned()),
        references: vec!["plans@example.org".to_owned()],
        ..Draft::default()
    }
}

/// A saved draft opens again with everything: recipients, subject, text, attachments, the
/// protection choice and the message it answers.
#[tokio::test]
async fn a_saved_draft_opens_again_with_every_field() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let original = original_message(&setup).await;
    let draft = full_draft("Re: Plans", "Yes, *Thursday*.\n", "dave@example.net");
    let options = SendOptions {
        original: Some((original, hermod_mime::ReplyKind::Reply)),
        protection: SIGN,
        // Which signature block is the user's own is kept too.
        signature: hermod_protocol::DraftSigned::OwnBlock(1),
        ..SendOptions::default()
    };
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft.clone(), options)
        .await
        .expect("save");

    let saved = setup.engine.draft(id).await.expect("open draft");
    assert_eq!(
        saved.draft,
        Draft {
            from: Some(Mailbox {
                name: Some("Alice".to_owned()),
                email: ME.to_owned(),
            }),
            ..draft
        }
    );
    assert_eq!(
        saved.options,
        SendOptions {
            draft: Some(id),
            ..options
        }
    );
    let listed = setup.engine.drafts(&account_id()).await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].draft, Some(id));
    assert_eq!(listed[0].subject.as_deref(), Some("Re: Plans"));
    assert!(listed[0].has_attachments);
    setup.engine.shutdown().await;
}

/// The one copy in Drafts is encrypted, and none of `leaks` is on the server or on disk (the
/// store, its WAL and the blobs).
fn assert_only_ciphertext(setup: &Setup, leaks: &[&str]) {
    let uids = setup.server.uids("Drafts");
    assert_eq!(uids.len(), 1, "one copy, the latest");
    let copy = String::from_utf8(setup.server.raw("Drafts", uids[0]).expect("copy")).expect("utf8");
    assert!(copy.contains("multipart/encrypted"), "{copy}");
    assert!(copy.contains("Subject: [...]"), "{copy}");
    for leak in leaks {
        assert!(!copy.contains(leak), "{leak} on the server");
        assert!(!setup.on_disk(leak), "{leak} on disk");
    }
}

/// Saves a plaintext draft with `early`, then its next state encrypted, with `secret` as text
/// and `hidden` as Bcc; returns the draft and its last state.
async fn save_plain_then_sealed(
    setup: &Setup,
    early: &str,
    secret: &str,
    hidden: &str,
) -> (i64, Draft) {
    let options = SendOptions {
        protection: SIGN_AND_ENCRYPT,
        signature: hermod_protocol::DraftSigned::OwnBlock(2),
        ..SendOptions::default()
    };
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft(&[BOB], &[], early), UNSEALED)
        .await
        .expect("plain save");
    let sealed = full_draft("SEALED-SUBJECT", &format!("{secret}\n"), hidden);
    setup
        .engine
        .save_draft(&account_id(), Some(id), sealed.clone(), options)
        .await
        .expect("encrypted save");
    (id, sealed)
}

/// A draft of mail that will be encrypted is encrypted to the sender before it is stored or
/// appended: its text, subject, recipients and attachments are neither on disk nor on the
/// server, and opening it decrypts it.
#[tokio::test]
async fn an_encrypted_draft_is_kept_only_as_ciphertext_and_opens_decrypted() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .server
        .add_special_mailbox("Drafts", SpecialUse::Drafts);
    setup.engine.sync(&account_id()).await.expect("sync");
    let early = "EARLY-PLAINTEXT-STATE";
    let secret = "SEALED-DRAFT-TEXT";
    let hidden = "hidden.bcc@example.net";
    let (id, sealed) = save_plain_then_sealed(&setup, early, secret, hidden).await;
    // The plaintext state saved before encryption was chosen is gone from the blobs.
    assert!(!setup.on_disk(early));

    setup
        .engine
        .sync(&account_id())
        .await
        .expect("replay and sync");
    assert_only_ciphertext(
        &setup,
        &[
            secret,
            "SEALED-SUBJECT",
            hidden,
            BOB,
            CAROL,
            "ATTACHED-BYTES",
            "plan.pdf",
        ],
    );
    let listed = setup.engine.drafts(&account_id()).await.expect("list");
    assert_eq!(
        listed.len(),
        1,
        "the synced copy is the saved draft: {listed:?}"
    );
    assert_eq!(listed[0].subject, None);
    assert!(listed[0].encrypted);

    let opened = setup.engine.draft(id).await.expect("decrypts");
    assert_eq!(
        opened.draft,
        Draft {
            from: Some(Mailbox {
                name: Some("Alice".to_owned()),
                email: ME.to_owned(),
            }),
            ..sealed
        }
    );
    assert_eq!(opened.options.protection, SIGN_AND_ENCRYPT);
    // Kept beside the sealed bytes, so the compose window knows the user's own signature.
    assert_eq!(
        opened.options.signature,
        hermod_protocol::DraftSigned::OwnBlock(2)
    );
    assert!(!setup.home.asked_for_passphrase());
    setup.engine.shutdown().await;
}

/// Encrypted mail taken back in its undo window comes back as what was written, with its
/// protection: a sealed draft (the queued bytes are ciphertext), never plaintext on disk.
#[tokio::test]
async fn undoing_an_encrypted_send_keeps_its_text_and_protection() {
    let settings = EngineSettings {
        undo_window: std::time::Duration::from_hours(1),
        ..EngineSettings::default()
    };
    let Some(setup) = Setup::with_settings(settings).await else {
        return;
    };
    setup.home.generate(&format!("Bob <{BOB}>"));
    let marker = "UNDONE-ENCRYPTED-TEXT";
    let options = SendOptions {
        protection: SIGN_AND_ENCRYPT,
        ..SendOptions::default()
    };
    let action = setup
        .engine
        .send(
            &account_id(),
            draft(&[BOB], &[], &format!("{marker}\n")),
            options,
        )
        .await
        .expect("send");
    assert!(!setup.on_disk(marker), "only ciphertext is kept");

    let UndoneSend::Sealed(id) = setup.engine.undo_send(action).await.expect("undo") else {
        panic!("encrypted mail comes back as its sealed draft");
    };
    let opened = setup.engine.draft(id).await.expect("decrypts");
    assert!(opened.draft.body_markdown.contains(marker), "{opened:?}");
    assert_eq!(opened.draft.to[0].email, BOB);
    assert_eq!(opened.options.protection, SIGN_AND_ENCRYPT);
    assert!(!setup.on_disk(marker));
    setup.engine.sync(&account_id()).await.expect("sync");
    assert_eq!(setup.server.sent_mail(), []);
    setup.engine.shutdown().await;
}

/// A plaintext state that reached the server and was synced back (indexed for search) leaves
/// nothing on disk once the draft is sealed: neither in the database file, its WAL or freed
/// pages, nor in the search index, nor in the blobs.
#[tokio::test]
async fn a_synced_plaintext_state_leaves_no_trace_once_the_draft_is_sealed() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .server
        .add_special_mailbox("Drafts", SpecialUse::Drafts);
    setup.engine.sync(&account_id()).await.expect("sync");
    let early = "EARLYPLAINTEXTWORD";
    let early_subject = "EARLYSUBJECTWORD";
    let mut first = draft(&[CAROL], &[], early);
    first.subject = early_subject.to_owned();
    let id = setup
        .engine
        .save_draft(&account_id(), None, first, UNSEALED)
        .await
        .expect("plain save");
    setup.engine.sync(&account_id()).await.expect("append");
    setup
        .engine
        .sync(&account_id())
        .await
        .expect("fetch the copy");
    let copies = setup
        .engine
        .messages_named(&account_id(), "Drafts", 0, 10)
        .await
        .expect("list");
    assert_eq!(
        copies[0].subject.as_deref(),
        Some(early_subject),
        "the plaintext copy was synced back"
    );
    let options = SendOptions {
        protection: SIGN_AND_ENCRYPT,
        draft: Some(id),
        ..SendOptions::default()
    };
    setup
        .engine
        .save_draft(
            &account_id(),
            Some(id),
            draft(&[BOB], &[], "later\n"),
            options,
        )
        .await
        .expect("encrypted save");
    setup.engine.sync(&account_id()).await.expect("replace");
    setup.engine.sync(&account_id()).await.expect("sync");
    assert_only_ciphertext(&setup, &[early, early_subject, CAROL]);
    // The search index keeps its words lower-cased.
    for word in [early, early_subject] {
        assert!(
            !setup.on_disk(&word.to_lowercase()),
            "{word} in the search index"
        );
    }
    setup.engine.shutdown().await;
}

/// The account "other", whose sender address has no key in the keyring.
async fn add_account_without_key(setup: &Setup) -> AccountId {
    let mut other = account();
    other.id = AccountId::new("other").expect("id");
    other.sender = Some(Sender {
        name: None,
        email: "nokey@example.org".to_owned(),
    });
    setup.engine.add_account(other.clone()).await.expect("add");
    other.id
}

/// Without an own key, a draft is kept in plaintext even if the message will be encrypted
/// when sent, and opens with the toggles the user chose.
#[tokio::test]
async fn an_encrypted_draft_without_an_own_key_is_saved_in_plaintext() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let other = add_account_without_key(&setup).await;
    let text = "PLAINTEXT-DRAFT-TEXT";
    let options = SendOptions {
        protection: ENCRYPT,
        ..SendOptions::default()
    };
    let id = setup
        .engine
        .save_draft(&other, None, draft(&[BOB], &[], text), options)
        .await
        .expect("saved");
    assert!(setup.on_disk(text), "kept in plaintext");
    assert!(!setup.engine.draft_sealed(id).await.expect("fields"));
    let listed = setup.engine.drafts(&other).await.expect("list");
    assert!(!listed[0].encrypted);
    assert_eq!(listed[0].subject.as_deref(), Some("Quarterly numbers"));
    let opened = setup.engine.draft(id).await.expect("open");
    assert_eq!(opened.options.protection, ENCRYPT);
    assert!(opened.draft.body_markdown.contains(text));
    setup.engine.shutdown().await;
}

/// With an own key, a draft of mail that goes out unencrypted is sealed all the same: the
/// server only gets ciphertext, the Drafts list still shows its subject, and it opens with
/// Sign and Encrypt as the user left them.
#[tokio::test]
async fn an_unencrypted_draft_is_sealed_when_there_is_an_own_key() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .server
        .add_special_mailbox("Drafts", SpecialUse::Drafts);
    setup.engine.sync(&account_id()).await.expect("sync");
    let text = "UNENCRYPTED-MAIL-DRAFT-TEXT";
    let options = SendOptions {
        protection: SIGN,
        ..SendOptions::default()
    };
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft(&[BOB], &[], text), options)
        .await
        .expect("save");
    setup.engine.sync(&account_id()).await.expect("append");
    assert_only_ciphertext(&setup, &[text]);
    assert!(setup.engine.draft_sealed(id).await.expect("fields"));
    let listed = setup.engine.drafts(&account_id()).await.expect("list");
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(listed[0].encrypted);
    assert_eq!(listed[0].subject.as_deref(), Some("Quarterly numbers"));
    assert_eq!(listed[0].to, BOB);
    let opened = setup.engine.draft(id).await.expect("decrypts");
    assert!(opened.draft.body_markdown.contains(text));
    assert_eq!(opened.options.protection, SIGN);
    assert!(!setup.home.asked_for_passphrase());
    setup.engine.shutdown().await;
}

/// Without an own key, mail can be encrypted, to the recipients only (not even the sender
/// can read the Sent copy); signing still needs the own key.
#[tokio::test]
async fn mail_is_encrypted_to_the_recipients_only_without_an_own_key() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let other = add_account_without_key(&setup).await;
    setup.engine.sync(&other).await.expect("sync");
    setup.home.generate(&format!("Bob <{BOB}>"));
    let crypto = setup
        .engine
        .sender_crypto(&other, ProtectionScheme::OpenPgp)
        .await
        .expect("sender crypto");
    assert!(crypto.no_own_key && crypto.problem.is_some(), "{crypto:?}");
    let options = |protection| SendOptions {
        protection,
        ..SendOptions::default()
    };
    let marker = "ONLY-FOR-BOB";
    assert!(
        setup
            .engine
            .send(
                &other,
                draft(&[BOB], &[], marker),
                options(SIGN_AND_ENCRYPT)
            )
            .await
            .is_err(),
        "signing needs an own key"
    );
    setup
        .engine
        .send(&other, draft(&[BOB], &[], marker), options(ENCRYPT))
        .await
        .expect("send");
    setup.engine.sync(&other).await.expect("sync");
    let sent = setup.last_sent();
    assert!(sent.contains("multipart/encrypted"), "{sent}");
    assert!(!sent.contains(marker));
    let ciphertext = hermod_mime::security_structure(sent.as_bytes())
        .wrapped
        .expect("encrypted")
        .data;
    let packets = String::from_utf8(
        setup
            .home
            .gpg(&["--list-only", "--list-packets"], &ciphertext),
    )
    .expect("packet listing");
    assert_eq!(
        packets.matches(":pubkey enc packet:").count(),
        1,
        "only Bob's key: {packets}"
    );
    // Bob (whose secret key is in this keyring) reads it.
    let shown = setup.receive(sent.as_bytes()).await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    assert!(shown.body_text.contains(marker));
    setup.engine.shutdown().await;
}

/// A draft another client left in Drafts shows in the list and is taken over when opened.
#[tokio::test]
async fn a_draft_from_another_client_is_taken_over() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .server
        .add_special_mailbox("Drafts", SpecialUse::Drafts);
    setup.server.deliver(
        "Drafts",
        b"From: alice@example.org\r\nTo: Bob <bob@example.org>\r\nBcc: carol@example.org\r\n\
          Subject: From the phone\r\nMessage-ID: <phone@example.org>\r\n\r\nHalf written\r\n",
    );
    setup.engine.sync(&account_id()).await.expect("sync");
    let listed = setup.engine.drafts(&account_id()).await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].draft, None);
    let message = MessageId(listed[0].message.expect("server copy"));

    let id = setup.engine.adopt_draft(message).await.expect("adopt");
    // Opened twice (two windows, a stale list): one draft, not two replacing the same copy.
    assert_eq!(
        setup
            .engine
            .adopt_draft(message)
            .await
            .expect("adopt again"),
        id
    );
    let listed = setup.engine.drafts(&account_id()).await.expect("list");
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].draft, Some(id));
    let opened = setup.engine.draft(id).await.expect("open");
    assert_eq!(opened.draft.subject, "From the phone");
    assert_eq!(opened.draft.bcc[0].email, CAROL);

    // Saving it again replaces the other client's copy.
    setup
        .engine
        .save_draft(&account_id(), Some(id), opened.draft, opened.options)
        .await
        .expect("save");
    setup.engine.sync(&account_id()).await.expect("sync");
    assert_eq!(setup.server.uids("Drafts").len(), 1);
    setup.engine.shutdown().await;
}

/// An encrypted draft another client left in Drafts (like Thunderbird's, whose encrypted part
/// is only the body, the recipients and subject staying outside) opens decrypted with its
/// outer fields.
#[tokio::test]
async fn an_encrypted_draft_from_another_client_opens_with_its_fields() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .server
        .add_special_mailbox("Drafts", SpecialUse::Drafts);
    let inner = b"Content-Type: text/plain; charset=utf-8\r\n\r\nHalf written, encrypted\r\n";
    let armored = setup.home.gpg(
        &[
            "--armor",
            "--trust-model",
            "always",
            "--encrypt",
            "--recipient",
            ME,
        ],
        inner,
    );
    let mut raw = b"From: alice@example.org\r\nTo: Bob <bob@example.org>\r\n\
        Subject: From the other client\r\nMessage-ID: <other@example.org>\r\n\
        MIME-Version: 1.0\r\nContent-Type: multipart/encrypted; \
        protocol=\"application/pgp-encrypted\"; boundary=\"b\"\r\n\r\n--b\r\n\
        Content-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n\r\n--b\r\n\
        Content-Type: application/octet-stream\r\n\r\n"
        .to_vec();
    raw.extend_from_slice(&armored);
    raw.extend_from_slice(b"\r\n--b--\r\n");
    setup.server.deliver("Drafts", &raw);
    setup.engine.sync(&account_id()).await.expect("sync");
    let listed = setup.engine.drafts(&account_id()).await.expect("list");
    let message = MessageId(listed[0].message.expect("server copy"));

    let id = setup.engine.adopt_draft(message).await.expect("adopt");
    let opened = setup.engine.draft(id).await.expect("decrypts");
    assert_eq!(opened.draft.body_markdown, "Half written, encrypted\n");
    assert_eq!(opened.draft.subject, "From the other client");
    assert_eq!(opened.draft.to[0].email, BOB);
    assert!(opened.options.protection.encrypt);
    setup.engine.shutdown().await;
}

/// An encrypted draft (with `secret` inside) and a plaintext one, as another client leaves
/// them in Drafts.
fn server_drafts(setup: &Setup, secret: &str) -> (Vec<u8>, Vec<u8>) {
    let inner = format!("Content-Type: text/plain; charset=utf-8\r\n\r\n{secret}\r\n");
    let armored = setup.home.gpg(
        &[
            "--armor",
            "--trust-model",
            "always",
            "--encrypt",
            "--recipient",
            ME,
        ],
        inner.as_bytes(),
    );
    let mut raw = b"From: alice@example.org\r\nTo: Bob <bob@example.org>\r\n\
        Subject: Encrypted elsewhere\r\nMessage-ID: <adopted@example.org>\r\n\
        MIME-Version: 1.0\r\nContent-Type: multipart/encrypted; \
        protocol=\"application/pgp-encrypted\"; boundary=\"b\"\r\n\r\n--b\r\n\
        Content-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n\r\n--b\r\n\
        Content-Type: application/octet-stream\r\n\r\n"
        .to_vec();
    raw.extend_from_slice(&armored);
    raw.extend_from_slice(b"\r\n--b--\r\n");
    let plain: &[u8] = b"From: alice@example.org\r\nTo: Bob <bob@example.org>\r\n\
        Subject: Plain elsewhere\r\nMessage-ID: <plain@example.org>\r\n\
        MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
        PLAIN-SERVER-DRAFT-TEXT\r\n";
    (raw, plain.to_vec())
}

/// An encrypted draft taken over from the server stays sealed: once the account has no usable
/// own key (gpg still decrypts it), saving it fails instead of writing plaintext to the disk
/// or the server, however often it is saved. A plaintext server draft saves as before.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_adopted_encrypted_draft_is_never_saved_in_plaintext() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .server
        .add_special_mailbox("Drafts", SpecialUse::Drafts);
    let secret = "ADOPTED-SECRET-DRAFT-TEXT";
    let (raw, plain) = server_drafts(&setup, secret);
    setup.server.deliver("Drafts", &raw);
    setup.server.deliver("Drafts", &plain);
    setup.engine.sync(&account_id()).await.expect("sync");
    let listed = setup.engine.drafts(&account_id()).await.expect("list");
    let find = |subject: &str| {
        let item = listed
            .iter()
            .find(|item| item.subject.as_deref() == Some(subject));
        MessageId(item.expect("listed").message.expect("server copy"))
    };
    let encrypted = setup
        .engine
        .adopt_draft(find("Encrypted elsewhere"))
        .await
        .expect("adopt");
    let plaintext = setup
        .engine
        .adopt_draft(find("Plain elsewhere"))
        .await
        .expect("adopt");
    let opened = setup.engine.draft(encrypted).await.expect("decrypts");
    assert!(opened.draft.body_markdown.contains(secret));

    // The own key stops matching the sender address, which gpg does not mind when decrypting.
    let mut config = account();
    config.sender = Some(Sender {
        name: None,
        email: "nokey@example.org".to_owned(),
    });
    setup.engine.update_account(config).await.expect("update");

    for _ in 0..2 {
        let saved = setup
            .engine
            .save_draft(
                &account_id(),
                Some(encrypted),
                opened.draft.clone(),
                opened.options,
            )
            .await;
        assert!(matches!(saved, Err(Error::NoOwnKey(_))), "{saved:?}");
    }
    setup.engine.sync(&account_id()).await.expect("sync");
    assert!(!setup.on_disk(secret), "plaintext on disk");
    for uid in setup.server.uids("Drafts") {
        let copy = setup.server.raw("Drafts", uid).expect("copy");
        let copy = String::from_utf8_lossy(&copy);
        assert!(!copy.contains(secret), "plaintext on the server");
    }

    // Control: a draft that was plaintext on the server still saves.
    let control = setup.engine.draft(plaintext).await.expect("open");
    setup
        .engine
        .save_draft(
            &account_id(),
            Some(plaintext),
            control.draft,
            control.options,
        )
        .await
        .expect("a plaintext draft saves without an own key");
    setup.engine.shutdown().await;
}

/// A reply to encrypted mail quotes its plaintext: its draft is sealed even when the user
/// turned encryption off, and opening it says what it answers.
#[tokio::test]
async fn a_reply_to_encrypted_mail_is_saved_sealed_even_unencrypted() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup
        .server
        .add_special_mailbox("Drafts", SpecialUse::Drafts);
    setup.home.generate(&format!("Bob <{BOB}>"));
    setup
        .send(draft(&[ME], &[], "Encrypted question\n"), SIGN_AND_ENCRYPT)
        .await
        .expect("send");
    let sent = setup.last_sent();
    let shown = setup.receive(sent.as_bytes()).await;
    let quoted = "QUOTED-FROM-ENCRYPTED-MAIL";
    let options = SendOptions {
        original: Some((MessageId(shown.id), hermod_mime::ReplyKind::Reply)),
        protection: SIGN,
        ..SendOptions::default()
    };
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft(&[BOB], &[], quoted), options)
        .await
        .expect("save");
    setup.engine.sync(&account_id()).await.expect("sync");
    assert_only_ciphertext(&setup, &[quoted]);
    let opened = setup.engine.draft(id).await.expect("open");
    assert!(opened.draft.body_markdown.contains(quoted));
    assert!(opened.original_encrypted);
    assert!(
        !opened.options.protection.encrypt,
        "the toggle stays the user's"
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_identity_signature_is_inside_the_encrypted_part() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    setup.home.generate(&format!("Bob <{BOB}>"));
    let signatures = setup
        .engine
        .set_signatures(vec![hermod_protocol::Signature {
            id: String::new(),
            name: "Alice".to_owned(),
            text: "SIGNATURE-MARKER Alice".to_owned(),
        }])
        .await
        .expect("signatures");
    let identity = hermod_protocol::Identity {
        name: Some("Alice".to_owned()),
        email: ME.to_owned(),
        new_mail_signature: None,
        reply_signature: Some(signatures[0].id.clone()),
        default: true,
    };
    setup
        .engine
        .set_identities(&account_id(), vec![identity])
        .await
        .expect("identities");
    let question = format!(
        "From: Bob <{BOB}>\r\nTo: {ME}\r\nSubject: Numbers\r\nMessage-ID: <n@example.org>\r\n\r\n\
         Please send them.\r\n"
    );
    let original = setup.receive(question.as_bytes()).await;
    let mut reply = setup
        .engine
        .reply_draft(MessageId(original.id), hermod_mime::ReplyKind::Reply)
        .await
        .expect("reply");
    assert!(
        reply
            .body_markdown
            .contains("\n-- \nSIGNATURE-MARKER Alice")
    );
    reply.body_markdown.insert_str(0, "Here they are.");
    setup.send(reply, SIGN_AND_ENCRYPT).await.expect("send");

    let sent = setup.last_sent();
    assert!(sent.contains("multipart/encrypted"), "{sent}");
    assert!(!sent.contains("SIGNATURE-MARKER"));
    let shown = setup.receive(sent.as_bytes()).await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    assert!(
        shown.body_text.contains("SIGNATURE-MARKER"),
        "{}",
        shown.body_text
    );
    setup.engine.shutdown().await;
}

/// Without an own key, encrypted mail held for undo keeps what was written in memory only:
/// no plaintext on disk nor in the server's Drafts, also for a reply to encrypted mail (whose
/// draft could not be saved at all). Undo brings it back with its protection, once.
#[tokio::test]
async fn undoing_an_encrypted_send_without_an_own_key_keeps_no_plaintext() {
    let settings = EngineSettings {
        undo_window: std::time::Duration::from_hours(1),
        ..EngineSettings::default()
    };
    let Some(setup) = Setup::with_settings(settings).await else {
        return;
    };
    setup
        .server
        .add_special_mailbox("Drafts", SpecialUse::Drafts);
    let other = add_account_without_key(&setup).await;
    setup.engine.sync(&other).await.expect("sync");
    setup.home.generate(&format!("Bob <{BOB}>"));
    let marker = "HELD-WITHOUT-OWN-KEY";
    let options = SendOptions {
        protection: ENCRYPT,
        // A message that cannot be read counts as encrypted: this answers encrypted mail.
        original: Some((MessageId(i64::MAX), hermod_mime::ReplyKind::Reply)),
        ..SendOptions::default()
    };
    let action = setup
        .engine
        .send(&other, draft(&[BOB], &[], &format!("{marker}\n")), options)
        .await
        .expect("send");
    assert!(!setup.on_disk(marker), "only ciphertext is kept");
    setup.engine.sync(&other).await.expect("sync");
    assert!(
        setup.server.uids("Drafts").is_empty(),
        "no draft on the server"
    );

    let UndoneSend::Fields(undone) = setup.engine.undo_send(action).await.expect("undo") else {
        panic!("comes back as what was written");
    };
    assert!(undone.draft.body_markdown.contains(marker));
    assert_eq!(undone.draft.to[0].email, BOB);
    assert_eq!(undone.options.protection, ENCRYPT);
    assert_eq!(undone.options.draft, None);
    assert!(matches!(
        setup.engine.undo_send(action).await,
        Err(Error::TooLateToUndo)
    ));
    assert!(!setup.on_disk(marker));
    setup.engine.sync(&other).await.expect("sync");
    assert_eq!(setup.server.sent_mail(), []);
    setup.engine.shutdown().await;
}

/// An own key that cannot encrypt (a signing-only key) does not keep a draft from being
/// saved: one that may be kept in plaintext is, one of mail to be encrypted is not saved.
#[tokio::test]
async fn a_signing_only_own_key_keeps_only_drafts_that_may_be_plaintext() {
    let Some(setup) = Setup::new().await else {
        return;
    };
    let other = add_account_without_key(&setup).await;
    setup.home.gpg(
        &[
            "--passphrase",
            "",
            "--pinentry-mode",
            "loopback",
            "--quick-gen-key",
            "No Key <nokey@example.org>",
            "ed25519",
            "sign",
            "never",
        ],
        b"",
    );
    let options = |protection| SendOptions {
        protection,
        ..SendOptions::default()
    };
    let plain = "SIGNED-MAIL-DRAFT";
    let id = setup
        .engine
        .save_draft(&other, None, draft(&[BOB], &[], plain), options(SIGN))
        .await
        .expect("kept in plaintext");
    assert!(!setup.engine.draft_sealed(id).await.expect("fields"));
    let opened = setup.engine.draft(id).await.expect("open");
    assert!(opened.draft.body_markdown.contains(plain));
    assert_eq!(opened.options.protection, SIGN);
    let secret = "NEVER-IN-PLAINTEXT";
    assert!(
        setup
            .engine
            .save_draft(&other, None, draft(&[BOB], &[], secret), options(ENCRYPT))
            .await
            .is_err()
    );
    assert!(!setup.on_disk(secret));
    setup.engine.shutdown().await;
}
