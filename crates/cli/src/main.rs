//! Entry point of `hermod-cli`; see the library for the commands.

use clap::Parser;
use hermod_cli::{Cli, Console, KeyringOrPrompt, run};
use hermod_engine::{TlsConnector, secrets};
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::Arc;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    // Without a keyring (Linux without Secret Service) passwords are asked for instead.
    let _ = secrets::use_platform_keyring(cli.config.as_deref());
    let connector = TlsConnector::new(Arc::new(KeyringOrPrompt::default()));
    let mut stdout = io::stdout();
    let mut console = Console {
        out: &mut stdout,
        prompt_password: &|prompt| rpassword::prompt_password(prompt),
    };
    match run(cli, connector, &mut console).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "hermod-cli: {error}");
            ExitCode::FAILURE
        }
    }
}
