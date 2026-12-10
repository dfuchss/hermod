//! A throwaway `GNUPGHOME` (never the user's `~/.gnupg`) from [`hermod_gpg::testing`]: its
//! pinentry never shows anything, and its daemons are stopped on drop.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use hermod_gpg::testing::TestHome;

pub struct GnupgHome {
    gpg: PathBuf,
    directory: TestHome,
}

impl GnupgHome {
    /// `None` if gpg is not installed.
    pub fn new() -> Option<Self> {
        let gpg = hermod_gpg::find_gpg(None, &hermod_gpg::SystemEnvironment)?;
        let directory = TestHome::new("hk");
        Some(Self { gpg, directory })
    }

    /// A home at `path` that stays (see [`TestHome::kept_at`]); `None` if gpg is not
    /// installed.
    pub fn kept_at(path: &Path) -> Option<Self> {
        let gpg = hermod_gpg::find_gpg(None, &hermod_gpg::SystemEnvironment)?;
        Some(Self {
            gpg,
            directory: TestHome::kept_at(path),
        })
    }

    pub fn path(&self) -> &Path {
        self.directory.path()
    }

    pub fn gpg_binary(&self) -> &Path {
        &self.gpg
    }

    /// Runs gpg in this home with `input` on stdin; panics unless it succeeds.
    pub fn gpg(&self, arguments: &[&str], input: &[u8]) -> Vec<u8> {
        let mut child = Command::new(&self.gpg)
            .arg("--homedir")
            .arg(self.path())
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

    /// Generates a key without passphrase for `user_id`; returns its fingerprint.
    pub fn generate(&self, user_id: &str) -> String {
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
        String::from_utf8_lossy(&status)
            .lines()
            .find_map(|line| line.strip_prefix("[GNUPG:] KEY_CREATED "))
            .and_then(|rest| rest.split_whitespace().nth(1))
            .expect("KEY_CREATED")
            .to_owned()
    }
}
