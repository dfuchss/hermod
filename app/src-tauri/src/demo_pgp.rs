//! `OpenPGP` for demo mode: throwaway `GnuPG` homes with fictional keys (no passphrases), so the
//! demo's signed and encrypted messages go through the real verification and decryption, and
//! the compose window shows every recipient key state. Robin's keyring is one home; the
//! contacts' keys are made in a second one and only their public keys are imported into
//! Robin's (keys made in a home count as the owner's own and would all be trusted). The user's
//! own `GnuPG` home is never used; both homes' agents are stopped when the app quits.

use crate::state::AppConnector;
use hermod_engine::{AccountId, Engine, GpgBackend};
use hermod_protocol::{NewOwnKey, OwnKey};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// The folder of both homes: short (gpg-agent's socket path must stay below ~104 bytes on
/// macOS) and named after the process, so demo apps of parallel test runs keep apart. Removed
/// when the app quits ([`shut_down`]).
fn demo_folder() -> &'static Path {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    FOLDER.get_or_init(|| PathBuf::from(format!("/tmp/hermod-demo-{}", std::process::id())))
}

fn robin_home() -> PathBuf {
    demo_folder().join("robin")
}

fn contacts_home() -> PathBuf {
    demo_folder().join("contacts")
}

/// The sender's own key (both demo accounts' addresses).
pub(crate) const ROBIN: [&str; 2] = ["robin@larkspur.example", "robin.vale@fjordmail.example"];

/// Keys Robin verified (signed locally): their signatures are green.
const VERIFIED: [(&str, &str); 3] = [
    ("Mara Lindqvist", "mara@larkspur.example"),
    ("Larkspur IT", "it-desk@larkspur.example"),
    ("Grace Adeyemi", "grace@northwind-energy.example"),
];
/// Keys nobody verified: usable, but flagged.
const UNVERIFIED: [(&str, &str); 1] = [("Tobias Okafor", "tobias@larkspur.example")];
/// Ines got a new (verified) key; the old one is pinned, so sending to her needs a
/// confirmation.
pub(crate) const INES: &str = "ines.moreau@ferrowpike.example";
/// A shared mailbox whose secret key is in Robin's keyring behind a passphrase
/// ([`BOARD_PASSPHRASE`]): mail to it stays locked until the user asks to decrypt it.
pub(crate) const BOARD: &str = "board@larkspur.example";
const BOARD_PASSPHRASE: &str = "hermod-demo";
/// Teo has two unverified keys: the user must choose one.
const TEO: &str = "teo.marsh@ferrowpike.example";

/// One `GnuPG` home.
struct Keyring {
    gpg: PathBuf,
    home: PathBuf,
}

impl Keyring {
    /// An empty home at `home` (an old one is stopped and removed first).
    fn fresh(gpg: &Path, home: PathBuf) -> Option<Self> {
        stop_agent(gpg, &home);
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).ok()?;
        restrict_permissions(demo_folder());
        restrict_permissions(&home);
        Some(Self {
            gpg: gpg.to_path_buf(),
            home,
        })
    }

    fn run(&self, arguments: &[&str], input: &[u8]) -> Option<Vec<u8>> {
        let mut command = Command::new(&self.gpg);
        command
            .arg("--homedir")
            .arg(&self.home)
            .args(["--batch", "--no-tty", "--quiet", "--yes"])
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        no_window(&mut command);
        let mut child = command.spawn().ok()?;
        child.stdin.take()?.write_all(input).ok()?;
        let output = child.wait_with_output().ok()?;
        output.status.success().then_some(output.stdout)
    }

    /// Generates a key without passphrase; returns its fingerprint.
    fn generate(&self, name: &str, email: &str) -> Option<String> {
        self.generate_protected(name, email, "")
    }

    /// Generates a key with `passphrase`; returns its fingerprint (`KEY_CREATED` status).
    fn generate_protected(&self, name: &str, email: &str, passphrase: &str) -> Option<String> {
        let user_id = format!("{name} <{email}>");
        self.generate_with(&user_id, ["default", "never"], passphrase)
    }

    /// Generates a key for `user_id` with the algorithm and expiry `[algorithm, expiry]` and
    /// `passphrase` (on the command line: no pinentry); returns its fingerprint.
    fn generate_with(
        &self,
        user_id: &str,
        [algorithm, expiry]: [&str; 2],
        passphrase: &str,
    ) -> Option<String> {
        let arguments = [
            "--status-fd",
            "1",
            "--passphrase",
            passphrase,
            "--pinentry-mode",
            "loopback",
            "--quick-gen-key",
            "--",
            user_id,
            algorithm,
            "default",
            expiry,
        ];
        String::from_utf8(self.run(&arguments, b"")?)
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("[GNUPG:] KEY_CREATED "))
            .and_then(|rest| rest.split_whitespace().nth(1))
            .map(str::to_owned)
    }
}

/// The demo's keyrings.
pub(crate) struct DemoGpg {
    robin: Keyring,
    contacts: Keyring,
    /// Ines's old key, to pin once the engine runs.
    pub ines_old_key: Option<String>,
}

