//! Integration tests against the locally installed gpgsm with the fictional test PKI in
//! `tests/fixtures/smime`, each in a throwaway `GNUPGHOME` (never the user's keybox). The agent
//! gets a pinentry that answers with the fixtures' passphrase. Skipped without gpgsm.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use hermod_gpg::{
    CryptoBackend, EncryptRequest, Fingerprint, GpgError, GpgsmBackend, PassphrasePrompt,
    RecipientRequest, Resolution, SignatureStatus, SystemEnvironment, TrustLevel, find_gpgsm,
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
    directory: tempfile::TempDir,
}

impl Home {
    async fn new() -> Option<Self> {
        let gpgsm = find_gpgsm(None, &SystemEnvironment)?;
        // Short path: gpg-agent's socket path must stay below ~104 bytes on macOS.
        let directory = tempfile::Builder::new()
            .prefix("hs")
            .tempdir_in("/tmp")
            .expect("temporary GnuPG home");
        let home = Self { gpgsm, directory };
        home.answer_passphrase_prompts();
        let root = home.backend().import(&fixture("root.pem")).await.ok()?;
        let trustlist = format!("{} S\n", root.fingerprints[0]);
        std::fs::write(home.path().join("trustlist.txt"), trustlist).expect("trustlist");
        home.backend()
            .import(&fixture("intermediate.pem"))
            .await
            .expect("intermediate");
        Some(home)
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn backend(&self) -> GpgsmBackend {
        GpgsmBackend::discover(Some(&self.gpgsm), Some(self.path().to_path_buf()))
            .expect("gpgsm backend")
    }

    /// A pinentry that answers every passphrase prompt with `hermod-test`.
    fn answer_passphrase_prompts(&self) {
        let pinentry = self.path().join("pinentry.sh");
        let script = "#!/bin/sh\necho 'OK ready'\nwhile read -r line; do\n  case \"$line\" in\n    \
                      GETPIN*) echo 'D hermod-test'; echo OK;;\n    BYE*) echo OK; exit 0;;\n    \
                      *) echo OK;;\n  esac\ndone\n";
        std::fs::write(&pinentry, script).expect("pinentry script");
        std::fs::set_permissions(&pinentry, std::fs::Permissions::from_mode(0o700))
            .expect("executable");
        let configuration = format!("pinentry-program {}\n", pinentry.display());
        std::fs::write(self.path().join("gpg-agent.conf"), configuration).expect("agent conf");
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

impl Drop for Home {
    fn drop(&mut self) {
        let _ = Command::new(self.gpgsm.with_file_name("gpgconf"))
            .arg("--homedir")
            .arg(self.path())
            .args(["--kill", "all"])
            .status();
    }
}

#[tokio::test]
async fn signs_and_verifies_with_a_trusted_chain() {
    let Some(home) = Home::new().await else {
        return;
    };
    let owner = home.import_owner().await;
    let backend = home.backend();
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
    assert!(!verdict.revocation_checked);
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
        encrypt_to_self: owner,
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
        .sign_detached(MESSAGE, &request.encrypt_to_self, PassphrasePrompt::Allow)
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
    for name in ["openssl-enveloped.eml", "openssl-authenveloped.eml"] {
        let der = body_of(name);
        let decrypted = backend
            .decrypt(&der, PassphrasePrompt::Allow)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(
            String::from_utf8_lossy(&decrypted.plaintext).contains("fictional encrypted"),
            "{name}"
        );
    }

    let other = Home::new().await.expect("gpgsm");
    let alice = other.import("alice.pem").await;
    let owner = other.import("owner.pem").await;
    let request = EncryptRequest {
        recipients: vec![alice],
        hidden_recipients: Vec::new(),
        encrypt_to_self: owner,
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
    let _ = Command::new(home.gpgsm.with_file_name("gpgconf"))
        .arg("--homedir")
        .arg(home.path())
        .args(["--kill", "gpg-agent"])
        .status();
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
