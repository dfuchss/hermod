//! Integration tests against the locally installed gpgsm with the fictional test PKI in
//! `tests/fixtures/smime`, each in a throwaway `GNUPGHOME` (never the user's keybox) from
//! [`hermod_gpg::testing`], whose pinentry answers with the fixtures' passphrase and never
//! shows anything. Skipped without gpgsm.

use std::path::{Path, PathBuf};
use std::process::Command;

use hermod_gpg::{
    CryptoBackend, EncryptRequest, Fingerprint, GpgError, GpgsmBackend, PassphrasePrompt,
    RecipientRequest, Resolution, RevocationCheck, RevocationChecks, SignatureStatus,
    SystemEnvironment, TrustLevel, find_gpgsm, testing::TestHome,
};

const OWNER: &str = "owner@example.invalid";
const ALICE: &str = "alice@example.invalid";
const MESSAGE: &[u8] = b"Content-Type: text/plain\r\n\r\nHello Alice.\r\n";

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/smime");
    std::fs::read(path.join(name)).expect("fixture")
}

/// A temporary `GnuPG` home with the test root trusted; daemons stopped on drop.
struct Home {
    gpgsm: PathBuf,
    directory: TestHome,
}

impl Home {
    async fn new() -> Option<Self> {
        let home = Self::untrusted()?;
        let root = home.backend().import(&fixture("root.pem")).await.ok()?;
        let trustlist = format!("{} S\n", root.fingerprints[0]);
        std::fs::write(home.path().join("trustlist.txt"), trustlist).expect("trustlist");
        home.import("intermediate.pem").await;
        Some(home)
    }

