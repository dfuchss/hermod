//! `smime …` and `verify`: S/MIME certificates in a gpgsm home (import, also PKCS#12, and
//! list) and the signature and encryption verdict of a message file, for either scheme.

use crate::{CliError, output};
use clap::Subcommand;
use hermod_engine::{AccountId, Connector, Engine, GpgsmBackend, PassphrasePrompt};
use hermod_gpg::CryptoBackend;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Subcommand)]
pub enum SmimeCommand {
    /// Import certificates (PEM or DER), or with --pkcs12 your own certificate and secret key
    /// (gpgsm's pinentry asks for the file's passphrase)
    Import {
        file: PathBuf,
        /// The file is PKCS#12 (.p12/.pfx) with a secret key
        #[arg(long)]
        pkcs12: bool,
    },
    /// List the certificates and whether gpgsm validates their chain
    List {
        /// Only certificates with a secret key (your own)
        #[arg(long)]
        secret: bool,
    },
}

/// The S/MIME commands against gpgsm in `home` (`None`: gpgsm's default, `GNUPGHOME`).
pub(crate) async fn run(
    home: Option<&Path>,
    command: SmimeCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let backend = GpgsmBackend::discover(None, home.map(Path::to_path_buf))
        .map_err(hermod_engine::Error::from)?;
    match command {
        SmimeCommand::Import { file, pkcs12 } => {
            let data = std::fs::read(&file)?;
            let summary = if pkcs12 {
                backend.import_pkcs12(&data, PassphrasePrompt::Allow).await
            } else {
                backend.import(&data).await
            }
            .map_err(hermod_engine::Error::from)?;
            output::imported(out, &summary.fingerprints)
        }
        SmimeCommand::List { secret } => {
            let certificates = backend
                .list_certificates(secret, &[])
                .await
                .map_err(hermod_engine::Error::from)?;
            output::certificates(out, &certificates)
        }
    }
}

/// `verify FILE`: the verdict of a message file as the reader would show it.
pub(crate) async fn verify<C: Connector>(
    engine: &Engine<C>,
    file: &Path,
    account: Option<&AccountId>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let raw = std::fs::read(file)?;
    let security = engine.check_message(&raw, account).await?;
    output::security(out, &security)
}