impl DemoGpg {
    /// Creates both homes with every demo key; `None` if gpg is not installed or fails.
    pub(crate) fn create() -> Option<Self> {
        let backend = GpgBackend::discover(None, None).ok()?;
        let gpg = backend.runner().program();
        let mut demo = Self {
            robin: Keyring::fresh(gpg, robin_home())?,
            contacts: Keyring::fresh(gpg, contacts_home())?,
            ines_old_key: None,
        };
        demo.generate_keys()?;
        Some(demo)
    }

    fn generate_keys(&mut self) -> Option<()> {
        let robin = self.robin.generate("Robin Vale", ROBIN[0])?;
        let second_address = format!("Robin Vale <{}>", ROBIN[1]);
        self.robin
            .run(&["--quick-add-uid", &robin, &second_address], b"")?;
        for (name, email) in VERIFIED {
            self.contact(name, email, true)?;
        }
        for (name, email) in UNVERIFIED {
            self.contact(name, email, false)?;
        }
        self.ines_old_key = Some(self.contact("Ines Moreau", INES, false)?);
        self.contact("Ines Moreau", INES, true)?;
        self.contact("Teo Marsh", TEO, false)?;
        self.contact("Teo Marsh (laptop)", TEO, false)?;
        self.robin
            .generate_protected("Larkspur Board", BOARD, BOARD_PASSPHRASE)?;
        // The agent forgets the passphrase it cached while making the board key.
        stop_agent(&self.robin.gpg, &self.robin.home);
        Some(())
    }

    /// Makes a contact's key and imports its public key into Robin's keyring; `verified` signs
    /// it with Robin's key. Returns the fingerprint.
    fn contact(&self, name: &str, email: &str, verified: bool) -> Option<String> {
        let key = self.contacts.generate(name, email)?;
        let public = self.contacts.run(&["--armor", "--export", &key], b"")?;
        self.robin.run(&["--import"], &public)?;
        if verified {
            self.robin.run(&["--quick-lsign-key", &key], b"")?;
        }
        Some(key)
    }

    /// An armored detached signature of `data` by the contact `signer`.
    pub(crate) fn sign(&self, signer: &str, data: &[u8]) -> Option<Vec<u8>> {
        self.contacts.run(
            &[
                "--armor",
                "--digest-algo",
                "SHA256",
                "--detach-sign",
                "--local-user",
                signer,
            ],
            data,
        )
    }

    /// `data` encrypted to `recipient` (armored).
    pub(crate) fn encrypt(&self, recipient: &str, data: &[u8]) -> Option<Vec<u8>> {
        self.robin.run(
            &[
                "--armor",
                "--trust-model",
                "always",
                "--encrypt",
                "--recipient",
                recipient,
            ],
            data,
        )
    }

    /// The backend the demo engine uses: Robin's keyring.
    pub(crate) fn backend(&self) -> Option<GpgBackend> {
        GpgBackend::discover(Some(&self.robin.gpg), Some(self.robin.home.clone())).ok()
    }
}

/// Makes a key for one of the demo account's addresses like the engine's `create_own_key`, but
/// with the demo passphrase (`hermod-demo`) on the command line: the demo shows no pinentry.
pub(crate) async fn create_own_key(
    engine: &Engine<AppConnector>,
    account: &AccountId,
    request: NewOwnKey,
) -> Result<OwnKey, String> {
    let new_key = engine
        .new_own_key(account, request)
        .map_err(|error| error.to_string())?;
    let user_id = new_key.user_id().map_err(|error| error.to_string())?;
    let expiry = new_key
        .expires_in_days
        .map_or_else(|| "never".to_owned(), |days| format!("{days}d"));
    let gpg = GpgBackend::discover(None, None)
        .map_err(|error| error.to_string())?
        .runner()
        .program()
        .to_path_buf();
    let made = tauri::async_runtime::spawn_blocking(move || {
        let keyring = Keyring {
            gpg,
            home: robin_home(),
        };
        keyring.generate_with(&user_id, ["future-default", &expiry], BOARD_PASSPHRASE)
    })
    .await
    .map_err(|error| error.to_string())?;
    let fingerprint = made.ok_or("gpg could not make the demo key")?;
    engine
        .own_key_of(account, &fingerprint)
        .await
        .map_err(|error| error.to_string())
}

/// Stops the demo homes' gpg-agents (and keyboxd, dirmngr) when the app quits, and removes
/// them.
pub(crate) fn shut_down() {
    if let Ok(backend) = GpgBackend::discover(None, None) {
        for home in [robin_home(), contacts_home()] {
            stop_agent(backend.runner().program(), &home);
        }
    }
    let _ = std::fs::remove_dir_all(demo_folder());
}

fn stop_agent(gpg: &Path, home: &Path) {
    let mut command = Command::new(gpg.with_file_name("gpgconf"));
    command
        .arg("--homedir")
        .arg(home)
        .args(["--kill", "all"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    no_window(&mut command);
    let _ = command.status();
}

/// No console window flashes up on Windows when the app runs gpg.
fn no_window(command: &mut Command) {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, hermod_engine::CREATE_NO_WINDOW);
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(unix)]
fn restrict_permissions(home: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_permissions(_home: &Path) {}