    /// A home that trusts no root.
    fn untrusted() -> Option<Self> {
        let gpgsm = find_gpgsm(None, &SystemEnvironment)?;
        let directory = TestHome::answering("hs", "hermod-test");
        Some(Self { gpgsm, directory })
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn backend(&self) -> GpgsmBackend {
        GpgsmBackend::discover(Some(&self.gpgsm), Some(self.path().to_path_buf()))
            .expect("gpgsm backend")
    }

    async fn import(&self, name: &str) -> Fingerprint {
        let summary = self.backend().import(&fixture(name)).await.expect("import");
        Fingerprint::parse(&summary.fingerprints[0]).expect("fingerprint")
    }

    /// Imports the owner's PKCS#12 file; returns the owner's certificate fingerprint.
    async fn import_owner(&self) -> Fingerprint {
        self.backend()
            .import_pkcs12(&fixture("owner.p12"), PassphrasePrompt::Allow)
            .await
            .expect("PKCS#12 import");
        let own = self.backend().list_keys(true).await.expect("secret keys");
        Fingerprint::parse(&own[0].fingerprint).expect("fingerprint")
    }
}

/// Input larger than any pipe buffer, with CRLF line ends and Ctrl-Z bytes (which Windows'
/// text mode would change or stop at), is signed and verified as it is, byte for byte.
#[tokio::test]
async fn a_large_binary_input_is_signed_and_verified_unchanged() {
    let Some(home) = Home::new().await else {
        return;
    };
    let owner = home.import_owner().await;
    let backend = home.backend();
    let message: Vec<u8> = b"Content-Type: application/octet-stream\r\n\r\n"
        .iter()
        .copied()
        .chain((0..6 * 1024 * 1024_usize).map(|index| [b'\r', b'\n', 0x1a, b'x'][index % 4]))
        .collect();
    let signature = backend
        .sign_detached(&message, &owner, PassphrasePrompt::Allow)
        .await
        .expect("sign");
    let verdicts = backend
        .verify_detached(&message, &signature.signature)
        .await
        .expect("verify");
    assert_eq!(verdicts[0].status, SignatureStatus::Good);
    let mut changed = message.clone();
    changed.retain(|&byte| byte != b'\r');
    let verdicts = backend
        .verify_detached(&changed, &signature.signature)
        .await
        .expect("verify");
    assert_ne!(verdicts[0].status, SignatureStatus::Good);
}

#[tokio::test]
async fn signs_and_verifies_with_a_trusted_chain() {
    let Some(home) = Home::new().await else {
        return;
    };
    let owner = home.import_owner().await;
    let backend = home.backend();
    let subject = backend.certificate_subject(&owner).await.expect("listing");
    assert!(
        subject
            .as_deref()
            .is_some_and(|subject| subject.contains("CN=")),
        "{subject:?}"
    );
    let signature = backend
        .sign_detached(MESSAGE, &owner, PassphrasePrompt::Allow)
        .await
        .expect("sign");
    assert_eq!(signature.micalg, "sha-256");
    let verdicts = backend
        .verify_detached(MESSAGE, &signature.signature)
        .await
        .expect("verify");
    assert_eq!(verdicts.len(), 1);
    let verdict = &verdicts[0];
    assert_eq!(verdict.status, SignatureStatus::Good);
    assert_eq!(verdict.trust, Some(TrustLevel::Fully));
    assert_eq!(verdict.revocation, RevocationCheck::Off);
    assert_eq!(verdict.primary_fingerprint.as_deref(), Some(owner.as_str()));
    assert_eq!(verdict.signer_user_ids[0].email, OWNER);
    assert!(verdict.signer_user_ids[0].validity.is_verified());
    assert!(
        verdict
            .issuer
            .as_deref()
            .is_some_and(|issuer| issuer.contains("Intermediate"))
    );

    let forged = backend
        .verify_detached(
            b"Content-Type: text/plain\r\n\r\nHello Mallory.\r\n",
            &signature.signature,
        )
        .await
        .expect("verify forged");
    assert_eq!(forged[0].status, SignatureStatus::Bad);
}

#[tokio::test]
async fn encrypts_and_decrypts_and_refuses_what_it_cannot() {
    let Some(home) = Home::new().await else {
        return;
    };
    let owner = home.import_owner().await;
    let alice = home.import("alice.pem").await;
    let backend = home.backend();
    let request = EncryptRequest {
        recipients: vec![alice.clone()],
        hidden_recipients: Vec::new(),
        encrypt_to_self: Some(owner),
        signer: None,
        prompt: PassphrasePrompt::Never,
    };
    let ciphertext = backend.encrypt(MESSAGE, &request).await.expect("encrypt");
    let decrypted = backend
        .decrypt(&ciphertext, PassphrasePrompt::Allow)
        .await
        .expect("decrypt");
    assert_eq!(decrypted.plaintext, MESSAGE);
    assert_eq!(decrypted.encrypted_to.len(), 2);

    let hidden = EncryptRequest {
        hidden_recipients: vec![alice.clone()],
        ..request.clone()
    };
    assert_eq!(
        backend.encrypt(MESSAGE, &hidden).await,
        Err(GpgError::CannotHideRecipients)
    );

    // Signed data is not encrypted, whatever gpgsm's DECRYPTION_OKAY says.
    let signature = backend
        .sign_detached(
            MESSAGE,
            request.encrypt_to_self.as_ref().expect("owner"),
            PassphrasePrompt::Allow,
        )
        .await
        .expect("sign");
    assert_eq!(
        backend
            .decrypt(&signature.signature, PassphrasePrompt::Never)
            .await,
        Err(GpgError::NotEncrypted)
    );
}

#[tokio::test]
async fn decrypts_openssl_mail_and_refuses_mail_for_others() {
    let Some(home) = Home::new().await else {
        return;
    };
    home.import_owner().await;
    let backend = home.backend();
    for (name, integrity_protected) in [
        ("openssl-enveloped.eml", false),
        ("openssl-authenveloped.eml", true),
    ] {
        let decrypted = backend
            .decrypt(&body_of(name), PassphrasePrompt::Allow)
            .await;
        if integrity_protected && decrypted.is_err() && !ksba_must_read_openssl_gcm(&home.gpgsm) {
            // An older libksba may fail to read OpenSSL's AES-GCM parameters: a refusal, fine.
            continue;
        }
        let decrypted = decrypted.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(
            String::from_utf8_lossy(&decrypted.plaintext).contains("fictional encrypted"),
            "{name}"
        );
        assert_eq!(decrypted.integrity_protected, integrity_protected, "{name}");
    }

    let other = Home::new().await.expect("gpgsm");
    let alice = other.import("alice.pem").await;
    let owner = other.import("owner.pem").await;
    let request = EncryptRequest {
        recipients: vec![alice],
        hidden_recipients: Vec::new(),
        encrypt_to_self: Some(owner),
        signer: None,
        prompt: PassphrasePrompt::Never,
    };
    let ciphertext = other
        .backend()
        .encrypt(MESSAGE, &request)
        .await
        .expect("encrypt");
    // The owner's key is here, but this home has no secret key: nothing to decrypt with.
    let refused = other
        .backend()
        .decrypt(&ciphertext, PassphrasePrompt::Never)
        .await;
    assert!(
        matches!(refused, Err(GpgError::NoSecretKey(_))),
        "{refused:?}"
    );
}

/// A passphrase that is not cached and may not be asked for fails at once.
#[tokio::test]
async fn background_work_never_asks_for_the_passphrase() {
    let Some(home) = Home::new().await else {
        return;
    };
    let owner = home.import_owner().await;
    home.directory.kill_daemons();
    let refused = home
        .backend()
        .sign_detached(MESSAGE, &owner, PassphrasePrompt::Never)
        .await;
    assert_eq!(refused, Err(GpgError::PassphraseNeeded));
}

#[tokio::test]
async fn only_certificates_with_a_valid_chain_are_recipients() {
    let Some(home) = Home::new().await else {
        return;
    };
    let alice = home.import("alice.pem").await;
    home.import("rogue-alice.pem").await;
    home.import("expired.pem").await;
    let backend = home.backend();
    let requests = [ALICE, "expired@example.invalid"].map(|address| RecipientRequest {
        address: address.to_owned(),
        pinned: None,
    });
    let resolutions = backend
        .resolve_recipients(&requests)
        .await
        .expect("resolve");
    let Resolution::Resolved(key) = &resolutions[0].resolution else {
        panic!("alice not resolved: {resolutions:?}");
    };
    assert_eq!(key.fingerprint, alice);
    assert!(key.verified);
    assert_eq!(resolutions[1].resolution, Resolution::NoKey);

    home.import("alice-renewed.pem").await;
    let resolutions = backend
        .resolve_recipients(&requests[..1])
        .await
        .expect("resolve");
    assert!(matches!(
        resolutions[0].resolution,
        Resolution::Ambiguous { .. }
    ));
}

#[tokio::test]
async fn verifies_opaque_signed_data() {
    let Some(home) = Home::new().await else {
        return;
    };
    let backend = home.backend();
    let opaque = body_of("opaque-signed.eml");
    let (content, verdicts) = backend.verify_opaque(&opaque).await.expect("opaque");
    assert!(String::from_utf8_lossy(&content).contains("opaque-signed: a fictional"));
    assert_eq!(verdicts[0].status, SignatureStatus::Good);
    assert_eq!(verdicts[0].trust, Some(TrustLevel::Fully));
    assert_eq!(verdicts[0].signer_user_ids[0].email, ALICE);
}

/// The fixtures' path, for gpgsm and dirmngr to read.
fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/smime")
        .join(name)
}

