//! Mail security through the real servers (Postfix submission, Dovecot IMAP): `OpenPGP` signed
//! and encrypted mail decrypted and verified by the recipient with protected headers (RFC
//! 9788), the key-substitution warning before sending to a changed key, an encrypted part
//! wrapped into other content (EFAIL) left locked; Autocrypt headers sent and the peer
//! learned; S/MIME signed and encrypted with a test CA made by OpenSSL, verified and decrypted
//! via gpgsm; and DKIM: a server that signs with `OpenDKIM`, and Hermod's DKIM/DMARC result for
//! that mail with the key served from the authenticator's DNS cache (no real DNS).
//!
//! Every `GnuPG` home is a `TestHome` (no pinentry dialogs, never `~/.gnupg`). Skipped without
//! gpg, gpgsm or openssl.
//!
//! `scripts/integration.sh crypto` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::{
    AutocryptMode, Engine, Error, GpgBackend, GpgsmBackend, MailAuthenticator, MessageId,
    PassphrasePrompt, Protection, ProtectionScheme, SendOptions, TlsConnector,
};
use hermod_gpg::CryptoBackend;
use hermod_gpg::testing::TestHome;
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::{
    DisplayMessage, DkimOutcome, DmarcOutcome, DmarcPolicy, DomainCheck, DomainVerification,
    EncryptionSummary, KeySource, RecipientKeyState, SignatureLevel,
};
use hermod_testkit::accounts::{Passwords, account_id, engine, eventually, imap_account, message};
use hermod_testkit::gnupg::GnupgHome;
use hermod_testkit::mail::{self, MailServer, PASSWORD};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

const SIGN_AND_ENCRYPT_PGP: Protection = Protection {
    scheme: ProtectionScheme::OpenPgp,
    sign: true,
    encrypt: true,
};

fn draft(to: &str, subject: &str, body: &str) -> Draft {
    Draft {
        to: vec![Mailbox {
            name: None,
            email: mail::address(to),
        }],
        subject: subject.to_owned(),
        body_markdown: body.to_owned(),
        ..Draft::default()
    }
}

fn with(protection: Protection) -> SendOptions {
    SendOptions {
        protection,
        ..SendOptions::default()
    }
}

/// Waits until `user` has a message with `subject` in INBOX on the server; returns it as the
/// server stores it (CRLF line ends).
async fn arrives(server: &MailServer, user: &str, subject: &str) -> String {
    eventually(
        &format!("{subject:?} in {user}'s INBOX"),
        Duration::from_secs(30),
        || async {
            server
                .doveadm(user, &["search"], &["mailbox", "INBOX", "subject", subject])
                .await
                .lines()
                .count()
                == 1
        },
    )
    .await;
    let arguments = ["text", "mailbox", "INBOX", "subject", subject];
    let fetched = server.doveadm(user, &["fetch"], &arguments).await;
    let text = fetched.strip_prefix("text:\n").unwrap_or(&fetched);
    let text = text.trim_end_matches(['\n', '\x0c']);
    format!("{}\n", text.replace("\r\n", "\n")).replace('\n', "\r\n")
}

/// Sends `draft` from the engine's account and syncs, so it goes out at once.
async fn send(engine: &Engine<TlsConnector>, draft: Draft, protection: Protection) {
    engine
        .send(&account_id(), draft, with(protection))
        .await
        .expect("send");
    engine.sync(&account_id()).await.expect("sync");
    assert_eq!(engine.failed_mail().await.expect("failed mail").len(), 0);
}

/// Syncs and opens the message with `subject` (by its outer, stored subject) as the reader does.
async fn open(engine: &Engine<TlsConnector>, subject: &str) -> DisplayMessage {
    engine.sync(&account_id()).await.expect("sync");
    let found = message(engine, "INBOX", subject).await;
    engine
        .open_message(MessageId(found.id), PassphrasePrompt::Allow)
        .await
        .expect("open")
}

/// Every one of `expected` is in `text`.
fn assert_has(text: &str, expected: &[&str]) {
    let missing: Vec<&&str> = expected
        .iter()
        .filter(|item| !text.contains(**item))
        .collect();
    assert!(missing.is_empty(), "{missing:?} missing:\n{text}");
}

