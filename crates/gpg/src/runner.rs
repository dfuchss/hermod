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
#[cfg(windows)]
use std::sync::Arc;
use std::time::Duration;

use percent_encoding::percent_decode_str;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
#[cfg(windows)]
use tokio::sync::OnceCell;

use crate::GpgError;
use crate::backend::PassphrasePrompt;
use crate::status::{StatusEvent, parse_status};

/// The process creation flag `CREATE_NO_WINDOW` (Windows): no console window flashes up when a
/// GUI app runs a console program such as gpg.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// How long a running gpg-agent or keyboxd may take to answer ([`ProcessRunner::answers`]):
/// long enough for a slow cold start.
#[cfg(windows)]
const ANSWER_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a dirmngr that hung is not tried again ([`ProcessRunner::ensure_dirmngr`]).
#[cfg(windows)]
const DIRMNGR_RETRY: Duration = Duration::from_secs(15);

/// What a daemon did when asked whether it runs.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Answered,
    /// It does not run (or answered nonsense).
    Silent,
    /// No answer in time: it may hang.
    TimedOut,
}

/// How long a running dirmngr may take to answer: short, since only revocation checks need it
/// and a verification goes on without them.
#[cfg(windows)]
const DIRMNGR_ANSWER_TIMEOUT: Duration = Duration::from_secs(2);

/// How long `gpgconf --launch` may take to start a daemon: on Windows, where it must start,
/// long enough for a slow first start; elsewhere, where gpg could still start it, short.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(if cfg!(windows) { 10 } else { 3 });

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
    /// Whether the home uses keyboxd, found out once ([`Self::prepare_daemons`]).
    #[cfg(windows)]
    keyboxd: Arc<OnceCell<bool>>,
    /// When and why dirmngr could last not be started ([`Self::ensure_dirmngr`]).
    #[cfg(windows)]
    dirmngr_failure: Arc<std::sync::Mutex<Option<(std::time::Instant, String)>>>,
}

