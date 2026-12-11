//! The own key setup against the locally installed gpg, each test in a throwaway `GNUPGHOME`
//! from [`hermod_gpg::testing`] (never the user's keyring), whose pinentry is a script that
//! answers with a test passphrase and shows nothing. Skipped when gpg is not installed.

use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use hermod_gpg::testing::TestHome;
use hermod_gpg::{
    CryptoBackend, DEFAULT_TIMEOUT, Fingerprint, GpgBackend, NewKey, ProcessRunner,
    SystemEnvironment, Validity, effective_expiry, expires_within, find_gpg, own_key_candidates,
};

const ALICE: &str = "alice@example.org";
const PASSPHRASE: &str = "correct-Horse-battery-42";
const DAY: i64 = 86_400;

struct Home {
    gpg: PathBuf,
    home: TestHome,
}

impl Home {
    /// `None` (test skipped) without gpg. Its pinentry answers with [`PASSPHRASE`].
    fn new() -> Option<Self> {
        let gpg = find_gpg(None, &SystemEnvironment)?;
        Some(Self {
            gpg,
            home: TestHome::answering("hk", PASSPHRASE),
        })
    }

    fn backend(&self) -> GpgBackend {
        GpgBackend::new(ProcessRunner::new(
            self.gpg.clone(),
            Some(self.home.path().to_path_buf()),
            DEFAULT_TIMEOUT,
        ))
    }