impl Home {
    /// Trusts the CRL test CA and lets dirmngr run without any network: it only knows the
    /// CRLs loaded into its cache.
    async fn with_crl_ca(self) -> Self {
        let root = self.backend().import(&fixture("crl-root.pem")).await;
        let root = root.expect("CRL root").fingerprints[0].clone();
        let trustlist =
            std::fs::read_to_string(self.path().join("trustlist.txt")).expect("trustlist");
        std::fs::write(
            self.path().join("trustlist.txt"),
            format!("{trustlist}{root} S\n"),
        )
        .expect("trustlist");
        std::fs::write(
            self.path().join("dirmngr.conf"),
            "disable-http\ndisable-ldap\n",
        )
        .expect("dirmngr.conf");
        self.import("crl-alice.pem").await;
        self
    }

    fn load_crl(&self, name: &str) {
        self.directory.launch("dirmngr");
        let status = Command::new(&self.gpgsm)
            .arg("--homedir")
            .arg(self.path())
            .args([
                "--batch",
                "--pinentry-mode",
                "error",
                "--call-dirmngr",
                "loadcrl",
            ])
            .arg(fixture_path(name))
            .status()
            .expect("gpgsm runs");
        assert!(status.success(), "loading {name}");
    }

    fn dirmngr_socket(&self) -> PathBuf {
        let output = Command::new(self.gpgsm.with_file_name("gpgconf"))
            .arg("--homedir")
            .arg(self.path())
            .args(["--list-dirs", "dirmngr-socket"])
            .output()
            .expect("gpgconf runs");
        PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
    }
}

