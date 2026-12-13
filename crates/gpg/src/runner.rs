//! Runs gpg (and later gpgsm) as a child process and collects its output and status lines.
//!
//! The status channel is stderr (`--status-fd 2`) on every platform, and gpg's human-readable
//! log goes to a per-run temporary file (`--log-file`), so stderr carries only `[GNUPG:]` lines.
//! Windows cannot hand a child an extra descriptor such as fd 3, but stderr works everywhere.
//! User IDs in status lines are percent-escaped, so they cannot fake a line.
//!
//! Own code: no maintained crate wraps the gpg command line; the process handling itself is
//! tokio's, the temporary files are tempfile's.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use percent_encoding::percent_decode_str;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::GpgError;
use crate::status::{StatusEvent, parse_status};

/// `CREATE_NO_WINDOW`: no console window flashes up for a GUI app.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Caps on what one run may produce; above them the child is killed (a compressed message can
/// expand to gigabytes).
const MAX_STDOUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_STATUS_BYTES: usize = 4 * 1024 * 1024;
const MAX_LOG_BYTES: u64 = 1024 * 1024;
/// How many log lines an error message quotes.
const DIAGNOSTIC_LINES: usize = 4;

/// What a finished run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    /// `None` when the process was ended by a signal.
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub status: Vec<StatusEvent>,
    /// gpg's human-readable log (never contains plaintext).
    pub log: String,
}

impl RunOutput {
    pub fn succeeded(&self) -> bool {
        self.exit_code == Some(0)
    }

    pub fn has(&self, predicate: impl Fn(&StatusEvent) -> bool) -> bool {
        self.status.iter().any(predicate)
    }

    /// The last log lines without their timestamp and program prefix, for error messages.
    pub fn diagnostics(&self) -> String {
        let lines: Vec<&str> = self
            .log
            .lines()
            .map(|line| {
                line.split_once("] ")
                    .map_or(line, |(_, message)| message)
                    .trim()
            })
            .filter(|line| !line.is_empty())
            .collect();
        lines[lines.len().saturating_sub(DIAGNOSTIC_LINES)..].join("; ")
    }
}

/// Runs one `GnuPG` program (gpg, gpgsm) with a fixed home directory and timeout.
#[derive(Debug, Clone)]
pub struct ProcessRunner {
    program: PathBuf,
    homedir: Option<PathBuf>,
    timeout: Duration,
    /// Whether the program writes its log to `--log-file` (gpg); gpgsm ignores the option
    /// outside server mode, so its log lines stay on stderr between the status lines.
    log_file: bool,
}

impl ProcessRunner {
    /// `homedir` `None` uses the user's `GnuPG` home.
    pub fn new(program: PathBuf, homedir: Option<PathBuf>, timeout: Duration) -> Self {
        Self {
            program,
            homedir,
            timeout,
            log_file: true,
        }
    }