impl ProcessRunner {
    /// `homedir` `None` uses the user's `GnuPG` home.
    pub fn new(program: PathBuf, homedir: Option<PathBuf>, timeout: Duration) -> Self {
        Self {
            program,
            homedir,
            timeout,
            log_file: true,
            #[cfg(windows)]
            keyboxd: Arc::default(),
            #[cfg(windows)]
            dirmngr_failure: Arc::default(),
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
            #[cfg(windows)]
            keyboxd: Arc::default(),
            #[cfg(windows)]
            dirmngr_failure: Arc::default(),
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
        self.run_watched(arguments, stdin, limit, None).await
    }

    /// [`Self::run_within`], telling `spawned` the process ID of the program once it runs.
    pub(crate) async fn run_watched<Argument: AsRef<OsStr>>(
        &self,
        arguments: impl IntoIterator<Item = Argument>,
        stdin: &[u8],
        limit: Duration,
        spawned: Option<tokio::sync::oneshot::Sender<u32>>,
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
        if let (Some(spawned), Some(id)) = (spawned, child.id()) {
            let _ = spawned.send(id);
        }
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

    /// `gpgconf` of the program's `GnuPG`: next to it (or next to the file a link names), else
    /// the first on `PATH` (an absolute entry). Never one built for MSYS or Cygwin
    /// ([`crate::is_posix_runtime_build`]): with none found, the path next to the program,
    /// which then fails to run.
    fn gpgconf(&self) -> PathBuf {
        self.tool("gpgconf")
    }

    /// The `GnuPG` tool `program` (`gpgconf`, `gpg-connect-agent`), found as [`Self::gpgconf`].
    fn tool(&self, program: &str) -> PathBuf {
        let name = if cfg!(windows) {
            format!("{program}.exe")
        } else {
            program.to_owned()
        };
        let name = name.as_str();
        let beside = [
            Some(self.program.clone()),
            std::fs::canonicalize(&self.program).ok(),
        ]
        .into_iter()
        .flatten()
        .map(|program| program.with_file_name(name));
        let path = std::env::var_os("PATH");
        let on_path = path
            .iter()
            .flat_map(std::env::split_paths)
            .filter(|directory| directory.is_absolute())
            .map(|directory| directory.join(name));
        beside
            .chain(on_path)
            .find(|candidate| {
                candidate.is_file() && !crate::discovery::is_posix_runtime_build(candidate)
            })
            .unwrap_or_else(|| self.program.with_file_name(name))
    }

    /// `gpgconf`, quiet and killed with the caller.
    fn gpgconf_command(&self) -> Command {
        self.tool_command("gpgconf")
    }

    /// The `GnuPG` tool `program`, quiet and killed with the caller.
    fn tool_command(&self, program: &str) -> Command {
        let mut command = Command::new(self.tool(program));
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }

    /// Starts the daemons a run may use (`gpgconf --launch`) before the program would start
    /// them itself.
    ///
    /// On Windows before every run: there `GnuPG` (2.5) loses its stderr when gpg or gpgsm
    /// start gpg-agent, keyboxd or dirmngr, so the status lines after the start are lost and
    /// what is written to stderr later can land in a file opened since (seen: a trustdb
    /// overwritten with log text). So gpg-agent, keyboxd when the home uses it and dirmngr when
    /// the run may go to the `network` must run before it, or it fails: a launch that failed
    /// or took too long is let pass only when the daemon answers anyway (it may have been slow
    /// to come up).
    ///
    /// Elsewhere only gpg-agent, before runs that may ask for a passphrase, so the prompt comes
    /// from an agent that runs already; a failed launch leaves the start to gpg as before.
    #[cfg(windows)]
    pub(crate) async fn prepare_daemons(
        &self,
        _prompt: PassphrasePrompt,
        network: bool,
    ) -> Result<(), GpgError> {
        let dirmngr = async {
            if network {
                self.ensure_dirmngr().await.map_err(GpgError::Launch)
            } else {
                Ok(())
            }
        };
        let keyboxd = async {
            if self.uses_keyboxd().await {
                self.ensure_running("keyboxd").await
            } else {
                Ok(())
            }
        };
        let (agent, dirmngr, keyboxd) =
            tokio::join!(self.ensure_running("gpg-agent"), dirmngr, keyboxd);
        agent.and(dirmngr).and(keyboxd)
    }

    /// [`Self::ensure_running`] for dirmngr. A dirmngr that hangs (its launch failed and it did
    /// not answer in time either) is remembered for [`DIRMNGR_RETRY`] (per home): until then
    /// runs that need it fail at once, and verifications go on without it, instead of each
    /// waiting up to [`LAUNCH_TIMEOUT`] and [`DIRMNGR_ANSWER_TIMEOUT`] again. The trade-off: a
    /// dirmngr that comes up within that time is not used until it ends. One that fails fast
    /// (it exits, or is missing) costs little, so it is tried again every time and used as
    /// soon as it works.
    ///
    /// A failure gives its cause in a few words, for people ("dirmngr did not start (exit code:
    /// 1)").
    #[cfg(windows)]
    pub(crate) async fn ensure_dirmngr(&self) -> Result<(), String> {
        let remembered = || {
            self.dirmngr_failure
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if let Some((when, reason)) = remembered().as_ref()
            && when.elapsed() < DIRMNGR_RETRY
        {
            return Err(reason.clone());
        }
        let Err(cause) = self.launch_cause("dirmngr").await else {
            *remembered() = None;
            return Ok(());
        };
        let error = short_cause(&format!("dirmngr did not start ({cause})"));
        match self.answer("dirmngr").await {
            Answer::Answered => {
                *remembered() = None;
                Ok(())
            }
            Answer::Silent => Err(error),
            Answer::TimedOut => {
                *remembered() = Some((std::time::Instant::now(), error.clone()));
                Err(error)
            }
        }
    }

    /// Launches `daemon`; when that fails, it is still fine if the daemon answers.
    #[cfg(windows)]
    pub(crate) async fn ensure_running(&self, daemon: &str) -> Result<(), GpgError> {
        match self.launch(daemon).await {
            Err(error) if !self.answers(daemon).await => Err(error),
            _ => Ok(()),
        }
    }

    /// Whether `daemon` runs for the home and answers ([`Self::answer`]).
    #[cfg(windows)]
    async fn answers(&self, daemon: &str) -> bool {
        self.answer(daemon).await == Answer::Answered
    }

    /// How `daemon` of the home answers `GETINFO version` (through `gpg-connect-agent
    /// --no-autostart`, which never starts it, and exits with 0 either way).
    #[cfg(windows)]
    async fn answer(&self, daemon: &str) -> Answer {
        let mut command = self.tool_command("gpg-connect-agent");
        if let Some(homedir) = &self.homedir {
            command.arg("--homedir").arg(homedir);
        }
        command.arg("--no-autostart");
        match daemon {
            "dirmngr" => {
                command.arg("--dirmngr");
            }
            "keyboxd" => {
                command.arg("--keyboxd");
            }
            _ => {}
        }
        command.args(["GETINFO version", "/bye"]);
        let limit = if daemon == "dirmngr" {
            DIRMNGR_ANSWER_TIMEOUT
        } else {
            ANSWER_TIMEOUT
        };
        match tokio::time::timeout(limit, command.output()).await {
            Ok(Ok(output))
                if output
                    .stdout
                    .split(|&byte| byte == b'\n')
                    .any(|line| line.starts_with(b"OK")) =>
            {
                Answer::Answered
            }
            Ok(_) => Answer::Silent,
            Err(_) => Answer::TimedOut,
        }
    }

    /// Starts gpg-agent (`gpgconf --launch`) before a run that may ask for a passphrase, so the
    /// prompt comes from an agent that runs already; a failed launch leaves the start to gpg.
    /// (Windows starts the daemons before every run, see the Windows version.)
    #[cfg(not(windows))]
    pub(crate) async fn prepare_daemons(
        &self,
        prompt: PassphrasePrompt,
        _network: bool,
    ) -> Result<(), GpgError> {
        if prompt == PassphrasePrompt::Allow {
            let _ = self.launch("gpg-agent").await;
        }
        Ok(())
    }

    /// `gpgconf --launch <daemon>`: starts it unless it runs.
    async fn launch(&self, daemon: &str) -> Result<(), GpgError> {
        self.launch_cause(daemon).await.map_err(|cause| {
            GpgError::Launch(format!(
                "{} --launch {daemon}: {cause}",
                self.gpgconf().display()
            ))
        })
    }

    /// [`Self::launch`], failing with only the cause ("exit code: 1", "timed out").
    async fn launch_cause(&self, daemon: &str) -> Result<(), String> {
        let mut command = self.gpgconf_command();
        if let Some(homedir) = &self.homedir {
            command.arg("--homedir").arg(homedir);
        }
        command.args(["--launch", daemon]);
        match tokio::time::timeout(LAUNCH_TIMEOUT, command.output()).await {
            Ok(Ok(output)) if output.status.success() => Ok(()),
            Ok(Ok(output)) => Err(output.status.to_string()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("timed out".to_owned()),
        }
    }

    /// Whether gpg reads public keys through keyboxd: `use-keyboxd` in the home's `common.conf`
    /// (`GnuPG` writes it into a new home) or `gpg.conf`, or in the system-wide `common.conf`.
    /// Found out once per runner.
    #[cfg(windows)]
    async fn uses_keyboxd(&self) -> bool {
        *self
            .keyboxd
            .get_or_init(|| async {
                let home = self.home_directory().await;
                let system = self.gpgconf_directory("sysconfdir").await;
                let files = [
                    home.as_ref().map(|home| home.join("common.conf")),
                    home.as_ref().map(|home| home.join("gpg.conf")),
                    system.map(|system| system.join("common.conf")),
                ];
                for file in files.into_iter().flatten() {
                    let Ok(text) = tokio::fs::read_to_string(file).await else {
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
            })
            .await
    }

    /// The `GnuPG` home in use: the configured one, else what `gpgconf --list-dirs homedir` says.
    pub async fn home_directory(&self) -> Option<PathBuf> {
        if let Some(homedir) = &self.homedir {
            return Some(homedir.clone());
        }
        self.gpgconf_directory("homedir").await
    }

    /// A directory `gpgconf --list-dirs <name>` names.
    async fn gpgconf_directory(&self, name: &str) -> Option<PathBuf> {
        let mut command = self.gpgconf_command();
        if let Some(homedir) = &self.homedir {
            command.arg("--homedir").arg(homedir);
        }
        command.args(["--list-dirs", name]);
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

/// `cause`, cut to a length that fits a line of the reader.
#[cfg(windows)]
fn short_cause(cause: &str) -> String {
    const MAX_CHARACTERS: usize = 100;
    if cause.chars().count() <= MAX_CHARACTERS {
        return cause.to_owned();
    }
    let mut short: String = cause.chars().take(MAX_CHARACTERS - 1).collect();
    short.push('…');
    short
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::discovery::{SystemEnvironment, find_gpg};
    use crate::testing::TestHome;

    #[tokio::test]
    async fn a_daemon_answers_only_while_it_runs() {
        let Some(gpg) = find_gpg(None, &SystemEnvironment) else {
            return;
        };
        let home = TestHome::new("hr");
        let runner = ProcessRunner::new(gpg, Some(home.path().to_path_buf()), LAUNCH_TIMEOUT);
        home.kill_daemons();
        for daemon in ["gpg-agent", "dirmngr"] {
            assert!(!runner.answers(daemon).await, "{daemon} answers unstarted");
            runner.ensure_running(daemon).await.unwrap();
            assert!(runner.answers(daemon).await, "{daemon} does not answer");
        }
    }

    #[test]
    fn long_causes_are_cut() {
        assert_eq!(short_cause("exit code: 1"), "exit code: 1");
        let long = short_cause(&"ä".repeat(150));
        assert_eq!(long.chars().count(), 100);
        assert!(long.ends_with('…'));
    }
}
