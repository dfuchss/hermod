//! Integration tests against the locally installed gpg, each in a throwaway `GNUPGHOME` (never
//! the user's keyring) from [`hermod_gpg::testing`], whose pinentry never shows anything.
//! Skipped when gpg is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use hermod_gpg::{
    CryptoBackend, DEFAULT_TIMEOUT, EncryptRequest, Fingerprint, GpgBackend, GpgError,
    PassphrasePrompt, ProcessRunner, RecipientRequest, Resolution, SignatureStatus, StatusEvent,
    SystemEnvironment, TrustLevel, find_gpg,
};

const ALICE: &str = "alice@example.org";
const BOB: &str = "bob@example.org";
const MESSAGE: &[u8] = b"Hello Bob,\r\nthis is signed.\r\n";

/// A temporary `GnuPG` home; its daemons are killed and the directory removed on drop.
struct TestHome {
    gpg: PathBuf,
    directory: hermod_gpg::testing::TestHome,
}

impl TestHome {
    /// `None` (test skipped) when gpg is not installed.
    fn new() -> Option<Self> {
        let gpg = find_gpg(None, &SystemEnvironment)?;
        Some(Self {
            gpg,
            directory: hermod_gpg::testing::TestHome::new("hg"),
        })
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn backend(&self) -> GpgBackend {
        GpgBackend::new(self.runner())
    }

    fn runner(&self) -> ProcessRunner {
        ProcessRunner::new(
            self.gpg.clone(),
            Some(self.path().to_path_buf()),
            DEFAULT_TIMEOUT,
        )
    }

    fn gpg(&self, arguments: &[&str]) -> Vec<u8> {
        let output = Command::new(&self.gpg)
            .arg("--homedir")
            .arg(self.path())
            .args(["--batch", "--no-tty", "--pinentry-mode", "error"])
            .args(arguments)
            .output()
            .expect("gpg runs");
        assert!(
            output.status.success(),
            "gpg {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    /// Generates a key for `email` and returns its fingerprint.
    fn generate_key(&self, email: &str, passphrase: &str) -> Fingerprint {
        let user_id = format!("Test <{email}>");
        self.gpg(&[
            "--passphrase",
            passphrase,
            "--pinentry-mode",
            "loopback",
            "--quick-gen-key",
            &user_id,
            "default",
            "default",
            "never",
        ]);
        let listing = String::from_utf8(self.gpg(&["--with-colons", "--list-keys", email]))
            .expect("UTF-8 listing");
        let fingerprint = listing
            .lines()
            .find_map(|line| line.strip_prefix("fpr:"))
            .and_then(|rest| rest.split(':').nth(8))
            .expect("fingerprint record");
        Fingerprint::parse(fingerprint).expect("valid fingerprint")
    }

    fn export(&self, fingerprint: &Fingerprint) -> Vec<u8> {
        self.gpg(&["--armor", "--export", fingerprint.as_str()])
    }

    fn kill_agent(&self) {
        self.directory.kill_daemons();
    }
}

fn encrypt_request(
    recipient: &Fingerprint,
    own: &Fingerprint,
    signer: Option<&Fingerprint>,
) -> EncryptRequest {
    EncryptRequest {
        recipients: vec![recipient.clone()],
        hidden_recipients: Vec::new(),
        encrypt_to_self: Some(own.clone()),
        signer: signer.cloned(),
        prompt: PassphrasePrompt::Never,
    }
}

#[tokio::test]
async fn status_lines_arrive_on_stderr_while_the_log_goes_to_the_log_file() {
    let Some(home) = TestHome::new() else { return };
    let alice = home.generate_key(ALICE, "");
    let signature = home
        .backend()
        .sign_detached(MESSAGE, &alice, PassphrasePrompt::Never)
        .await
        .unwrap();
    let signature_path = home.path().join("message.sig");
    std::fs::write(&signature_path, &signature.signature).unwrap();
    let output = home
        .runner()
        .run(
            [
                "--verify".as_ref(),
                signature_path.as_os_str(),
                "-".as_ref(),
            ],
            MESSAGE,
        )
        .await
        .unwrap();
    assert!(output.has(|event| matches!(event, StatusEvent::GoodSig { .. })));
    assert!(output.status.iter().all(
        |event| !matches!(event, StatusEvent::Unknown { keyword, .. } if keyword.starts_with("gpg"))
    ));
    assert!(output.log.contains("Good signature"), "log: {}", output.log);
}

#[tokio::test]
async fn sign_and_verify_detached_good_and_tampered() {
    let Some(home) = TestHome::new() else { return };
    let alice = home.generate_key(ALICE, "");
    let backend = home.backend();
    let signature = backend
        .sign_detached(MESSAGE, &alice, PassphrasePrompt::Never)
        .await
        .unwrap();
    assert!(
        signature.micalg.starts_with("pgp-sha"),
        "{}",
        signature.micalg
    );

    let verdicts = backend
        .verify_detached(MESSAGE, &signature.signature)
        .await
        .unwrap();
    assert_eq!(verdicts.len(), 1);
    let verdict = &verdicts[0];
    assert_eq!(verdict.status, SignatureStatus::Good);
    assert_eq!(verdict.primary_fingerprint.as_deref(), Some(alice.as_str()));
    assert_eq!(verdict.trust, Some(TrustLevel::Ultimate));
    assert!(
        verdict
            .signer_user_ids
            .iter()
            .any(|user_id| user_id.email == ALICE)
    );

    let tampered = backend
        .verify_detached(b"Hello Bob,\r\nthis is forged.\r\n", &signature.signature)
        .await
        .unwrap();
    assert_eq!(tampered[0].status, SignatureStatus::Bad);
}

#[tokio::test]
async fn encrypt_and_decrypt_round_trip() {
    let Some(home) = TestHome::new() else { return };
    let alice = home.generate_key(ALICE, "");
    let bob = home.generate_key(BOB, "");
    let backend = home.backend();
    let ciphertext = backend
        .encrypt(MESSAGE, &encrypt_request(&bob, &alice, None))
        .await
        .unwrap();
    assert!(ciphertext.starts_with(b"-----BEGIN PGP MESSAGE-----"));
    let decrypted = backend
        .decrypt(&ciphertext, PassphrasePrompt::Never)
        .await
        .unwrap();
    assert_eq!(decrypted.plaintext, MESSAGE);
    assert_eq!(decrypted.encrypted_to.len(), 2);
    assert_eq!(decrypted.signatures, Vec::new());
}

#[tokio::test]
async fn sign_and_encrypt_then_decrypt_shows_a_good_signature() {
    let Some(home) = TestHome::new() else { return };
    let alice = home.generate_key(ALICE, "");
    let bob = home.generate_key(BOB, "");
    let backend = home.backend();
    let request = encrypt_request(&bob, &alice, Some(&alice));
    let ciphertext = backend.encrypt(MESSAGE, &request).await.unwrap();
    let decrypted = backend
        .decrypt(&ciphertext, PassphrasePrompt::Never)
        .await
        .unwrap();
    assert_eq!(decrypted.plaintext, MESSAGE);
    assert_eq!(decrypted.signatures.len(), 1);
    assert_eq!(decrypted.signatures[0].status, SignatureStatus::Good);
    assert_eq!(
        decrypted.signatures[0].primary_fingerprint.as_deref(),
        Some(alice.as_str())
    );
}

#[tokio::test]
async fn an_unknown_signer_is_reported_as_unknown_key() {
    let Some(signer_home) = TestHome::new() else {
        return;
    };
    let Some(other_home) = TestHome::new() else {
        return;
    };
    let alice = signer_home.generate_key(ALICE, "");
    let signature = signer_home
        .backend()
        .sign_detached(MESSAGE, &alice, PassphrasePrompt::Never)
        .await
        .unwrap();
    let verdicts = other_home
        .backend()
        .verify_detached(MESSAGE, &signature.signature)
        .await
        .unwrap();
    assert_eq!(verdicts[0].status, SignatureStatus::UnknownKey);
    assert_eq!(
        verdicts[0].signer_fingerprint.as_deref(),
        Some(alice.as_str())
    );
    assert_eq!(verdicts[0].signer_user_ids, Vec::new());
}

/// With no agent running (as after a login), the first operations that ask for the passphrase
/// get it from the pinentry and succeed at once, without a retry.
#[tokio::test]
async fn the_first_prompts_succeed_while_no_agent_runs() {
    let Some(home) = TestHome::new() else { return };
    let bob = home.generate_key(BOB, "a-passphrase");
    let ciphertext = home.gpg(&[
        "--trust-model",
        "always",
        "--armor",
        "--encrypt",
        "--recipient",
        bob.as_str(),
    ]);
    home.directory.set_passphrase(Some("a-passphrase"));
    home.kill_agent();
    let backend = home.backend();
    backend
        .decrypt(&ciphertext, PassphrasePrompt::Allow)
        .await
        .expect("the first decryption");
    assert_eq!(home.directory.pinentry_requests(), ["GETPIN"]);
    home.kill_agent();
    let signature = backend
        .sign_detached(MESSAGE, &bob, PassphrasePrompt::Allow)
        .await
        .expect("the first signature");
    assert_eq!(home.directory.pinentry_requests(), ["GETPIN", "GETPIN"]);
    let verdicts = backend
        .verify_detached(MESSAGE, &signature.signature)
        .await
        .expect("verify");
    assert_eq!(verdicts[0].status, SignatureStatus::Good);
}

#[tokio::test]
async fn a_passphrase_protected_key_fails_fast_without_pinentry() {
    let Some(home) = TestHome::new() else { return };
    let bob = home.generate_key(BOB, "a passphrase");
    let backend = home.backend();
    let ciphertext = home.gpg(&[
        "--trust-model",
        "always",
        "--armor",
        "--encrypt",
        "--recipient",
        bob.as_str(),
    ]);
    // Forget the passphrase cached while generating the key.
    home.kill_agent();
    let started = Instant::now();
    let result = backend.decrypt(&ciphertext, PassphrasePrompt::Never).await;
    assert_eq!(result, Err(GpgError::PassphraseNeeded));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn imported_keys_resolve_as_unverified_and_can_be_encrypted_to() {
    let Some(sender_home) = TestHome::new() else {
        return;
    };
    let Some(bob_home) = TestHome::new() else {
        return;
    };
    let alice = sender_home.generate_key(ALICE, "");
    let bob = bob_home.generate_key(BOB, "");
    let backend = sender_home.backend();

    let summary = backend.import(&bob_home.export(&bob)).await.unwrap();
    assert_eq!(summary.fingerprints, [bob.as_str()]);
    assert_eq!(summary.imported, 1);

    let request = RecipientRequest {
        address: "Bob@Example.org".into(),
        pinned: None,
    };
    let resolutions = backend.resolve_recipients(&[request]).await.unwrap();
    let Resolution::Resolved(key) = &resolutions[0].resolution else {
        panic!("not resolved: {resolutions:?}");
    };
    assert_eq!(key.fingerprint, bob);
    assert!(!key.verified);

    let ciphertext = backend
        .encrypt(MESSAGE, &encrypt_request(&bob, &alice, None))
        .await
        .unwrap();
    let decrypted = bob_home
        .backend()
        .decrypt(&ciphertext, PassphrasePrompt::Never)
        .await
        .unwrap();
    assert_eq!(decrypted.plaintext, MESSAGE);
}

#[tokio::test]
async fn decrypting_garbage_or_signed_only_data_fails() {
    let Some(home) = TestHome::new() else { return };
    let alice = home.generate_key(ALICE, "");
    let backend = home.backend();
    let garbage = backend
        .decrypt(b"not a pgp message", PassphrasePrompt::Never)
        .await;
    assert!(
        matches!(garbage, Err(GpgError::DecryptionFailed(_))),
        "{garbage:?}"
    );
    let signed = home.gpg(&[
        "--armor",
        "--sign",
        "--local-user",
        alice.as_str(),
        "--output",
        "-",
    ]);
    let result = backend.decrypt(&signed, PassphrasePrompt::Never).await;
    assert_eq!(result, Err(GpgError::NotEncrypted));
}

#[tokio::test]
async fn a_user_id_with_two_addresses_never_counts_for_the_second_one() {
    let Some(home) = TestHome::new() else { return };
    let user_id = format!("Mallory <m@evil.org> <{ALICE}>");
    home.gpg(&[
        "--passphrase",
        "",
        "--pinentry-mode",
        "loopback",
        "--quick-gen-key",
        &user_id,
        "default",
        "default",
        "never",
    ]);
    let backend = home.backend();
    let request = RecipientRequest {
        address: ALICE.into(),
        pinned: None,
    };
    let resolutions = backend.resolve_recipients(&[request]).await.unwrap();
    assert_eq!(resolutions[0].resolution, Resolution::NoKey);
    assert_eq!(backend.list_keys(false).await.unwrap(), Vec::new());
}

#[tokio::test]
async fn a_revoked_older_user_id_does_not_make_the_key_unusable() {
    let Some(home) = TestHome::new() else { return };
    let bob = home.generate_key(BOB, "");
    let current_user_id = format!("Bob Current <{BOB}>");
    home.gpg(&["--quick-add-uid", bob.as_str(), &current_user_id]);
    home.gpg(&["--quick-revoke-uid", bob.as_str(), &format!("Test <{BOB}>")]);
    let request = RecipientRequest {
        address: BOB.into(),
        pinned: None,
    };
    let resolutions = home.backend().resolve_recipients(&[request]).await.unwrap();
    let Resolution::Resolved(key) = &resolutions[0].resolution else {
        panic!("not resolved: {resolutions:?}");
    };
    assert_eq!(key.fingerprint, bob);
    assert!(key.verified);
}

#[tokio::test]
async fn two_unverified_keys_for_an_address_need_a_choice() {
    let Some(sender_home) = TestHome::new() else {
        return;
    };
    let Some(bob_home) = TestHome::new() else {
        return;
    };
    let Some(impostor_home) = TestHome::new() else {
        return;
    };
    let bob = bob_home.generate_key(BOB, "");
    let impostor = impostor_home.generate_key(BOB, "");
    let backend = sender_home.backend();
    backend.import(&bob_home.export(&bob)).await.unwrap();
    backend
        .import(&impostor_home.export(&impostor))
        .await
        .unwrap();
    let request = RecipientRequest {
        address: BOB.into(),
        pinned: None,
    };
    let resolutions = backend.resolve_recipients(&[request]).await.unwrap();
    let Resolution::Ambiguous { candidates } = &resolutions[0].resolution else {
        panic!("not ambiguous: {resolutions:?}");
    };
    assert_eq!(candidates.len(), 2);
}

#[tokio::test]
async fn sign_and_encrypt_by_an_unknown_signer_still_decrypts() {
    let Some(signer_home) = TestHome::new() else {
        return;
    };
    let Some(bob_home) = TestHome::new() else {
        return;
    };
    let alice = signer_home.generate_key(ALICE, "");
    let bob = bob_home.generate_key(BOB, "");
    let backend = signer_home.backend();
    backend.import(&bob_home.export(&bob)).await.unwrap();
    let request = encrypt_request(&bob, &alice, Some(&alice));
    let ciphertext = backend.encrypt(MESSAGE, &request).await.unwrap();
    let decrypted = bob_home
        .backend()
        .decrypt(&ciphertext, PassphrasePrompt::Never)
        .await
        .unwrap();
    assert_eq!(decrypted.plaintext, MESSAGE);
    assert_eq!(decrypted.signatures[0].status, SignatureStatus::UnknownKey);
}

#[tokio::test]
async fn the_home_directory_is_the_configured_one() {
    let Some(home) = TestHome::new() else { return };
    assert_eq!(
        home.runner().home_directory().await.as_deref(),
        Some(home.path())
    );
}

#[tokio::test]
async fn an_export_for_an_address_keeps_only_its_user_ids() {
    let Some(source_home) = TestHome::new() else {
        return;
    };
    let Some(target_home) = TestHome::new() else {
        return;
    };
    let bob = source_home.generate_key(BOB, "");
    source_home.gpg(&["--quick-add-uid", bob.as_str(), "Other <other@example.net>"]);
    let armored = source_home
        .backend()
        .export_key(&bob, Some("BOB@example.org"))
        .await
        .unwrap();
    let target = target_home.backend();
    target.import(&armored).await.unwrap();
    let keys = target.list_keys(false).await.unwrap();
    let emails: Vec<&str> = keys[0]
        .user_ids
        .iter()
        .map(|user_id| user_id.email.as_str())
        .collect();
    assert_eq!(emails, [BOB]);
}

#[tokio::test]
async fn hidden_recipients_get_no_key_id_but_can_decrypt() {
    let Some(home) = TestHome::new() else { return };
    let alice = home.generate_key(ALICE, "");
    let bob = home.generate_key(BOB, "");
    let carol = home.generate_key("carol@example.org", "");
    let backend = home.backend();
    let mut request = encrypt_request(&bob, &alice, None);
    request.hidden_recipients = vec![carol.clone()];
    let ciphertext = backend.encrypt(MESSAGE, &request).await.unwrap();

    let decrypted = backend
        .decrypt(&ciphertext, PassphrasePrompt::Never)
        .await
        .unwrap();
    assert_eq!(decrypted.plaintext, MESSAGE);
    // Bob and Alice are named by their key IDs, Carol (Bcc) only by the wildcard key ID.
    assert_eq!(decrypted.encrypted_to.len(), 3);
    assert!(
        decrypted
            .encrypted_to
            .contains(&"0000000000000000".to_owned())
    );
    let carol_listing =
        String::from_utf8(home.gpg(&["--with-colons", "--list-keys", carol.as_str()])).unwrap();
    for subkey_id in carol_listing
        .lines()
        .filter(|line| line.starts_with("sub:"))
        .filter_map(|line| line.split(':').nth(4))
    {
        assert!(
            !decrypted.encrypted_to.iter().any(|id| id == subkey_id),
            "Carol's key ID leaked"
        );
    }

    // Carol can still decrypt: only her secret key is left in the keyring.
    home.gpg(&["--yes", "--delete-secret-keys", alice.as_str()]);
    home.gpg(&["--yes", "--delete-secret-keys", bob.as_str()]);
    let for_carol = backend
        .decrypt(&ciphertext, PassphrasePrompt::Never)
        .await
        .unwrap();
    assert_eq!(for_carol.plaintext, MESSAGE);
}

/// With `auto-key-import` in the user's gpg.conf, checking a signature would import the key the
/// sender embedded in it; a key that arrives that way must never reach the keyring.
#[tokio::test]
async fn verifying_never_imports_a_key_embedded_in_the_signature() {
    let (Some(sender), Some(reader)) = (TestHome::new(), TestHome::new()) else {
        return;
    };
    let mallory = sender.generate_key("mallory@example.org", "");
    let message = sender.path().join("message");
    let signature = sender.path().join("signature");
    std::fs::write(&message, MESSAGE).expect("message file");
    sender.gpg(&[
        "--include-key-block",
        "--local-user",
        mallory.as_str(),
        "--output",
        signature.to_str().expect("UTF-8 path"),
        "--detach-sign",
        message.to_str().expect("UTF-8 path"),
    ]);
    let signature = std::fs::read(signature).expect("signature file");
    std::fs::write(reader.path().join("gpg.conf"), "auto-key-import\n").expect("gpg.conf");

    let verdicts = reader
        .backend()
        .verify_detached(MESSAGE, &signature)
        .await
        .expect("verify");
    assert_eq!(verdicts[0].status, SignatureStatus::UnknownKey);
    let keys = reader.backend().list_keys(false).await.expect("list keys");
    assert_eq!(keys.len(), 0, "{keys:?}");
}

#[tokio::test]
async fn autocrypt_keydata_is_read_without_importing_it() {
    let (Some(alice_home), Some(bob_home)) = (TestHome::new(), TestHome::new()) else {
        return;
    };
    let bob = bob_home.generate_key(BOB, "");
    bob_home.gpg(&["--quick-add-uid", bob.as_str(), "Other <other@example.org>"]);
    let keydata = bob_home
        .backend()
        .export_autocrypt_key(&bob, BOB)
        .await
        .unwrap();
    assert!(!keydata.starts_with(b"-----"), "binary, not armored");

    let backend = alice_home.backend();
    let shown = backend.show_keys(&keydata).await.unwrap();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].fingerprint, bob.as_str());
    // Minimal: only the user ID for the address, and a usable encryption subkey.
    assert_eq!(shown[0].user_ids.len(), 1, "{:?}", shown[0].user_ids);
    assert_eq!(shown[0].user_ids[0].email, BOB);
    assert!(shown[0].can_encrypt);
    // Nothing was imported.
    assert_eq!(backend.list_keys(false).await.unwrap().len(), 0);
}

#[tokio::test]
async fn encrypting_to_keydata_leaves_the_keyring_alone() {
    let (Some(alice_home), Some(bob_home)) = (TestHome::new(), TestHome::new()) else {
        return;
    };
    let alice = alice_home.generate_key(ALICE, "");
    let bob = bob_home.generate_key(BOB, "");
    let keydata = bob_home
        .backend()
        .export_autocrypt_key(&bob, BOB)
        .await
        .unwrap();
    let backend = alice_home.backend();
    let ciphertext = backend
        .encrypt_with_keys(MESSAGE, &encrypt_request(&bob, &alice, None), &[keydata])
        .await
        .unwrap();
    let keys = backend.list_keys(false).await.unwrap();
    assert_eq!(keys.len(), 1, "only Alice's own key");
    // Bob and Alice can both read it.
    let decrypted = bob_home
        .backend()
        .decrypt(&ciphertext, PassphrasePrompt::Never)
        .await
        .unwrap();
    assert_eq!(decrypted.plaintext, MESSAGE);
    let own = backend
        .decrypt(&ciphertext, PassphrasePrompt::Never)
        .await
        .unwrap();
    assert_eq!(own.plaintext, MESSAGE);
}
