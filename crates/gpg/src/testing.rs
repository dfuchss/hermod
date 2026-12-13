//! Throwaway `GnuPG` homes for tests, never the user's `~/.gnupg`. Every test home is made
//! here, so none can ever show a dialog: its agent gets a pinentry script that answers on the
//! pipe (a test passphrase, or a refusal) and records what it was asked, roots cannot be marked
//! trusted (`no-allow-mark-trusted`), no smartcard daemon runs, and every daemon is stopped and
//! the directory removed on drop. On Windows, which runs no shell script as a pinentry, the
//! pinentry is a program that answers the same way ([`pinentry`]).

pub mod pinentry;

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use crate::discovery::{SystemEnvironment, find_gpg, find_gpgsm};
use pinentry::{PASSPHRASE_FILE, REQUEST_LOG};

#[cfg(not(windows))]
const PINENTRY: &str = "pinentry.sh";
#[cfg(windows)]
const PINENTRY: &str = "pinentry.exe";

/// A temporary `GnuPG` home (see the module documentation).
pub struct TestHome {
    gpgconf: PathBuf,
    directory: Directory,
}

/// Removed on drop, or kept ([`TestHome::kept_at`]).
enum Directory {
    Temporary(TempDir),
    Kept(PathBuf),
}

impl TestHome {
    /// A home in `/tmp` on Unix (gpg-agent's socket path must stay short on macOS) whose pinentry
    /// refuses every request; `prefix` names the directory.
    ///
    /// # Panics
    /// If the directory or its files cannot be written.
    #[must_use]
    pub fn new(prefix: &str) -> Self {
        let directory = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(if cfg!(unix) {
                PathBuf::from("/tmp")
            } else {
                std::env::temp_dir()
            })
            .expect("temporary GnuPG home");
        Self::set_up(Directory::Temporary(directory))
    }

