//! The pinentry of a test home on Windows, which cannot run the shell script the home gets on
//! Unix: the same answers, as a program. `build.rs` compiles this file (std only) into it and
//! the home gets a copy, whose own directory is the home whose files it reads and writes.

use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};
use std::path::Path;

/// What the pinentry records, one request keyword per line.
pub const REQUEST_LOG: &str = "pinentry-requests";
/// The passphrase the pinentry answers with; no file, no answer.
pub const PASSPHRASE_FILE: &str = "pinentry-passphrase";
/// The answer of a user who closed the dialog.
const CANCELLED: &str = "ERR 83886179 Operation cancelled <Pinentry>";

/// Answers gpg-agent's requests on `input` until `BYE` or the end: `GETPIN` with the
/// passphrase in `home` (or a refusal), `CONFIRM` and `MESSAGE` with a refusal, everything else
/// with `OK`. Records `GETPIN`, `CONFIRM` and `MESSAGE` in `home`.
pub fn serve(input: impl BufRead, mut output: impl Write, home: &Path) -> io::Result<()> {
    writeln!(output, "OK ready")?;
    output.flush()?;
    for line in input.lines() {
        let line = line?;
        let keyword = line
            .split_once(' ')
            .map_or(line.as_str(), |(keyword, _)| keyword);
        if matches!(keyword, "GETPIN" | "CONFIRM" | "MESSAGE") {
            let mut log = OpenOptions::new()
                .create(true)
                .append(true)
                .open(home.join(REQUEST_LOG))?;
            writeln!(log, "{keyword}")?;
        }
        match keyword {
            "GETPIN" => match passphrase(home) {
                Some(passphrase) => writeln!(output, "D {passphrase}\nOK")?,
                None => writeln!(output, "{CANCELLED}")?,
            },
            "CONFIRM" | "MESSAGE" => writeln!(output, "{CANCELLED}")?,
            _ => writeln!(output, "OK")?,
        }
        output.flush()?;
        if keyword == "BYE" {
            break;
        }
    }
    Ok(())
}

/// The passphrase to give; `None` without one.
fn passphrase(home: &Path) -> Option<String> {
    std::fs::read_to_string(home.join(PASSPHRASE_FILE))
        .ok()
        .filter(|passphrase| !passphrase.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers(home: &Path, requests: &str) -> String {
        let mut output = Vec::new();
        serve(requests.as_bytes(), &mut output, home).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn answers_with_the_passphrase_and_records_the_requests() {
        let home = tempfile::TempDir::new().unwrap();
        assert_eq!(
            answers(
                home.path(),
                "OPTION ttyname=x\nGETPIN\nCONFIRM\nBYE\nGETPIN\n"
            ),
            format!("OK ready\nOK\n{CANCELLED}\n{CANCELLED}\nOK\n")
        );
        std::fs::write(home.path().join(PASSPHRASE_FILE), "secret").unwrap();
        assert_eq!(
            answers(home.path(), "SETDESC Key\nGETPIN\nMESSAGE\n"),
            format!("OK ready\nOK\nD secret\nOK\n{CANCELLED}\n")
        );
        let log = std::fs::read_to_string(home.path().join(REQUEST_LOG)).unwrap();
        assert_eq!(log, "GETPIN\nCONFIRM\nGETPIN\nMESSAGE\n");
    }
}
