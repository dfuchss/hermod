//! A throwaway `GNUPGHOME` (never the user's `~/.gnupg`); its daemons are stopped on drop.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

pub struct GnupgHome {
    gpg: PathBuf,
    directory: TempDir,
}

impl GnupgHome {
    /// `None` if gpg is not installed.
    pub fn new() -> Option<Self> {
        let gpg = hermod_gpg::find_gpg(None, &hermod_gpg::SystemEnvironment)?;
        // Short path: gpg-agent's socket path must stay below ~104 bytes on macOS.
        let base = if cfg!(unix) {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        };
        let directory = tempfile::Builder::new()
            .prefix("hk")
            .tempdir_in(base)
            .expect("temporary GnuPG home");
        Some(Self { gpg, directory })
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
            .args(["--batch", "--no-tty", "--yes"])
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

impl Drop for GnupgHome {
    fn drop(&mut self) {
        let _ = Command::new(self.gpg.with_file_name("gpgconf"))
            .arg("--homedir")
            .arg(self.path())
            .args(["--kill", "all"])
            .status();
    }
}