// ---------------------------------------------------------------------------------- OpenPGP

/// A user with a `GnuPG` home of their own and a key without passphrase.
struct PgpUser {
    name: &'static str,
    home: GnupgHome,
    fingerprint: String,
}

impl PgpUser {
    fn new(name: &'static str) -> Option<Self> {
        let home = GnupgHome::new()?;
        let fingerprint = home.generate(&format!("{name} <{}>", mail::address(name)));
        Some(Self {
            name,
            home,
            fingerprint,
        })
    }

    fn backend(&self) -> GpgBackend {
        GpgBackend::discover(
            Some(self.home.gpg_binary()),
            Some(self.home.path().to_path_buf()),
        )
        .expect("gpg backend")
    }

    /// Imports `other`'s public key and certifies it locally (verified, as after checking
    /// the fingerprint).
    fn trust(&self, other: &Self) {
        let key = other
            .home
            .gpg(&["--armor", "--export", &other.fingerprint], b"");
        self.home.gpg(&["--import"], &key);
        self.home
            .gpg(&["--quick-lsign-key", &other.fingerprint], b"");
    }

    fn engine(&self, server: &MailServer, data: &TempDir) -> Engine<TlsConnector> {
        engine(
            data.path(),
            imap_account(server, self.name),
            Passwords::new(PASSWORD),
        )
        .with_crypto(self.backend())
    }
}

/// Signed and encrypted: the server holds only ciphertext under the subject `[...]`; the
/// recipient decrypts, verifies and sees the protected subject.
async fn round_trips_openpgp(server: &MailServer, ada: &PgpUser, bob: &PgpUser) -> String {
    let (ada_data, bob_data) = (TempDir::new().expect("dir"), TempDir::new().expect("dir"));
    let sender = ada.engine(server, &ada_data);
    sender.sync(&account_id()).await.expect("sync");
    let body = "The vault code is ZEBRA-17. Grüße!\n";
    send(
        &sender,
        draft(bob.name, "Vault code ZEBRA", body),
        SIGN_AND_ENCRYPT_PGP,
    )
    .await;
    let raw = arrives(server, bob.name, "[...]").await;
    assert_has(
        &raw,
        &["-----BEGIN PGP MESSAGE-----", "\r\nSubject: [...]\r\n"],
    );
    assert!(!raw.contains("ZEBRA"), "plaintext on the server:\n{raw}");

    let reader = bob.engine(server, &bob_data);
    let shown = open(&reader, "[...]").await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    let signature = shown.security.signature.clone().expect("signed");
    assert_eq!(
        signature.level,
        SignatureLevel::Verified,
        "{}",
        signature.reason
    );
    assert!(
        shown.body_text.contains("ZEBRA-17. Grüße!"),
        "{}",
        shown.body_text
    );
    assert_eq!(shown.subject.as_deref(), Some("Vault code ZEBRA"));
    let protection = shown.header_protection.expect("protected headers");
    assert!(protection.encrypted && protection.signed && protection.changed.is_empty());
    sender.shutdown().await;
    reader.shutdown().await;
    raw
}

/// The recipient's key is replaced: the pinned one is gone from the sender's keyring, a new
/// one (even verified) is there. Sending is blocked until the user confirms the new key, and
/// nothing reaches the server meanwhile.
async fn warns_about_a_substituted_key(server: &MailServer, ada: &PgpUser, bob: &PgpUser) {
    let Some(new_bob) = PgpUser::new(bob.name) else {
        return;
    };
    let data = TempDir::new().expect("dir");
    let sender = ada.engine(server, &data);
    sender.sync(&account_id()).await.expect("sync");
    let address = mail::address(bob.name);
    // Sending to the old key pinned it (this engine has a data directory of its own).
    sender
        .pin_recipient_key(ProtectionScheme::OpenPgp, &address, &bob.fingerprint)
        .await
        .expect("pin");
    ada.trust(&new_bob);
    let delete = ["--delete-keys", bob.fingerprint.as_str()];
    ada.home.gpg(&delete, b"");
    let blocked = sender
        .send(
            &account_id(),
            draft(bob.name, "Changed key", "Hi\n"),
            with(SIGN_AND_ENCRYPT_PGP),
        )
        .await;
    assert!(
        matches!(blocked, Err(Error::RecipientKeys(_))),
        "{blocked:?}"
    );
    let keys = sender
        .recipient_keys(&account_id(), ProtectionScheme::OpenPgp, &[address])
        .await
        .expect("keys");
    let RecipientKeyState::Changed {
        candidate,
        pinned_still_usable,
        ..
    } = &keys[0].state
    else {
        panic!("no key change: {keys:?}");
    };
    assert_eq!(candidate.fingerprint, new_bob.fingerprint);
    assert!(!pinned_still_usable);
    sender.sync(&account_id()).await.expect("sync");
    let none = ["mailbox", "INBOX", "subject", "Changed key"];
    assert_eq!(server.doveadm(bob.name, &["search"], &none).await, "");
    sender.shutdown().await;
}

