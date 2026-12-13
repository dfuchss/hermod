//! The minimum `GnuPG` version Hermod works with: 2.4 (current Debian stable). Older versions
//! are refused with a clear error instead of being worked around option by option.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::GpgError;

/// The oldest `GnuPG` Hermod accepts, as (major, minor).
const MINIMUM: (u32, u32) = (2, 4);
const MINIMUM_TEXT: &str = "2.4";
/// How long `--version` may take, and how much of its output is read.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_VERSION_BYTES: u64 = 64 * 1024;

/// Asks `program` (gpg, gpgsm) for its version once and refuses anything older than 2.4 (or
/// an answer without a version).
pub(crate) fn require_supported_version(program: &Path) -> Result<(), GpgError> {
    check_version(&version_output(program, VERSION_TIMEOUT)?)
}

/// What `program --version` prints (at most [`MAX_VERSION_BYTES`]); the program is killed if it
/// takes longer than `limit`.
fn version_output(program: &Path, limit: Duration) -> Result<String, GpgError> {
    let mut command = Command::new(program);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(
        &mut command,
        crate::runner::CREATE_NO_WINDOW,
    );
    let mut child = command
        .spawn()
        .map_err(|error| GpgError::Launch(format!("{}: {error}", program.display())))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| GpgError::Launch("missing pipe".to_owned()))?;
    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        let _ = stdout.take(MAX_VERSION_BYTES).read_to_end(&mut output);
        output
    });
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GpgError::TimedOut);
            }
        }
    }
    let output = reader
        .join()
        .map_err(|_| GpgError::Launch("reading the version failed".to_owned()))?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

fn check_version(output: &str) -> Result<(), GpgError> {
    let first_line = output.lines().next().unwrap_or_default();
    match parse_version(first_line) {
        Some(version) if (version.0, version.1) >= MINIMUM => Ok(()),
        found => Err(GpgError::TooOld {
            required: MINIMUM_TEXT,
            found: found.map_or_else(
                || format!("an unknown version ({})", first_line.trim()),
                |(major, minor, patch)| format!("{major}.{minor}.{patch}"),
            ),
        }),
    }
}

/// The version in the first line of `--version` output (`gpg (GnuPG) 2.4.5-beta1`): the last
/// word that starts with a number, as (major, minor, patch). A missing patch counts as 0.
fn parse_version(line: &str) -> Option<(u32, u32, u32)> {
    let word = line
        .split_whitespace()
        .rev()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))?;
    let mut numbers = word.split('.').map(|part| {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    let major = numbers.next()??;
    let minor = numbers.next().flatten().unwrap_or(0);
    let patch = numbers.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_versions() {
        assert_eq!(parse_version("gpg (GnuPG) 2.2.19"), Some((2, 2, 19)));
        assert_eq!(
            parse_version("gpg (GnuPG/MacGPG2) 2.2.34"),
            Some((2, 2, 34))
        );
        assert_eq!(parse_version("gpg (GnuPG) 2.4.5-beta1"), Some((2, 4, 5)));
        assert_eq!(parse_version("gpgsm (GnuPG) 2.5"), Some((2, 5, 0)));
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("no version here"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_hangs_on_version_times_out() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::TempDir::new().unwrap();
        let program = directory.path().join("gpgsm");
        std::fs::write(&program, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let started = Instant::now();
        assert_eq!(
            version_output(&program, Duration::from_millis(200)),
            Err(GpgError::TimedOut)
        );
        assert!(started.elapsed() < Duration::from_secs(5));

        std::fs::write(&program, "#!/bin/sh\necho 'gpgsm (GnuPG) 2.4.7'\n").unwrap();
        let output = version_output(&program, VERSION_TIMEOUT).unwrap();
        assert!(check_version(&output).is_ok());
    }

    #[test]
    fn requires_gnupg_2_4() {
        assert!(check_version("gpgsm (GnuPG) 2.5.24\nlibgcrypt 1.12.5").is_ok());
        assert!(check_version("gpg (GnuPG) 2.4.0").is_ok());
        assert!(check_version("gpg (GnuPG) 3.0.0").is_ok());
        let old = check_version("gpg (GnuPG) 2.2.40").unwrap_err();
        assert_eq!(
            old.to_string(),
            "GnuPG 2.4 or newer is required, found 2.2.40"
        );
        assert!(matches!(
            check_version("something else"),
            Err(GpgError::TooOld { .. })
        ));
    }
}