    /// Runs gpg in the home without any pinentry; returns stdout.
    fn gpg(&self, arguments: &[&str], input: Option<&[u8]>) -> Vec<u8> {
        use std::io::Write;
        let mut child = Command::new(&self.gpg)
            .arg("--homedir")
            .arg(self.home.path())
            .args(["--batch", "--no-tty", "--yes"])
            .args(arguments)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("gpg runs");
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(input.unwrap_or_default()).expect("stdin");
        drop(stdin);
        let output = child.wait_with_output().expect("gpg finishes");
        assert!(
            output.status.success(),
            "gpg {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    /// A key without passphrase (`--passphrase ''` with loopback: no pinentry); `extra` goes
    /// before the command (e.g. a faked system time). Returns its fingerprint.
    fn unprotected_key(&self, user_id: &str, expiry: &str, extra: &[&str]) -> String {
        let mut arguments = vec![
            "--status-fd",
            "1",
            "--passphrase",
            "",
            "--pinentry-mode",
            "loopback",
        ];
        arguments.extend_from_slice(extra);
        arguments.extend_from_slice(&["--quick-gen-key", user_id, "default", "default", expiry]);
        String::from_utf8(self.gpg(&arguments, None))
            .expect("status")
            .lines()
            .find_map(|line| line.strip_prefix("[GNUPG:] KEY_CREATED "))
            .and_then(|rest| rest.split_whitespace().nth(1))
            .expect("KEY_CREATED")
            .to_owned()
    }

    /// Revokes a key with the revocation certificate gpg made with it.
    fn revoke(&self, fingerprint: &str) {
        let certificate = std::fs::read_to_string(
            self.home
                .path()
                .join("openpgp-revocs.d")
                .join(format!("{fingerprint}.rev")),
        )
        .expect("revocation certificate");
        // gpg disarms the stored certificate with a leading colon.
        let armed = certificate.replace(
            ":-----BEGIN PGP PUBLIC KEY BLOCK-----",
            "-----BEGIN PGP PUBLIC KEY BLOCK-----",
        );
        self.gpg(&["--import"], Some(armed.as_bytes()));
    }
}

fn now() -> i64 {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    i64::try_from(seconds).expect("time")
}

fn alice(days: Option<u32>) -> NewKey {
    NewKey {
        name: "Alice Liddell".to_owned(),
        email: ALICE.to_owned(),
        expires_in_days: days,
    }
}

#[tokio::test]
async fn creates_a_protected_key_through_the_pinentry() {
    let Some(home) = Home::new() else { return };
    let backend = home.backend();
    let fingerprint = backend.generate_key(&alice(Some(730))).await.unwrap();
    assert!(
        home.home
            .pinentry_requests()
            .iter()
            .any(|request| request == "GETPIN"),
        "the passphrase comes from the pinentry"
    );
    let keys = backend.list_keys(true).await.unwrap();
    let key = keys
        .iter()
        .find(|key| key.fingerprint == fingerprint.as_str())
        .expect("the new key is a secret key");
    assert_eq!(key.user_ids[0].text, "Alice Liddell <alice@example.org>");
    assert!(key.can_sign && key.can_encrypt);
    assert!(key.subkeys.iter().any(|subkey| subkey.can_encrypt));
    let expires = key.expires.expect("an expiry");
    assert!((expires - now() - 730 * DAY).abs() < DAY);
    assert_eq!(
        own_key_candidates(keys, &[ALICE.to_owned()], now()).len(),
        1
    );
}

#[tokio::test]
async fn a_cancelled_passphrase_makes_no_key() {
    let Some(home) = Home::new() else { return };
    home.home.set_passphrase(None);
    let backend = home.backend();
    assert!(backend.generate_key(&alice(None)).await.is_err());
    assert_eq!(backend.list_keys(true).await.unwrap(), Vec::new());
}

#[tokio::test]
async fn finds_only_valid_secret_keys_for_the_address() {
    let Some(home) = Home::new() else { return };
    let valid = home.unprotected_key("Alice <alice@example.org>", "2y", &[]);
    home.unprotected_key(
        "Alice <alice@example.org>",
        "1y",
        &["--faked-system-time", "20200101T000000!"],
    );
    let revoked = home.unprotected_key("Alice (old) <alice@example.org>", "never", &[]);
    home.revoke(&revoked);
    home.unprotected_key("Bob <bob@example.org>", "never", &[]);
    home.unprotected_key("Mallory <m@evil.org> <alice@example.org>", "never", &[]);
    let keys = home.backend().list_keys(true).await.unwrap();
    assert!(keys.iter().any(|key| key.validity == Validity::Revoked));
    let candidates = own_key_candidates(keys, &["Alice@Example.org".to_owned()], now());
    let found: Vec<&str> = candidates
        .iter()
        .map(|key| key.fingerprint.as_str())
        .collect();
    assert_eq!(found, [valid.as_str()]);
}

#[tokio::test]
async fn warns_of_a_key_that_expires_soon() {
    let Some(home) = Home::new() else { return };
    home.unprotected_key("Alice <alice@example.org>", "10d", &[]);
    home.unprotected_key("Alice <alice@example.org>", "1y", &[]);
    let keys = home.backend().list_keys(true).await.unwrap();
    let soon: Vec<bool> = keys
        .iter()
        .map(|key| expires_within(key, now(), 30 * DAY))
        .collect();
    assert_eq!(soon, [true, false]);
}

#[tokio::test]
async fn warns_of_an_encryption_subkey_that_expires_before_its_key() {
    let Some(home) = Home::new() else { return };
    let fingerprint = home.unprotected_key("Alice <alice@example.org>", "1y", &[]);
    let backend = home.backend();
    let keys = backend.list_keys(true).await.unwrap();
    assert!(!expires_within(&keys[0], now(), 30 * DAY));
    let encryption = keys[0]
        .subkeys
        .iter()
        .find(|subkey| subkey.can_encrypt)
        .expect("an encryption subkey")
        .fingerprint
        .clone();
    home.gpg(
        &[
            "--passphrase",
            "",
            "--pinentry-mode",
            "loopback",
            "--quick-set-expire",
            &fingerprint,
            "10d",
            &encryption,
        ],
        None,
    );
    let keys = backend.list_keys(true).await.unwrap();
    assert!(expires_within(&keys[0], now(), 30 * DAY));
    let expires = effective_expiry(&keys[0], now()).expect("an expiry");
    assert!((expires - now() - 10 * DAY).abs() < DAY);
}

#[tokio::test]
async fn exports_and_imports_a_key_with_its_secret() {
    let Some(home) = Home::new() else { return };
    let Some(other) = Home::new() else { return };
    let backend = home.backend();
    let fingerprint = backend.generate_key(&alice(Some(365))).await.unwrap();

    let public = backend.export_key(&fingerprint, None).await.unwrap();
    assert!(String::from_utf8_lossy(&public).contains("BEGIN PGP PUBLIC KEY BLOCK"));
    let shown = backend.inspect_key_file(&public).await.unwrap();
    assert!(!shown[0].is_secret, "a public key is no own key");

    let secret = backend.export_secret_key(&fingerprint).await.unwrap();
    assert!(String::from_utf8_lossy(&secret).contains("BEGIN PGP PRIVATE KEY BLOCK"));
    let target = other.backend();
    let shown = target.inspect_key_file(&secret).await.unwrap();
    assert_eq!(shown.len(), 1);
    assert!(shown[0].is_secret);
    assert_eq!(shown[0].fingerprint, fingerprint.as_str());
    assert!(
        target.list_keys(true).await.unwrap().is_empty(),
        "inspecting imports nothing"
    );

    let summary = target
        .import_secret_key(&secret, &[ALICE.to_owned()])
        .await
        .unwrap();
    assert_eq!(summary.fingerprints[0], fingerprint.as_str());
    let imported = target.list_keys(true).await.unwrap();
    assert_eq!(imported[0].fingerprint, fingerprint.as_str());
}

#[tokio::test]
async fn refuses_files_without_keys() {
    let Some(home) = Home::new() else { return };
    let backend = home.backend();
    assert!(backend.inspect_key_file(b"no key here").await.is_err());
    assert!(
        backend
            .import_secret_key(b"no key here", &[ALICE.to_owned()])
            .await
            .is_err()
    );
    let missing = Fingerprint::parse("5116578A7D44604D375E84915AA36DA296B7E534").unwrap();
    assert!(backend.export_secret_key(&missing).await.is_err());
}

#[tokio::test]
async fn imports_only_the_user_ids_for_the_addresses() {
    let Some(source) = Home::new() else { return };
    let Some(target) = Home::new() else { return };
    let fingerprint = source.unprotected_key("Alice <alice@example.org>", "2y", &[]);
    source.gpg(
        &[
            "--passphrase",
            "",
            "--pinentry-mode",
            "loopback",
            "--quick-add-uid",
            &fingerprint,
            "Bob <bob@example.org>",
        ],
        None,
    );
    let secret = source.gpg(&["--armor", "--export-secret-keys", &fingerprint], None);
    let backend = target.backend();
    let shown = backend.inspect_key_file(&secret).await.unwrap();
    assert_eq!(shown[0].user_ids.len(), 2);
    backend
        .import_secret_key(&secret, &["Alice@Example.org".to_owned()])
        .await
        .unwrap();
    let imported = backend.list_keys(true).await.unwrap();
    let user_ids: Vec<&str> = imported[0]
        .user_ids
        .iter()
        .map(|user_id| user_id.text.as_str())
        .collect();
    assert_eq!(user_ids, ["Alice <alice@example.org>"]);

    let bobs = source.unprotected_key("Bob <bob@example.org>", "2y", &[]);
    let foreign = source.gpg(&["--armor", "--export-secret-keys", &bobs], None);
    assert!(
        backend
            .import_secret_key(&foreign, &[ALICE.to_owned()])
            .await
            .is_err(),
        "a key without a user ID for the addresses is not imported"
    );
    assert_eq!(backend.list_keys(false).await.unwrap().len(), 1);
}

#[tokio::test]
async fn refuses_a_key_file_with_a_key_it_cannot_read_an_address_from() {
    let Some(source) = Home::new() else { return };
    let mine = source.unprotected_key("Alice <alice@example.org>", "2y", &[]);
    let hidden = source.unprotected_key("Mallory (no address)", "2y", &[]);
    let both = source.gpg(&["--armor", "--export-secret-keys", &mine, &hidden], None);
    assert!(source.backend().inspect_key_file(&both).await.is_err());
}