/// The encrypted mail `raw` wrapped into a multipart/mixed after an attacker's text,
/// delivered again: it stays locked (EFAIL).
async fn leaves_wrapped_ciphertext_locked(server: &MailServer, bob: &PgpUser, raw: &str) {
    let (headers, body) = raw.split_once("\r\n\r\n").expect("header and body");
    let boundary = headers
        .split("boundary=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("boundary");
    let wrapped = format!(
        "From: Mallory <mallory@example.org>\r\nTo: {}\r\nSubject: Wrapped\r\n\
         Message-ID: <wrapped@example.org>\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n--outer\r\n\
         Content-Type: text/plain\r\n\r\nPlease read below.\r\n--outer\r\n\
         Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; \
         boundary=\"{boundary}\"\r\n\r\n{}\r\n--outer--\r\n",
        mail::address(bob.name),
        body.trim_end(),
    );
    server.deliver(bob.name, "INBOX", &wrapped).await;
    let data = TempDir::new().expect("dir");
    let reader = bob.engine(server, &data);
    let shown = open(&reader, "Wrapped").await;
    // The attacker's text is shown, the ciphertext next to it is not decrypted.
    assert!(
        shown.body_text.contains("Please read below."),
        "{}",
        shown.body_text
    );
    assert!(!shown.body_text.contains("ZEBRA"), "{}", shown.body_text);
    assert_ne!(shown.security.encryption, EncryptionSummary::Decrypted);
    reader.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn openpgp_mail_round_trips_through_the_servers() {
    let (Some(ada), Some(bob)) = (PgpUser::new("ada"), PgpUser::new("bob")) else {
        eprintln!("gpg is not installed; skipped");
        return;
    };
    ada.trust(&bob);
    bob.trust(&ada);
    let server = mail::shared().await;
    let raw = round_trips_openpgp(server, &ada, &bob).await;
    warns_about_a_substituted_key(server, &ada, &bob).await;
    leaves_wrapped_ciphertext_locked(server, &bob, &raw).await;
}

// --------------------------------------------------------------------------------- Autocrypt

/// `user`'s engine with Autocrypt on.
fn autocrypt_engine(server: &MailServer, user: &PgpUser, data: &TempDir) -> Engine<TlsConnector> {
    let mut account = imap_account(server, user.name);
    account.openpgp.autocrypt = AutocryptMode::On;
    engine(data.path(), account, Passwords::new(PASSWORD)).with_crypto(user.backend())
}

/// Carol writes to Dave, who has never seen her key: her mail carries an Autocrypt header and
/// the server's DKIM signature, Dave learns her key from it once the signature is checked and
/// answers encrypted, which Carol decrypts.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn autocrypt_keys_are_sent_and_learned_through_the_servers() {
    let (Some(carol), Some(dave)) = (PgpUser::new("carol"), PgpUser::new("dave")) else {
        eprintln!("gpg is not installed; skipped");
        return;
    };
    let Some((key, record)) = dkim_key() else {
        eprintln!("openssl is not installed; skipped");
        return;
    };
    let signing = signing_server(key).await;
    let server = &signing;
    let (carol_data, dave_data) = (TempDir::new().expect("dir"), TempDir::new().expect("dir"));
    let sender = autocrypt_engine(server, &carol, &carol_data);
    sender.sync(&account_id()).await.expect("sync");
    let plain = Protection {
        scheme: ProtectionScheme::OpenPgp,
        sign: false,
        encrypt: false,
    };
    send(
        &sender,
        draft(dave.name, "Hello Dave", "Plain hello.\n"),
        plain,
    )
    .await;
    let raw = arrives(server, dave.name, "Hello Dave").await;
    assert_has(
        &raw,
        &[&format!("Autocrypt: addr={}", mail::address(carol.name))],
    );

    let reader = autocrypt_engine(server, &dave, &dave_data)
        .with_authentication(dkim_authenticator(&record));
    open(&reader, "Hello Dave").await;
    // The reader checks the domain after showing the message; the key counts from then on.
    let hello = MessageId(message(&reader, "INBOX", "Hello Dave").await.id);
    reader.verify_domain(hello).await.expect("verify");
    learns_and_answers(&reader, &carol).await;
    let shown = open(&sender, "[...]").await;
    assert_eq!(shown.subject.as_deref(), Some("Re: hello"));
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    assert!(
        shown.body_text.contains("Encrypted thanks"),
        "{}",
        shown.body_text
    );
    sender.shutdown().await;
    reader.shutdown().await;
    signing.remove().await;
}

/// The reader has Carol's Autocrypt key (unverified, not in the keyring) and answers with it.
async fn learns_and_answers(reader: &Engine<TlsConnector>, carol: &PgpUser) {
    let address = mail::address(carol.name);
    let keys = reader
        .recipient_keys(&account_id(), ProtectionScheme::OpenPgp, &[address])
        .await
        .expect("keys");
    let RecipientKeyState::Ready { key } = &keys[0].state else {
        panic!("Carol's key was not learned: {keys:?}");
    };
    assert_eq!(key.fingerprint, carol.fingerprint);
    assert_eq!(key.source, KeySource::Autocrypt);
    assert!(!key.verified);
    let protection = Protection {
        scheme: ProtectionScheme::OpenPgp,
        sign: false,
        encrypt: true,
    };
    // Encrypted: the server sees "[...]" as the subject; Carol's reader shows "Re: hello".
    send(
        reader,
        draft(carol.name, "Re: hello", "Encrypted thanks.\n"),
        protection,
    )
    .await;
}

// ---------------------------------------------------------------------------------- S/MIME

/// A throwaway S/MIME PKI made with OpenSSL: a root CA and a certificate with secret key
/// (PKCS#12, passphrase [`P12_PASSPHRASE`]) for each user's address.
struct Pki {
    directory: TempDir,
}

const P12_PASSPHRASE: &str = "hermod-test";

fn openssl(directory: &Path, arguments: &[&str]) {
    let output = Command::new("openssl")
        .current_dir(directory)
        .args(arguments)
        .output()
        .expect("openssl runs");
    assert!(
        output.status.success(),
        "openssl {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

impl Pki {
    /// `None` if openssl is not installed.
    fn new(users: &[&str]) -> Option<Self> {
        Command::new("openssl").arg("version").output().ok()?;
        let directory = TempDir::new().expect("dir");
        let dir = directory.path();
        openssl(
            dir,
            &[
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                "root.key",
                "-out",
                "root.pem",
                "-days",
                "30",
                "-subj",
                "/O=Hermod Test/CN=Hermod testkit SMIME CA",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
            ],
        );
        for (serial, user) in users.iter().enumerate() {
            Self::user(dir, user, serial + 100);
        }
        Some(Self { directory })
    }

    fn user(dir: &Path, user: &str, serial: usize) {
        let extensions = format!(
            "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\n\
             extendedKeyUsage=emailProtection\nsubjectAltName=email:{}\n\
             subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
            mail::address(user)
        );
        std::fs::write(dir.join(format!("{user}.ext")), extensions).expect("extensions");
        let [key, csr, pem, ext, p12] =
            ["key", "csr", "pem", "ext", "p12"].map(|suffix| format!("{user}.{suffix}"));
        let subject = format!("/O=Hermod Test/CN={user}");
        openssl(
            dir,
            &[
                "req", "-newkey", "rsa:2048", "-nodes", "-keyout", &key, "-subj", &subject, "-out",
                &csr,
            ],
        );
        let serial = serial.to_string();
        openssl(
            dir,
            &[
                "x509",
                "-req",
                "-in",
                &csr,
                "-CA",
                "root.pem",
                "-CAkey",
                "root.key",
                "-set_serial",
                &serial,
                "-days",
                "30",
                "-extfile",
                &ext,
                "-out",
                &pem,
            ],
        );
        let password = format!("pass:{P12_PASSPHRASE}");
        openssl(
            dir,
            &[
                "pkcs12",
                "-export",
                "-inkey",
                &key,
                "-in",
                &pem,
                "-certfile",
                "root.pem",
                "-passout",
                &password,
                "-out",
                &p12,
            ],
        );
    }

    fn file(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.directory.path().join(name)).expect("PKI file")
    }
}

/// A user's gpgsm home: the test root trusted, the own PKCS#12 and the others' certificates
/// imported. Its pinentry answers the PKCS#12 passphrase (no dialog).
struct SmimeUser {
    name: &'static str,
    gpgsm: PathBuf,
    home: TestHome,
}

impl SmimeUser {
    async fn new(pki: &Pki, name: &'static str, others: &[&str]) -> Option<Self> {
        let gpgsm = hermod_gpg::find_gpgsm(None, &hermod_gpg::SystemEnvironment)?;
        let home = TestHome::answering("hs", P12_PASSPHRASE);
        let user = Self { name, gpgsm, home };
        let backend = user.backend();
        let root = backend.import(&pki.file("root.pem")).await.expect("root");
        let trustlist = format!("{} S\n", root.fingerprints[0]);
        std::fs::write(user.home.path().join("trustlist.txt"), trustlist).expect("trustlist");
        backend
            .import_pkcs12(&pki.file(&format!("{name}.p12")), PassphrasePrompt::Allow)
            .await
            .expect("PKCS#12");
        for other in others {
            backend
                .import(&pki.file(&format!("{other}.pem")))
                .await
                .expect("certificate");
        }
        Some(user)
    }

    fn backend(&self) -> GpgsmBackend {
        GpgsmBackend::discover(Some(&self.gpgsm), Some(self.home.path().to_path_buf()))
            .expect("gpgsm backend")
    }

    fn engine(&self, server: &MailServer, data: &TempDir) -> Engine<TlsConnector> {
        let mut account = imap_account(server, self.name);
        account.smime.preferred = true;
        engine(data.path(), account, Passwords::new(PASSWORD)).with_smime(self.backend())
    }
}

/// Signed only: verified by the recipient's gpgsm against the test root.
async fn verifies_smime_signatures(server: &MailServer, erin: &SmimeUser, frank: &SmimeUser) {
    let (erin_data, frank_data) = (TempDir::new().expect("dir"), TempDir::new().expect("dir"));
    let sender = erin.engine(server, &erin_data);
    sender.sync(&account_id()).await.expect("sync");
    let sign = Protection {
        scheme: ProtectionScheme::Smime,
        sign: true,
        encrypt: false,
    };
    send(
        &sender,
        draft(frank.name, "Signed report", "Signed by Erin.\n"),
        sign,
    )
    .await;
    let raw = arrives(server, frank.name, "Signed report").await;
    assert_has(&raw, &["application/pkcs7-signature", "hp=\"clear\""]);
    let reader = frank.engine(server, &frank_data);
    let shown = open(&reader, "Signed report").await;
    let signature = shown.security.signature.expect("signature");
    assert_eq!(signature.scheme, ProtectionScheme::Smime);
    assert_eq!(
        signature.level,
        SignatureLevel::Verified,
        "{}",
        signature.reason
    );
    assert_eq!(signature.sender, Some(mail::address(erin.name)));
    assert!(shown.header_protection.is_some_and(|it| it.signed));
    sender.shutdown().await;
    reader.shutdown().await;
}

/// Signed and encrypted: enveloped data on the server, decrypted and verified by gpgsm, with
/// the subject protected.
async fn decrypts_smime(server: &MailServer, erin: &SmimeUser, frank: &SmimeUser) {
    let (erin_data, frank_data) = (TempDir::new().expect("dir"), TempDir::new().expect("dir"));
    let sender = erin.engine(server, &erin_data);
    sender.sync(&account_id()).await.expect("sync");
    let both = Protection {
        scheme: ProtectionScheme::Smime,
        sign: true,
        encrypt: true,
    };
    send(
        &sender,
        draft(frank.name, "Takeover of Zanzibar", "ZEBRA-99 inside.\n"),
        both,
    )
    .await;
    let raw = arrives(server, frank.name, "[...]").await;
    assert_has(&raw, &["smime-type=\"enveloped-data\""]);
    assert!(!raw.contains("ZEBRA") && !raw.contains("Zanzibar"), "{raw}");
    let reader = frank.engine(server, &frank_data);
    let shown = open(&reader, "[...]").await;
    assert_eq!(shown.security.encryption, EncryptionSummary::Decrypted);
    assert_eq!(
        shown.security.encryption_scheme,
        Some(ProtectionScheme::Smime)
    );
    let signature = shown.security.signature.clone().expect("inner signature");
    assert_eq!(
        signature.level,
        SignatureLevel::Verified,
        "{}",
        signature.reason
    );
    assert!(shown.body_text.contains("ZEBRA-99"), "{}", shown.body_text);
    assert_eq!(shown.subject.as_deref(), Some("Takeover of Zanzibar"));
    sender.shutdown().await;
    reader.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn smime_mail_round_trips_through_the_servers() {
    let Some(pki) = Pki::new(&["erin", "frank"]) else {
        eprintln!("openssl is not installed; skipped");
        return;
    };
    let (Some(erin), Some(frank)) = (
        SmimeUser::new(&pki, "erin", &["frank"]).await,
        SmimeUser::new(&pki, "frank", &["erin"]).await,
    ) else {
        eprintln!("gpgsm is not installed; skipped");
        return;
    };
    let server = mail::shared().await;
    verifies_smime_signatures(server, &erin, &frank).await;
    decrypts_smime(server, &erin, &frank).await;
}

// ------------------------------------------------------------------------------------ DKIM

/// An RSA key for `OpenDKIM` (selector `mail`) and the TXT record that publishes it.
fn dkim_key() -> Option<(Vec<u8>, String)> {
    Command::new("openssl").arg("version").output().ok()?;
    let directory = TempDir::new().expect("dir");
    let dir = directory.path();
    let rsa = ["-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"];
    openssl(
        dir,
        &[&["genpkey"], &rsa[..], &["-out", "mail.private"]].concat(),
    );
    let public = [
        "-in",
        "mail.private",
        "-pubout",
        "-outform",
        "DER",
        "-out",
        "mail.der",
    ];
    openssl(dir, &[&["pkey"], &public[..]].concat());
    openssl(
        dir,
        &["base64", "-A", "-in", "mail.der", "-out", "mail.b64"],
    );
    let public = std::fs::read_to_string(dir.join("mail.b64")).expect("public key");
    let record = format!("v=DKIM1; k=rsa; p={}", public.trim());
    Some((
        std::fs::read(dir.join("mail.private")).expect("key"),
        record,
    ))
}

/// A mail server whose Postfix signs submitted mail of `example.test` with `key`.
async fn signing_server(key: Vec<u8>) -> MailServer {
    let domain = mail::DOMAIN;
    let tables = |name: &str, content: String| {
        (
            format!("/tmp/docker-mailserver/opendkim/{name}"),
            content.into_bytes(),
        )
    };
    let files = vec![
        tables(
            "KeyTable",
            format!(
                "mail._domainkey.{domain} {domain}:mail:/etc/opendkim/keys/{domain}/mail.private\n"
            ),
        ),
        tables(
            "SigningTable",
            format!("*@{domain} mail._domainkey.{domain}\n"),
        ),
        tables("TrustedHosts", "127.0.0.1\nlocalhost\n".to_owned()),
        (
            format!("/tmp/docker-mailserver/opendkim/keys/{domain}/mail.private"),
            key,
        ),
        // Hermod learns an Autocrypt key only if the signature covers the header, which
        // OpenDKIM's default list leaves out; the patch runs before the daemons start.
        (
            "/tmp/docker-mailserver/user-patches.sh".to_owned(),
            b"#!/bin/bash\necho 'SignHeaders From,Sender,Reply-To,Subject,Date,Message-ID,To,Cc,\
              MIME-Version,Content-Type,Content-Transfer-Encoding,In-Reply-To,References,\
              Autocrypt' >> /etc/opendkim.conf\n"
                .to_vec(),
        ),
    ];
    MailServer::start_with(&[("ENABLE_OPENDKIM", "1")], files).await
}

/// Mail sent through the signing server arrives with its DKIM signature, which Hermod checks
/// against the key in the authenticator's cache: DKIM and DMARC pass, aligned; a copy whose
/// body was changed on the way fails.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn dkim_signatures_of_the_server_are_checked() {
    let Some((key, record)) = dkim_key() else {
        eprintln!("openssl is not installed; skipped");
        return;
    };
    let server = signing_server(key).await;
    let data = TempDir::new().expect("dir");
    let sender = engine(
        data.path(),
        imap_account(&server, "grace"),
        Passwords::new(PASSWORD),
    );
    sender.sync(&account_id()).await.expect("sync");
    let plain = Protection::default();
    send(
        &sender,
        draft("heidi", "Invoice 42", "Pay 10 EUR.\n"),
        plain,
    )
    .await;
    let raw = arrives(&server, "heidi", "Invoice 42").await;
    assert_has(&raw, &["DKIM-Signature:", "d=example.test", "s=mail"]);
    let tampered = raw.replace("Pay 10 EUR.", "Pay 99 EUR.");
    server
        .deliver(
            "heidi",
            "INBOX",
            &tampered.replace("Invoice 42", "Invoice 43"),
        )
        .await;
    checks_dkim(&server, &record).await;
    sender.shutdown().await;
    server.remove().await;
}

/// An authenticator that knows the signing server's key and a DMARC policy for its domain.
fn dkim_authenticator(record: &str) -> MailAuthenticator {
    MailAuthenticator::offline()
        .and_then(|it| it.with_txt_record("mail._domainkey.example.test", Some(record)))
        .and_then(|it| it.with_txt_record("_dmarc.example.test", Some("v=DMARC1; p=reject")))
        // DMARC walks up the tree (RFC 9989): `test` has no policy.
        .and_then(|it| it.with_txt_record("_dmarc.test", None))
        .expect("authenticator")
}

async fn checks_dkim(server: &MailServer, record: &str) {
    let authenticator = dkim_authenticator(record);
    let mut account = imap_account(server, "heidi");
    account.authentication.check_dkim = true;
    let data = TempDir::new().expect("dir");
    let reader =
        engine(data.path(), account, Passwords::new(PASSWORD)).with_authentication(authenticator);
    reader.sync(&account_id()).await.expect("sync");
    let good = domain_check(&reader, "Invoice 42").await;
    let signature = &good.signatures[0];
    assert_eq!(
        (signature.domain.as_str(), signature.aligned),
        ("example.test", true)
    );
    assert_eq!(
        signature.outcome,
        DkimOutcome::Pass,
        "{:?}",
        signature.reason
    );
    let dmarc = good.dmarc.expect("DMARC");
    assert_eq!(
        (dmarc.outcome, dmarc.policy),
        (DmarcOutcome::Pass, DmarcPolicy::Reject)
    );

    let bad = domain_check(&reader, "Invoice 43").await;
    assert_eq!(bad.signatures[0].outcome, DkimOutcome::Fail);
    assert_eq!(bad.dmarc.expect("DMARC").outcome, DmarcOutcome::Fail);
    reader.shutdown().await;
}

async fn domain_check(reader: &Engine<TlsConnector>, subject: &str) -> DomainCheck {
    let id = MessageId(message(reader, "INBOX", subject).await.id);
    let checked = reader.verify_domain(id).await.expect("verify");
    let DomainVerification::Checked { check } = checked.verification else {
        panic!("not checked: {checked:?}");
    };
    check
}