#[tokio::test]
async fn online_checks_say_checked_only_after_a_crl_check() {
    let Some(home) = Home::new().await else {
        return;
    };
    let home = home.with_crl_ca().await;
    let online = home
        .backend()
        .with_revocation_checks(RevocationChecks::Online);
    let verify = |name: &str| {
        let (data, signature) = (fixture(name), fixture("crl-alice.p7s"));
        let online = online.clone();
        async move {
            let verdicts = online
                .verify_detached(&data, &signature)
                .await
                .expect("verify");
            verdicts[0].clone()
        }
    };
    home.load_crl("crl-good.der");
    let good = verify("crl-alice.txt").await;
    assert_eq!(good.status, SignatureStatus::Good);
    assert_eq!(good.trust, Some(TrustLevel::Fully));
    assert_eq!(good.revocation, RevocationCheck::Checked);

    // Alice's other certificate names no CRL: gpgsm skips the check without saying so.
    let (content, verdicts) = online
        .verify_opaque(&body_of("opaque-signed.eml"))
        .await
        .expect("opaque");
    assert!(String::from_utf8_lossy(&content).contains("opaque-signed"));
    assert_eq!(verdicts[0].trust, Some(TrustLevel::Fully));
    assert_eq!(verdicts[0].revocation, RevocationCheck::Off);

    home.load_crl("crl-revoked.der");
    let revoked = verify("crl-alice.txt").await;
    assert_ne!(revoked.trust, Some(TrustLevel::Fully));
    assert_eq!(revoked.trust_error, Some(94));
    assert_eq!(revoked.revocation, RevocationCheck::Off);
}

/// On Windows dirmngr must run before gpgsm (gpgsm loses its stderr when it starts one): a
/// verification that finds none checks offline and says so, it does not fail or claim a check.
#[cfg(windows)]
#[tokio::test]
async fn an_online_verification_without_dirmngr_says_unchecked() {
    let Some(home) = Home::new().await else {
        return;
    };
    let home = home.with_crl_ca().await;
    home.directory.kill_daemons();
    let configuration = home.path().join("dirmngr.conf");
    let working = std::fs::read(&configuration).expect("dirmngr.conf");
    // An option dirmngr does not know keeps it from starting.
    std::fs::write(&configuration, "no-such-option\n").expect("dirmngr.conf");
    let online = home
        .backend()
        .with_revocation_checks(RevocationChecks::Online);
    let verdicts = online
        .verify_detached(&fixture("crl-alice.txt"), &fixture("crl-alice.p7s"))
        .await
        .expect("verify");
    assert_eq!(verdicts[0].status, SignatureStatus::Good);
    assert!(
        matches!(verdicts[0].revocation, RevocationCheck::Unavailable(_)),
        "{:?}",
        verdicts[0].revocation
    );
    // A dirmngr that failed at once is not remembered: once it works, it is used.
    std::fs::write(&configuration, working).expect("dirmngr.conf");
    home.load_crl("crl-good.der");
    let verdicts = online
        .verify_detached(&fixture("crl-alice.txt"), &fixture("crl-alice.p7s"))
        .await
        .expect("verify");
    assert_eq!(verdicts[0].revocation, RevocationCheck::Checked);
}