    /// The same runner for a program that ignores `--log-file` (gpgsm): its log lines are
    /// read from stderr. They cannot fake a status line: `GnuPG` escapes control characters in
    /// the names and addresses it logs, and the parser only takes lines that start with the
    /// status prefix.
    #[must_use]
    pub fn without_log_file(mut self) -> Self {
        self.log_file = false;
        self
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn homedir(&self) -> Option<&Path> {
        self.homedir.as_deref()
    }

    /// How long one run may take.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The same program with another home directory.
    #[must_use]
    pub fn with_homedir(&self, homedir: &Path) -> Self {
        Self {
            homedir: Some(homedir.to_path_buf()),
            ..self.clone()
        }
    }

    /// Runs the program with `--batch --status-fd 2 --log-file <temp>` and `arguments`, feeding
    /// `stdin`. The child is killed when the timeout passes or an output cap is exceeded.
    pub async fn run<Argument: AsRef<OsStr>>(
        &self,
        arguments: impl IntoIterator<Item = Argument>,
        stdin: &[u8],
    ) -> Result<RunOutput, GpgError> {
        self.run_within(arguments, stdin, self.timeout).await
    }

    /// [`Self::run`] with `limit` instead of the runner's timeout, for runs that wait for the
    /// user (a passphrase typed into pinentry).
    pub async fn run_within<Argument: AsRef<OsStr>>(
        &self,
        arguments: impl IntoIterator<Item = Argument>,
        stdin: &[u8],
        limit: Duration,
    ) -> Result<RunOutput, GpgError> {
        let log_directory = tempfile::Builder::new()
            .prefix("hermod-gpg")
            .tempdir()
            .map_err(|error| GpgError::Launch(error.to_string()))?;
        let log_file = log_directory.path().join("gpg.log");
        let mut command = self.command(arguments, &log_file);
        let mut child = command
            .spawn()
            .map_err(|error| GpgError::Launch(format!("{}: {error}", self.program.display())))?;
        let (Some(mut input), Some(output), Some(status_channel)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(GpgError::Launch("missing pipes".into()));
        };
        let write_input = async {
            // gpg may exit before reading everything (e.g. on a bad key); that is not an error here.
            let _ = input.write_all(stdin).await;
            drop(input);
            Ok(())
        };
        let communicate = async {
            let ((), stdout, status_bytes) = tokio::try_join!(
                write_input,
                read_capped(output, MAX_STDOUT_BYTES),
                read_capped(status_channel, MAX_STATUS_BYTES),
            )?;
            let exit = child
                .wait()
                .await
                .map_err(|error| GpgError::Launch(error.to_string()))?;
            Ok::<_, GpgError>((exit, stdout, status_bytes))
        };
        let outcome = tokio::time::timeout(limit, communicate)
            .await
            .unwrap_or(Err(GpgError::TimedOut));
        let (exit, stdout, status_bytes) = match outcome {
            Ok(finished) => finished,
            Err(error) => {
                // Gone before this returns, not only killed on drop: it may hold its input open.
                let _ = child.kill().await;
                return Err(error);
            }
        };
        let status_text = String::from_utf8_lossy(&status_bytes);
        let mut log = read_log(&log_file).await;
        for line in status_text.lines().filter(|line| !is_status_line(line)) {
            log.push_str(line);
            log.push('\n');
        }
        Ok(RunOutput {
            exit_code: exit.code(),
            stdout,
            status: parse_status(&status_text),
            log,
        })
    }

    fn command<Argument: AsRef<OsStr>>(
        &self,
        arguments: impl IntoIterator<Item = Argument>,
        log_file: &Path,
    ) -> Command {
        let mut command = Command::new(&self.program);
        if let Some(homedir) = &self.homedir {
            command.arg("--homedir").arg(homedir);
        }
        command.args(["--batch", "--status-fd", "2"]);
        if self.log_file {
            command.arg("--log-file").arg(log_file);
        }
        command
            .args(arguments)
            // English messages, so log texts are predictable.
            .env_remove("LC_ALL")
            .env("LC_MESSAGES", "C")
            .env("LANGUAGE", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }

    /// `gpgconf` next to the program, quiet and killed with the caller.
    fn gpgconf_command(&self) -> Command {
        let gpgconf = self.program.with_file_name(if cfg!(windows) {
            "gpgconf.exe"
        } else {
            "gpgconf"
        });
        let mut command = Command::new(gpgconf);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }

    /// Starts the daemons a run may use before it starts them itself, on Windows: there
    /// `GnuPG` (2.5) loses its stderr when gpg or gpgsm start gpg-agent, keyboxd or dirmngr.
    /// The status lines after the start are lost, and what is written to stderr later can land
    /// in a file opened since (seen: a trustdb overwritten with log text). gpg-agent always,
    /// keyboxd when the home uses it, dirmngr when the run may go to the `network`. A daemon
    /// that does not start is left to the run to report.
    #[cfg(windows)]
    pub(crate) async fn launch_daemons(&self, network: bool) {
        let dirmngr = async {
            if network {
                self.launch("dirmngr").await;
            }
        };
        let keyboxd = async {
            if self.uses_keyboxd().await {
                self.launch("keyboxd").await;
            }
        };
        tokio::join!(self.launch("gpg-agent"), dirmngr, keyboxd);
    }

    /// `gpgconf --launch <daemon>`: starts it unless it runs.
    #[cfg(windows)]
    async fn launch(&self, daemon: &str) {
        let mut command = self.gpgconf_command();
        if let Some(homedir) = &self.homedir {
            command.arg("--homedir").arg(homedir);
        }
        command.args(["--launch", daemon]);
        let _ = tokio::time::timeout(self.timeout, command.output()).await;
    }

    /// Whether gpg reads the home's public keys through keyboxd (`use-keyboxd`, which `GnuPG`
    /// writes into `common.conf` of a new home).
    #[cfg(windows)]
    async fn uses_keyboxd(&self) -> bool {
        let Some(home) = self.home_directory().await else {
            return false;
        };
        for name in ["common.conf", "gpg.conf"] {
            let Ok(text) = tokio::fs::read_to_string(home.join(name)).await else {
                continue;
            };
            if text
                .lines()
                .any(|line| line.split_whitespace().next() == Some("use-keyboxd"))
            {
                return true;
            }
        }
        false
    }

    /// The `GnuPG` home in use: the configured one, else what `gpgconf --list-dirs homedir` says.
    pub async fn home_directory(&self) -> Option<PathBuf> {
        if let Some(homedir) = &self.homedir {
            return Some(homedir.clone());
        }
        let mut command = self.gpgconf_command();
        command.args(["--list-dirs", "homedir"]);
        let output = tokio::time::timeout(self.timeout, command.output())
            .await
            .ok()?
            .ok()?;
        let line = String::from_utf8_lossy(&output.stdout);
        // gpgconf percent-escapes special characters (e.g. `%3a` for `:`).
        let path = percent_decode_str(line.trim())
            .decode_utf8_lossy()
            .into_owned();
        (output.status.success() && !path.is_empty()).then(|| PathBuf::from(path))
    }

    /// Stops the gpg-agent, dirmngr and other daemons of `homedir` (`gpgconf --kill all`), so a
    /// temporary home leaves nothing running. Errors are ignored: there may be nothing to stop.
    pub async fn kill_daemons(&self, homedir: &Path) {
        let mut command = self.gpgconf_command();
        command
            .arg("--homedir")
            .arg(homedir)
            .args(["--kill", "all"]);
        let _ = tokio::time::timeout(self.timeout, command.output()).await;
    }
}

fn is_status_line(line: &str) -> bool {
    line.starts_with("[GNUPG:] ")
}

async fn read_capped(reader: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>, GpgError> {
    let mut buffer = Vec::new();
    let read_limit = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    reader
        .take(read_limit)
        .read_to_end(&mut buffer)
        .await
        .map_err(|error| GpgError::Failed(error.to_string()))?;
    if buffer.len() > limit {
        return Err(GpgError::OutputTooLarge);
    }
    Ok(buffer)
}

/// The log file's content; empty when gpg wrote none.
async fn read_log(log_file: &Path) -> String {
    let Ok(file) = tokio::fs::File::open(log_file).await else {
        return String::new();
    };
    let mut content = Vec::new();
    let _ = file.take(MAX_LOG_BYTES).read_to_end(&mut content).await;
    String::from_utf8_lossy(&content).into_owned()
}