    /// A home at `path` (made if missing, its keys kept) that stays after drop, with the same
    /// pinentry and agent settings as [`Self::new`]: for the local test servers of
    /// `scripts/dev-app.sh`, whose app must never reach the user's own `GnuPG` home. Its
    /// daemons are still stopped on drop. Keep `path` short on Unix (socket path limit).
    ///
    /// # Panics
    /// If the directory or its files cannot be written.
    #[must_use]
    pub fn kept_at(path: &Path) -> Self {
        std::fs::create_dir_all(path).expect("GnuPG home");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .expect("private GnuPG home");
        }
        Self::set_up(Directory::Kept(path.to_path_buf()))
    }

    fn set_up(directory: Directory) -> Self {
        let program = find_gpgsm(None, &SystemEnvironment)
            .or_else(|| find_gpg(None, &SystemEnvironment))
            .unwrap_or_else(|| PathBuf::from("gpg"));
        let home = Self {
            gpgconf: program.with_file_name("gpgconf"),
            directory,
        };
        home.write_pinentry();
        home.write_agent_configuration(false);
        #[cfg(windows)]
        home.launch("gpg-agent");
        home
    }

    /// [`Self::new`] whose pinentry answers passphrase requests with `passphrase`.
    #[must_use]
    pub fn answering(prefix: &str, passphrase: &str) -> Self {
        let home = Self::new(prefix);
        home.set_passphrase(Some(passphrase));
        home
    }

    pub fn path(&self) -> &Path {
        match &self.directory {
            Directory::Temporary(directory) => directory.path(),
            Directory::Kept(path) => path,
        }
    }

    /// The passphrase the pinentry gives from now on; `None` refuses.
    ///
    /// # Panics
    /// If the passphrase has other characters than letters, digits and `-`, or cannot be
    /// written.
    pub fn set_passphrase(&self, passphrase: Option<&str>) {
        let file = self.path().join(PASSPHRASE_FILE);
        match passphrase {
            Some(passphrase) => {
                assert!(
                    passphrase
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '-'),
                    "test passphrases need no escaping"
                );
                std::fs::write(file, passphrase).expect("passphrase file");
            }
            None => {
                let _ = std::fs::remove_file(file);
            }
        }
    }

    /// What the pinentry was asked so far (`GETPIN`, `CONFIRM`, `MESSAGE`, ...), in order.
    pub fn pinentry_requests(&self) -> Vec<String> {
        std::fs::read_to_string(self.path().join(REQUEST_LOG))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Lets the agent ask whether to trust a root (`MARKTRUSTED`), for the test that proves
    /// Hermod never causes that question: the pinentry still only records and refuses it.
    /// Restarts the agent.
    pub fn allow_recorded_trust_questions(&self) {
        self.write_agent_configuration(true);
        self.kill_daemons();
    }

    /// Stops the home's daemons (the agent forgets cached passphrases).
    pub fn kill_daemons(&self) {
        let _ = Command::new(&self.gpgconf)
            .arg("--homedir")
            .arg(self.path())
            .args(["--kill", "all"])
            .status();
    }

    /// Starts the home's `daemon` (`gpg-agent`, `dirmngr`) for a test that runs gpg or gpgsm
    /// itself, so they never start it: on Windows they lose their stderr when they do (see
    /// `ProcessRunner::prepare_daemons`). The agent of a new home is started on Windows.
    pub fn launch(&self, daemon: &str) {
        let _ = Command::new(&self.gpgconf)
            .arg("--homedir")
            .arg(self.path())
            .args(["--launch", daemon])
            .status();
    }

    #[cfg(all(windows, feature = "test-pinentry"))]
    fn write_pinentry(&self) {
        let program = concat!(env!("OUT_DIR"), "/pinentry.exe");
        std::fs::copy(program, self.path().join(PINENTRY))
            .expect("the test pinentry (see the build warnings of hermod-gpg)");
    }

    #[cfg(all(windows, not(feature = "test-pinentry")))]
    fn write_pinentry(&self) {
        let _ = self;
        panic!("test homes on Windows need hermod-gpg's feature test-pinentry");
    }

    #[cfg(not(windows))]
    fn write_pinentry(&self) {
        let script = format!(
            "#!/bin/sh\n\
             log='{log}'\n\
             passphrase='{passphrase}'\n\
             echo 'OK ready'\n\
             while read -r line; do\n  \
               case \"$line\" in\n    \
                 GETPIN*|CONFIRM*|MESSAGE*) echo \"${{line%% *}}\" >> \"$log\";;\n  \
               esac\n  \
               case \"$line\" in\n    \
                 GETPIN*) if [ -s \"$passphrase\" ]; then echo \"D $(cat \"$passphrase\")\"; echo OK; \
                          else echo 'ERR 83886179 Operation cancelled <Pinentry>'; fi;;\n    \
                 CONFIRM*|MESSAGE*) echo 'ERR 83886179 Operation cancelled <Pinentry>';;\n    \
                 BYE*) echo OK; exit 0;;\n    \
                 *) echo OK;;\n  \
               esac\n\
             done\n",
            log = self.path().join(REQUEST_LOG).display(),
            passphrase = self.path().join(PASSPHRASE_FILE).display(),
        );
        let pinentry = self.path().join(PINENTRY);
        std::fs::write(&pinentry, script).expect("pinentry script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&pinentry, std::fs::Permissions::from_mode(0o700))
                .expect("executable pinentry");
        }
    }

    fn write_agent_configuration(&self, trust_questions: bool) {
        let mut configuration = format!(
            "pinentry-program {}\ndisable-scdaemon\n",
            self.path().join(PINENTRY).display()
        );
        if !trust_questions {
            configuration.push_str("no-allow-mark-trusted\n");
        }
        std::fs::write(self.path().join("gpg-agent.conf"), configuration).expect("gpg-agent.conf");
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        self.kill_daemons();
    }
}
