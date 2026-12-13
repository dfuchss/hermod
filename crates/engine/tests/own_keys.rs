//! The own key setup through the engine, with real gpg in throwaway `GNUPGHOME`s (never the
//! user's keyring) whose pinentry is a script answering with a test passphrase. Skipped when gpg
//! is not installed.

use std::path::PathBuf;
use std::process::Command;

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, Error, GpgBackend,
    ImapServer, Incoming, OpenPgpSettings, Sender, SmtpServer,
};
use hermod_gpg::testing::TestHome;
use hermod_protocol::{Identity, NewOwnKey, OwnKeyChoice};
use tempfile::TempDir;

const ME: &str = "alice@example.org";
const OTHER_IDENTITY: &str = "alice@club.example";
const PASSPHRASE: &str = "correct-Horse-battery-42";

struct Home {
    gpg: PathBuf,
    home: TestHome,
}

impl Home {
    fn new() -> Option<Self> {
        let gpg = hermod_gpg::find_gpg(None, &hermod_gpg::SystemEnvironment)?;
        Some(Self {
            gpg,
            home: TestHome::answering("hk", PASSPHRASE),
        })
    }

    fn backend(&self) -> GpgBackend {
        GpgBackend::discover(Some(&self.gpg), Some(self.home.path().to_path_buf()))
            .expect("gpg backend")
    }

    /// A key without passphrase (no pinentry); returns its fingerprint.
    fn unprotected_key(&self, user_id: &str, expiry: &str) -> String {
        let output = Command::new(&self.gpg)
            .arg("--homedir")
            .arg(self.home.path())
            .args([
                "--batch",
                "--no-tty",
                "--status-fd",
                "1",
                "--passphrase",
                "",
            ])
            .args(["--pinentry-mode", "loopback", "--quick-gen-key", user_id])
            .args(["default", "default", expiry])
            .output()
            .expect("gpg runs");
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("[GNUPG:] KEY_CREATED "))
            .and_then(|rest| rest.split_whitespace().nth(1))
            .expect("KEY_CREATED")
            .to_owned()
    }

    /// The armored export of `fingerprint`, with its secret key if `secret`.
    fn export(&self, fingerprint: &str, secret: bool) -> Vec<u8> {
        let output = Command::new(&self.gpg)
            .arg("--homedir")
            .arg(self.home.path())
            .args([
                "--batch",
                "--no-tty",
                "--pinentry-mode",
                "loopback",
                "--passphrase",
                "",
            ])
            .args([
                "--armor",
                if secret {
                    "--export-secret-keys"
                } else {
                    "--export"
                },
            ])
            .arg(fingerprint)
            .output()
            .expect("gpg runs");
        assert!(output.status.success());
        output.stdout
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
    _directory: TempDir,
    engine: Engine<FakeConnector>,
    home: Home,
}

impl Setup {
    fn new() -> Option<Self> {
        let home = Home::new()?;
        let directory = TempDir::new().expect("temp dir");
        let engine = Engine::open(
            directory.path(),
            vec![account()],
            FakeConnector(FakeServer::new(CONDSTORE_MOVE_UIDPLUS)),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_crypto(home.backend());
        Some(Self {
            _directory: directory,
            engine,
            home,
        })
    }
}

fn new_key(email: &str) -> NewOwnKey {
    NewOwnKey {
        name: "Alice".to_owned(),
        email: email.to_owned(),
        expires_in_days: Some(730),
    }
}

#[tokio::test]
async fn creates_and_chooses_a_key_for_an_account_without_one() {
    let Some(setup) = Setup::new() else { return };
    let engine = &setup.engine;
    let own = engine.own_keys(&account_id()).await.unwrap();
    assert!(own.available);
    assert_eq!(own.addresses, [ME]);
    assert_eq!(own.name, "Alice");
    assert_eq!(own.keys, Vec::new());

    let created = engine
        .create_own_key(&account_id(), new_key(ME))
        .await
        .unwrap();
    assert_eq!(created.user_ids, ["Alice <alice@example.org>"]);
    assert!(!created.expiring_soon);
    assert!(
        setup
            .home
            .home
            .pinentry_requests()
            .iter()
            .any(|request| request == "GETPIN"),
        "the passphrase comes from the pinentry"
    );

    let choice = OwnKeyChoice {
        fingerprint: created.fingerprint.clone(),
        sign_by_default: true,
        encrypt_by_default: false,
    };
    engine.use_own_key(&account_id(), choice).await.unwrap();
    let security = engine.account_security(&account_id()).unwrap();
    assert_eq!(
        security.signing_key.as_deref(),
        Some(created.fingerprint.as_str())
    );
    assert!(security.openpgp.sign);
    assert!(
        !security.openpgp.encrypt,
        "encryption stays off unless chosen"
    );
    let own = engine.own_keys(&account_id()).await.unwrap();
    assert_eq!(
        own.configured.as_deref(),
        Some(created.fingerprint.as_str())
    );
    assert!(own.sign_by_default);
}

#[tokio::test]
async fn refuses_keys_for_foreign_addresses_and_unknown_fingerprints() {
    let Some(setup) = Setup::new() else { return };
    let engine = &setup.engine;
    let error = engine
        .create_own_key(&account_id(), new_key("mallory@example.org"))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::OwnKey(_)), "{error}");
    let foreign = setup.home.unprotected_key("Bob <bob@example.org>", "never");
    let choice = OwnKeyChoice {
        fingerprint: foreign,
        ..OwnKeyChoice::default()
    };
    assert!(engine.use_own_key(&account_id(), choice).await.is_err());
    assert_eq!(
        engine.account_security(&account_id()).unwrap().signing_key,
        None
    );
}