#[tokio::test]
async fn offline_checks_never_start_dirmngr() {
    let Some(home) = Home::new().await else {
        return;
    };
    let home = home.with_crl_ca().await;
    let owner = home.import_owner().await;
    let backend = home.backend();
    let verdicts = backend
        .verify_detached(&fixture("crl-alice.txt"), &fixture("crl-alice.p7s"))
        .await
        .expect("verify");
    assert_eq!(verdicts[0].trust, Some(TrustLevel::Fully));
    assert_eq!(verdicts[0].revocation, RevocationCheck::Off);
    let alice = Fingerprint::parse(&verdicts[0].primary_fingerprint.clone().expect("signer"))
        .expect("fingerprint");
    let request = EncryptRequest {
        recipients: vec![alice],
        hidden_recipients: Vec::new(),
        encrypt_to_self: Some(owner),
        signer: None,
        prompt: PassphrasePrompt::Never,
    };
    backend.encrypt(MESSAGE, &request).await.expect("encrypt");
    backend.list_keys(false).await.expect("list");
    assert!(
        !home.dirmngr_socket().exists(),
        "dirmngr was started offline"
    );
}

/// Hermod never makes gpg-agent ask whether to trust a root CA (one click would trust it for
/// all S/MIME): not when verifying a signature from an unknown root, nor when importing,
/// signing, encrypting or decrypting with a certificate whose root is not trusted.
#[tokio::test]
async fn no_operation_asks_to_trust_a_root() {
    let Some(home) = Home::untrusted() else {
        return;
    };
    home.directory.allow_recorded_trust_questions();
    home.import("root.pem").await;
    home.import("intermediate.pem").await;
    let owner = home.import_owner().await;
    let backend = home.backend();

    let (_, verdicts) = backend
        .verify_opaque(&body_of("opaque-signed.eml"))
        .await
        .expect("verify");
    assert_ne!(verdicts[0].trust, Some(TrustLevel::Fully));
    let signed = backend
        .sign_detached(MESSAGE, &owner, PassphrasePrompt::Allow)
        .await;
    let request = EncryptRequest {
        recipients: vec![owner.clone()],
        hidden_recipients: Vec::new(),
        encrypt_to_self: Some(owner),
        signer: None,
        prompt: PassphrasePrompt::Allow,
    };
    let encrypted = backend.encrypt(MESSAGE, &request).await;
    let decrypted = backend
        .decrypt(&body_of("openssl-enveloped.eml"), PassphrasePrompt::Allow)
        .await;

    let requests = home.directory.pinentry_requests();
    assert!(
        !requests.iter().any(|request| request == "CONFIRM"),
        "asked {requests:?}; signed {signed:?}, encrypted {encrypted:?}, decrypted {decrypted:?}"
    );
    let trustlist = std::fs::read_to_string(home.path().join("trustlist.txt")).unwrap_or_default();
    assert!(
        trustlist.lines().all(|line| line.trim().is_empty()
            || line.starts_with('#')
            || line == "include-default"),
        "{trustlist}"
    );
    assert!(signed.is_err(), "signed with an untrusted chain");
    assert!(encrypted.is_err(), "encrypted to an untrusted chain");
}

