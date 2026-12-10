//! `hermod-dev`: the helper of `scripts/dev-servers.sh` and `scripts/dev-app.sh`, which run
//! Hermod against local test servers in Docker for the manual click-through tests
//! (`docs/manual-test-checklist.md`). Every user, password and key it makes is fictional.
//!
//! - `hermod-dev cert <dir>`: writes `cert.pem` (chain) and `key.pem` for `localhost` from a new
//!   throwaway CA that nothing trusts, for the mail server's TLS ports.
//! - `hermod-dev seed`: fills the running servers through their own protocols (IMAP APPEND,
//!   SMTP submission, DAV PUT) and writes the test keys to the state directory.
//! - `hermod-dev gnupg <home>`: makes the app's throwaway `GnuPG` home (never the user's) with
//!   the test keys and the S/MIME test root.
//! - `hermod-dev send <user> <subject>`: Bob sends `user` a new message through Postfix.
//! - `hermod-dev event <summary>`, `hermod-dev contact <name> <address>`: another client adds
//!   an event to Alice's Nextcloud calendar, or stores a contact in her address book.
//! - `hermod-dev check <accounts.toml>`: syncs every account of the file once with Hermod's
//!   engine (temporary data directory).
//!
//! The settings come from the environment that `scripts/dev-common.sh` sets.

mod calendar;
mod check;
mod gnupg;
mod mails;
mod pgp;
mod seed;
mod settings;

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

/// Prints a progress line.
fn say(text: &str) {
    let _ = writeln!(std::io::stdout().lock(), "{text}");
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let result = match arguments.as_slice() {
        ["cert", directory] => write_certificate(Path::new(directory)),
        ["seed"] => match settings::Settings::from_environment() {
            Ok(settings) => seed::run(&settings).await,
            Err(error) => Err(error),
        },
        ["gnupg", home] => match settings::Settings::from_environment() {
            Ok(settings) => gnupg::prepare(Path::new(home), &settings.state).await,
            Err(error) => Err(error),
        },
        ["check", accounts_file] => check::run(Path::new(accounts_file)).await,
        ["event", summary] => settings::Settings::from_environment()
            .and_then(|settings| calendar::add_event(&settings, summary)),
        ["contact", name, address] => settings::Settings::from_environment()
            .and_then(|settings| calendar::put_contact(&settings, name, address)),
        ["send", user, subject] => match settings::Settings::from_environment() {
            Ok(settings) => send(&settings, user, subject).await,
            Err(error) => Err(error),
        },
        _ => {
            Err("usage: hermod-dev cert <dir> | seed | gnupg <home> | send <user> <subject> | event <summary> | contact <name> <address> | check <file>".into())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr().lock(), "hermod-dev: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn send(settings: &settings::Settings, user: &str, subject: &str) -> Result<()> {
    let to = settings::address(user);
    let raw = mails::submitted("Bob Example <bob@example.test>", &to, subject);
    seed::submit(settings, "bob", &to, &raw).await
}

fn write_certificate(directory: &Path) -> Result<()> {
    let certificate = hermod_testkit::ca::untrusted_server_certificate();
    std::fs::create_dir_all(directory)?;
    std::fs::write(directory.join("cert.pem"), certificate.chain_pem)?;
    std::fs::write(directory.join("key.pem"), certificate.key_pem)?;
    Ok(())
}