#[tokio::test]
async fn counts_keys_for_the_identities_too() {
    let Some(setup) = Setup::new() else { return };
    let engine = &setup.engine;
    let identities = vec![
        Identity {
            name: Some("Alice".to_owned()),
            email: ME.to_owned(),
            new_mail_signature: None,
            reply_signature: None,
            default: true,
        },
        Identity {
            name: Some("Alice".to_owned()),
            email: OTHER_IDENTITY.to_owned(),
            new_mail_signature: None,
            reply_signature: None,
            default: false,
        },
    ];
    engine
        .set_identities(&account_id(), identities)
        .await
        .unwrap();
    let key = setup
        .home
        .unprotected_key(&format!("Alice <{OTHER_IDENTITY}>"), "2y");
    let own = engine.own_keys(&account_id()).await.unwrap();
    assert_eq!(own.addresses, [ME, OTHER_IDENTITY]);
    assert_eq!(own.keys.len(), 1);
    assert_eq!(own.keys[0].fingerprint, key);
}

#[tokio::test]
async fn imports_only_a_secret_key_for_the_account() {
    let Some(setup) = Setup::new() else { return };
    let Some(other) = Home::new() else { return };
    let engine = &setup.engine;
    let mine = other.unprotected_key("Alice <alice@example.org>", "2y");
    let bobs = other.unprotected_key("Bob <bob@example.org>", "2y");

    let public_only = engine
        .import_own_key(&account_id(), &other.export(&mine, false))
        .await
        .unwrap_err();
    assert!(
        public_only.to_string().contains("no secret key"),
        "{public_only}"
    );
    let foreign = engine
        .import_own_key(&account_id(), &other.export(&bobs, true))
        .await
        .unwrap_err();
    assert!(
        foreign.to_string().contains("none of the addresses"),
        "{foreign}"
    );
    assert_eq!(
        engine.own_keys(&account_id()).await.unwrap().keys,
        Vec::new()
    );
    let keyring = setup.home.backend();
    let listed = hermod_gpg::CryptoBackend::list_keys(&keyring, false)
        .await
        .unwrap();
    assert_eq!(listed, Vec::new(), "nothing was imported");

    let mut mixed = other.export(&mine, true);
    mixed.extend(other.export(&bobs, false));
    let smuggled = engine
        .import_own_key(&account_id(), &mixed)
        .await
        .unwrap_err();
    assert!(smuggled.to_string().contains("other keys"), "{smuggled}");
    assert_eq!(
        hermod_gpg::CryptoBackend::list_keys(&keyring, false)
            .await
            .unwrap(),
        Vec::new(),
        "nothing was imported"
    );

    let imported = engine
        .import_own_key(&account_id(), &other.export(&mine, true))
        .await
        .unwrap();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].fingerprint, mine);
}

#[tokio::test]
async fn exports_the_public_and_the_secret_key() {
    let Some(setup) = Setup::new() else { return };
    let engine = &setup.engine;
    let created = engine
        .create_own_key(&account_id(), new_key(ME))
        .await
        .unwrap();
    let public = engine
        .export_own_key(&account_id(), &created.fingerprint, false)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&public).contains("BEGIN PGP PUBLIC KEY BLOCK"));
    let secret = engine
        .export_own_key(&account_id(), &created.fingerprint, true)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&secret).contains("BEGIN PGP PRIVATE KEY BLOCK"));
}

#[tokio::test]
async fn warns_once_the_own_key_expires_within_thirty_days() {
    let Some(setup) = Setup::new() else { return };
    let engine = &setup.engine;
    assert_eq!(engine.own_key_warnings().await.unwrap(), Vec::new());
    let key = setup
        .home
        .unprotected_key("Alice <alice@example.org>", "10d");
    let own = engine.own_keys(&account_id()).await.unwrap();
    assert!(own.keys[0].expiring_soon);
    let warnings = engine.own_key_warnings().await.unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].account, "work");
    assert_eq!(warnings[0].fingerprint, key);
}

#[tokio::test]
async fn without_gpg_there_is_nothing_to_set_up() {
    let directory = TempDir::new().expect("temp dir");
    let engine = Engine::open(
        directory.path(),
        vec![account()],
        FakeConnector(FakeServer::new(CONDSTORE_MOVE_UIDPLUS)),
        EngineSettings::default(),
    )
    .expect("open engine");
    let own = engine.own_keys(&account_id()).await.unwrap();
    assert!(!own.available);
    assert_eq!(own.addresses, [ME]);
    assert!(
        engine
            .create_own_key(&account_id(), new_key(ME))
            .await
            .is_err()
    );
    assert_eq!(engine.own_key_warnings().await.unwrap(), Vec::new());
}