/// Hermod's output stays DER and goes to the recipients asked for, even if the user's
/// gpgsm.conf asks for armor and extra recipients.
#[tokio::test]
async fn the_users_gpgsm_conf_changes_neither_format_nor_recipients() {
    let Some(home) = Home::new().await else {
        return;
    };
    let owner = home.import_owner().await;
    let alice = home.import("alice.pem").await;
    std::fs::write(
        home.path().join("gpgsm.conf"),
        format!("armor\nencrypt-to {alice}\n"),
    )
    .expect("gpgsm.conf");
    let backend = home.backend();
    let signature = backend
        .sign_detached(MESSAGE, &owner, PassphrasePrompt::Allow)
        .await
        .expect("sign");
    assert_eq!(signature.signature.first(), Some(&0x30), "not DER");
    let request = EncryptRequest {
        recipients: vec![owner.clone()],
        hidden_recipients: Vec::new(),
        encrypt_to_self: Some(owner),
        signer: None,
        prompt: PassphrasePrompt::Never,
    };
    let ciphertext = backend.encrypt(MESSAGE, &request).await.expect("encrypt");
    assert_eq!(ciphertext.first(), Some(&0x30), "not DER");
    let decrypted = backend
        .decrypt(&ciphertext, PassphrasePrompt::Allow)
        .await
        .expect("decrypt");
    assert_eq!(
        decrypted.encrypted_to.len(),
        1,
        "{:?}",
        decrypted.encrypted_to
    );
}

/// The base64 body of a single-part fixture mail, decoded.
fn body_of(name: &str) -> Vec<u8> {
    let text = String::from_utf8(fixture(name)).expect("ASCII");
    let (_, body) = text.split_once("\r\n\r\n").expect("headers");
    base64_decode(body)
}

fn base64_decode(text: &str) -> Vec<u8> {
    use base64::Engine as _;
    let compact: String = text.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact)
        .expect("base64")
}

/// EFAIL: `EnvelopedData` encrypted with AES-256-CBC, relabelled as `AuthEnvelopedData` with a
/// made-up MAC. gpgsm decrypts it without complaint, as CBC has no tag to check, so the content
/// type alone must not make it count as integrity protected. Some older libksba versions read no
/// `AuthEnvelopedData` at all (an error, as safe), others decrypt it like a new one (1.6.7 of
/// Gpg4win); either way it is never integrity protected.
#[tokio::test]
async fn cbc_relabelled_as_auth_enveloped_data_is_not_integrity_protected() {
    let Some(home) = Home::new().await else {
        return;
    };
    home.import_owner().await;
    let relabelled = as_auth_enveloped(&body_of("openssl-enveloped.eml"));
    let decrypted = home
        .backend()
        .decrypt(&relabelled, PassphrasePrompt::Allow)
        .await;
    if decrypted.is_err() && !ksba_must_read_openssl_gcm(&home.gpgsm) {
        return;
    }
    let decrypted = decrypted.expect("gpgsm decrypts CBC as AuthEnvelopedData");
    assert!(String::from_utf8_lossy(&decrypted.plaintext).contains("fictional encrypted"));
    assert!(!decrypted.integrity_protected);
}

/// `id-envelopedData` (1.2.840.113549.1.7.3) and `id-ct-authEnvelopedData`
/// (1.2.840.113549.1.9.16.1.23), as the bytes of the OIDs.
const ENVELOPED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x03];
const AUTH_ENVELOPED_DATA: &[u8] = &[
    0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x10, 0x01, 0x17,
];

/// The DER `EnvelopedData` `enveloped` (as OpenSSL writes it: no originator, no unprotected
/// attributes) as `AuthEnvelopedData` with the same recipients and encrypted content and a MAC
/// of zeros.
fn as_auth_enveloped(enveloped: &[u8]) -> Vec<u8> {
    let (_, content_info, _) = der_element(enveloped);
    let (_, content_type, rest) = der_element(content_info);
    assert_eq!(content_type, ENVELOPED_DATA);
    let (_, explicit, _) = der_element(rest);
    let (_, fields, _) = der_element(explicit);
    let (_, _, rest) = der_element(fields);
    let (_, _, encrypted_content_info) = der_element(rest);
    let recipient_infos = &rest[..rest.len() - encrypted_content_info.len()];
    let auth_enveloped = [
        der(0x02, &[0]),
        recipient_infos.to_vec(),
        encrypted_content_info.to_vec(),
        der(0x04, &[0; 16]),
    ]
    .concat();
    let content = der(0xa0, &der(0x30, &auth_enveloped));
    der(0x30, &[der(0x06, AUTH_ENVELOPED_DATA), content].concat())
}

/// The tag, the content and the bytes after the DER element at the start of `der`.
fn der_element(der: &[u8]) -> (u8, &[u8], &[u8]) {
    let (tag, length) = (der[0], der[1]);
    let (length, start) = if length < 0x80 {
        (usize::from(length), 2)
    } else {
        let count = usize::from(length & 0x7f);
        let length = der[2..2 + count]
            .iter()
            .fold(0, |length, &byte| length * 0x100 + usize::from(byte));
        (length, 2 + count)
    };
    (tag, &der[start..start + length], &der[start + length..])
}

/// A DER element.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let length = u32::try_from(content.len()).expect("length").to_be_bytes();
    let mut element = vec![tag];
    if content.len() < 0x80 {
        element.push(length[3]);
    } else {
        let skip = length.iter().take_while(|&&byte| byte == 0).count();
        element.push(0x80 | u8::try_from(length.len() - skip).expect("count"));
        element.extend_from_slice(&length[skip..]);
    }
    element.extend_from_slice(content);
    element
}

/// Whether `gpgsm`'s libksba is one (1.9 or later) that must read OpenSSL's AES-GCM
/// `AuthEnvelopedData`, so that failing to is a test failure: 1.9.2 (macOS) reads it, 1.8.0
/// (Fedora 45) fails with "error getting IV: Buffer too short", and what older ones read differs
/// from version to version.
fn ksba_must_read_openssl_gcm(gpgsm: &Path) -> bool {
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

/// The DER of the algorithm identifier of AES-256-GCM (2.16.840.1.101.3.4.1.46).
const AES_256_GCM: &[u8] = &[
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2e,
];

/// Why Hermod sends S/MIME as `EnvelopedData` (shown as text only, EFAIL) and not as
/// `AuthEnvelopedData`: gpgsm's GCM encryption (2.5.20 and later) is not RFC 5084. Its
/// parameters are a bare 16-byte nonce instead of the `GCMParameters` sequence (OpenSSL cannot
/// read them) and it pads the content as for CBC, so even gpgsm's own decryption returns the
/// padding as part of the message. When this test fails, gpgsm got fixed: encrypt with
/// `--cipher-algo AES256-GCM` from then on.
#[tokio::test]
async fn gpgsm_gcm_encryption_is_not_usable_yet() {
    let Some(home) = Home::new().await else {
        return;
    };
    let owner = home.import_owner().await;
    // A file, not stdin: gpgsm on Windows reads stdin as text.
    let message = home.path().join("message.txt");
    std::fs::write(&message, MESSAGE).expect("message file");
    let output = Command::new(&home.gpgsm)
        .arg("--homedir")
        .arg(home.path())
        .args(["--batch", "--no-tty", "--pinentry-mode", "error"])
        .args(["--cipher-algo", "AES256-GCM", "--recipient", owner.as_str()])
        .args(["--encrypt", "--output", "-"])
        .arg(&message)
        .stderr(std::process::Stdio::null())
        .output()
        .expect("gpgsm encrypts");
    if !output.status.success() {
        // gpgsm before 2.5.20 (2.4.9 on Fedora 45) has no GCM encryption at all.
        return;
    }
    let ciphertext = output.stdout;
    let parameters = ciphertext
        .windows(AES_256_GCM.len())
        .position(|window| window == AES_256_GCM)
        .and_then(|at| ciphertext.get(at + AES_256_GCM.len()).copied())
        .expect("AES-256-GCM");
    let decrypted = home
        .backend()
        .decrypt(&ciphertext, PassphrasePrompt::Allow)
        .await
        .expect("decrypt");
    assert!(decrypted.integrity_protected);
    let padded = decrypted.plaintext.starts_with(MESSAGE) && decrypted.plaintext != MESSAGE;
    let bare_nonce = parameters == 0x04;
    assert!(
        padded || bare_nonce,
        "gpgsm now writes RFC 5084 AES-GCM: let GpgsmBackend::encrypt use it"
    );
}
