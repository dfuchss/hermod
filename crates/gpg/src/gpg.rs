//! [`CryptoBackend`] implemented by calling the user's gpg (`OpenPGP`).

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::GpgError;
use crate::backend::{
    CryptoBackend, Decrypted, DetachedSignature, EncryptRequest, ExternalKey, ImportSummary,
    PassphrasePrompt,
};
use crate::discovery::{SystemEnvironment, find_gpg};
use crate::evaluation::{evaluate_decryption, failure, import_summary, invalid_recipients, micalg};
use crate::keys::{Fingerprint, Key, email_of_user_id, parse_key_listing};
use crate::resolution::{RecipientRequest, RecipientResolution, resolve};
use crate::runner::{ProcessRunner, RunOutput};
use crate::status::StatusEvent;
use crate::verdict::SignatureVerdict;

/// How long one gpg call may take; key lookups on the network included.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a gpg call may take while the user may be asked for a passphrase: pinentry waits for
/// a person, who may have to look the passphrase up, so the short limit would fail the send or
/// the decryption under their hands. Still bounded, so an abandoned prompt ends.
pub const PROMPT_TIMEOUT: Duration = Duration::from_mins(15);

/// Every key fetched from the network keeps only its self-signatures (no certificate flooding)
/// and loses unusable parts.
const IMPORT_OPTIONS: &str = "import-clean,self-sigs-only";

/// Where `locate_external` looks: Web Key Directory, then the default keyserver.
const EXTERNAL_LOOKUP_MECHANISMS: &str = "clear,wkd,keyserver";

const DIRMNGR_CONFIG: &str = "dirmngr.conf";

/// Whether a run may go to the network (key lookups).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Network {
    Forbidden,
    Allowed,
}

/// `OpenPGP` through the gpg binary.
#[derive(Debug, Clone)]
pub struct GpgBackend {
    runner: ProcessRunner,
}

impl GpgBackend {
    pub fn new(runner: ProcessRunner) -> Self {
        Self { runner }
    }

    /// Finds gpg (configured path first, see [`find_gpg`]) and uses the user's `GnuPG` home, or
    /// `homedir` if given. Refuses `GnuPG` older than 2.4.
    pub fn discover(configured: Option<&Path>, homedir: Option<PathBuf>) -> Result<Self, GpgError> {
        refuse_unusable_program(configured)?;
        let program = find_gpg(configured, &SystemEnvironment).ok_or(GpgError::NotFound)?;
        crate::version::require_supported_version(&program)?;
        Ok(Self::new(ProcessRunner::new(
            program,
            homedir,
            DEFAULT_TIMEOUT,
        )))
    }

    pub fn runner(&self) -> &ProcessRunner {
        &self.runner
    }

    /// The public key, ASCII-armored. With `only_address`, only the user IDs for that address are
    /// kept (`--export-filter keep-uid=mbox = ...`), so a fetched key brings no other identities.
    pub async fn export_key(
        &self,
        fingerprint: &Fingerprint,
        only_address: Option<&str>,
    ) -> Result<Vec<u8>, GpgError> {
        let mut export = arguments(&["--armor"]);
        if let Some(address) = only_address {
            let filter = format!("keep-uid=mbox = {}", validated_email(address)?);
            export.extend(arguments(&["--export-filter", &filter]));
        }
        export.extend(arguments(&["--export", "--", fingerprint.as_str()]));
        let output = run_gpg(
            &self.runner,
            export,
            &[],
            PassphrasePrompt::Never,
            Network::Forbidden,
        )
        .await?;
        if !output.succeeded() {
            return Err(GpgError::Failed(output.diagnostics()));
        }
        Ok(output.stdout)
    }

    async fn verdicts_with_signer_user_ids(
        &self,
        mut verdicts: Vec<SignatureVerdict>,
    ) -> Result<Vec<SignatureVerdict>, GpgError> {
        let fingerprints: Vec<String> = verdicts
            .iter()
            .filter_map(|verdict| verdict.primary_fingerprint.clone())
            .collect();
        if fingerprints.is_empty() {
            return Ok(verdicts);
        }
        let keys = list_keys_with(&self.runner, false, &fingerprints).await?;
        for verdict in &mut verdicts {
            let signer_key = keys
                .iter()
                .find(|key| Some(&key.fingerprint) == verdict.primary_fingerprint.as_ref());
            if let Some(key) = signer_key {
                verdict.signer_user_ids.clone_from(&key.user_ids);
            }
        }
        Ok(verdicts)
    }
}

/// Runs gpg with Hermod's fixed options: never interactive on the terminal, UTF-8 output, no
/// key import from signatures, no network unless `network` allows it, and no pinentry when `prompt` forbids it.
pub(crate) async fn run_gpg(
    runner: &ProcessRunner,
    arguments: Vec<OsString>,
    stdin: &[u8],
    prompt: PassphrasePrompt,
    network: Network,
) -> Result<RunOutput, GpgError> {
    // No key enters the keyring as a side effect: a key block embedded in a signature is not
    // imported even if the user's gpg.conf has auto-key-import.
    let mut all_arguments: Vec<OsString> = [
        "--no-tty",
        "--no-verbose",
        "--display-charset",
        "utf-8",
        "--no-auto-key-import",
    ]
    .map(OsString::from)
    .to_vec();
    if network == Network::Forbidden {
        all_arguments
            .extend(["--no-auto-key-locate", "--no-auto-key-retrieve"].map(OsString::from));
    }
    if prompt == PassphrasePrompt::Never {
        // "error" rather than "cancel": gpg-agent then reports NO_PIN_ENTRY (85), which is
        // distinguishable from a user cancelling a real prompt.
        all_arguments.extend(["--pinentry-mode", "error"].map(OsString::from));
    }
    all_arguments.extend(arguments);
    let limit = match prompt {
        PassphrasePrompt::Allow => runner.timeout().max(PROMPT_TIMEOUT),
        PassphrasePrompt::Never => runner.timeout(),
    };
    runner
        .prepare_daemons(prompt, network == Network::Allowed)
        .await?;
    runner.run_within(all_arguments, stdin, limit).await
}

/// A configured program that cannot work as Hermod's gpg is an error, not skipped silently
/// like the ones found elsewhere.
pub(crate) fn refuse_unusable_program(configured: Option<&Path>) -> Result<(), GpgError> {
    match configured {
        Some(path) if path.is_file() && crate::discovery::is_posix_runtime_build(path) => {
            Err(GpgError::PosixRuntimeBuild(path.to_path_buf()))
        }
        Some(path) if path.is_file() && crate::discovery::is_chocolatey_shim(path) => {
            Err(GpgError::ChocolateyShim(path.to_path_buf()))
        }
        _ => Ok(()),
    }
}

pub(crate) fn arguments(texts: &[&str]) -> Vec<OsString> {
    texts.iter().map(OsString::from).collect()
}

async fn list_keys_with(
    runner: &ProcessRunner,
    secret: bool,
    patterns: &[String],
) -> Result<Vec<Key>, GpgError> {
    let mut listing = arguments(&[
        "--with-colons",
        "--fixed-list-mode",
        "--with-fingerprint",
        "--with-subkey-fingerprint",
        "--with-keygrip",
        if secret {
            "--list-secret-keys"
        } else {
            "--list-keys"
        },
        "--",
    ]);
    listing.extend(patterns.iter().map(OsString::from));
    let output = run_gpg(
        runner,
        listing,
        &[],
        PassphrasePrompt::Never,
        Network::Forbidden,
    )
    .await?;
    let keys = parse_key_listing(&String::from_utf8_lossy(&output.stdout));
    // A pattern without a match makes gpg fail; an empty keyring does not.
    if keys.is_empty() && !output.succeeded() && patterns.is_empty() {
        return Err(GpgError::Failed(output.diagnostics()));
    }
    Ok(keys)
}

pub(crate) fn validated_email(email: &str) -> Result<&str, GpgError> {
    let trimmed = email.trim();
    let valid = !trimmed.starts_with('-') && email_of_user_id(trimmed).as_deref() == Some(trimmed);
    if valid {
        Ok(trimmed)
    } else {
        Err(GpgError::InvalidEmail(email.to_owned()))
    }
}

/// Fetches keys for `email` into the temporary home `runner` uses and exports each matching one.
async fn locate_in_home(runner: &ProcessRunner, email: &str) -> Result<Vec<ExternalKey>, GpgError> {
    let lookup = arguments(&[
        "--auto-key-locate",
        EXTERNAL_LOOKUP_MECHANISMS,
        "--locate-external-keys",
        "--",
        email,
    ]);
    let output = run_gpg(
        runner,
        lookup,
        &[],
        PassphrasePrompt::Never,
        Network::Allowed,
    )
    .await?;
    let keys: Vec<Key> = list_keys_with(runner, false, &[])
        .await?
        .into_iter()
        .filter(|key| key.user_ids_for(email).next().is_some())
        .collect();
    if keys.is_empty() && !output.succeeded() {
        return Err(GpgError::Failed(output.diagnostics()));
    }
    let lookup_backend = GpgBackend::new(runner.clone());
    let mut found = Vec::with_capacity(keys.len());
    for key in keys {
        let Ok(fingerprint) = Fingerprint::parse(&key.fingerprint) else {
            continue;
        };
        let armored = lookup_backend.export_key(&fingerprint, Some(email)).await?;
        if !armored.is_empty() {
            found.push(ExternalKey { key, armored });
        }
    }
    Ok(found)
}

/// Copies the user's `dirmngr.conf` (keyserver, Tor and proxy settings) into the lookup home, so
/// the lookup goes the way the user configured. A config that cannot be copied stops the lookup
/// rather than bypassing, say, Tor.
async fn copy_dirmngr_config(user_home: Option<&Path>, lookup_home: &Path) -> Result<(), GpgError> {
    let Some(source) = user_home.map(|home| home.join(DIRMNGR_CONFIG)) else {
        return Ok(());
    };
    if !tokio::fs::try_exists(&source).await.unwrap_or(false) {
        return Ok(());
    }
    tokio::fs::copy(&source, lookup_home.join(DIRMNGR_CONFIG))
        .await
        .map(|_| ())
        .map_err(|error| GpgError::Failed(format!("could not copy {}: {error}", source.display())))
}

/// Writes the detached signature to a temporary file for `gpg --verify <file> -`.
fn signature_file(signature: &[u8]) -> Result<tempfile::NamedTempFile, GpgError> {
    let mut file =
        tempfile::NamedTempFile::new().map_err(|error| GpgError::Failed(error.to_string()))?;
    file.write_all(signature)
        .and_then(|()| file.flush())
        .map_err(|error| GpgError::Failed(error.to_string()))?;
    Ok(file)
}

impl CryptoBackend for GpgBackend {
    async fn sign_detached(
        &self,
        data: &[u8],
        signer: &Fingerprint,
        prompt: PassphrasePrompt,
    ) -> Result<DetachedSignature, GpgError> {
        let sign = arguments(&[
            "--armor",
            "--detach-sign",
            "--local-user",
            signer.as_str(),
            "--output",
            "-",
        ]);
        let output = run_gpg(&self.runner, sign, data, prompt, Network::Forbidden).await?;
        let hash_algorithm = output.status.iter().find_map(|event| match event {
            StatusEvent::SigCreated { hash_algorithm, .. } => Some(*hash_algorithm),
            _ => None,
        });
        let created = hash_algorithm.filter(|_| output.succeeded() && !output.stdout.is_empty());
        let Some(hash_algorithm) = created else {
            return Err(failure(&output, GpgError::Failed(output.diagnostics())));
        };
        let micalg = micalg(hash_algorithm).ok_or_else(|| {
            GpgError::Failed(format!("unsupported hash algorithm {hash_algorithm}"))
        })?;
        Ok(DetachedSignature {
            signature: output.stdout,
            micalg: micalg.to_owned(),
        })
    }

    async fn encrypt(&self, data: &[u8], request: &EncryptRequest) -> Result<Vec<u8>, GpgError> {
        if request.recipients.is_empty() && request.hidden_recipients.is_empty() {
            return Err(GpgError::NoRecipients);
        }
        // The fingerprints were vetted by `resolve_recipients` (usable, encryption-capable,
        // matching user ID); gpg still refuses revoked, expired or non-encrypting keys.
        let mut encrypt = arguments(&[
            "--trust-model",
            "always",
            "--armor",
            "--encrypt",
            "--output",
            "-",
        ]);
        for recipient in request.visible_recipients() {
            encrypt.extend(arguments(&["--recipient", recipient.as_str()]));
        }
        for recipient in &request.hidden_recipients {
            encrypt.extend(arguments(&["--hidden-recipient", recipient.as_str()]));
        }
        if let Some(signer) = &request.signer {
            encrypt.extend(arguments(&["--sign", "--local-user", signer.as_str()]));
        }
        let output = run_gpg(
            &self.runner,
            encrypt,
            data,
            request.prompt,
            Network::Forbidden,
        )
        .await?;
        let invalid = invalid_recipients(&output);
        if !invalid.is_empty() {
            return Err(GpgError::InvalidRecipients(invalid));
        }
        let encrypted = output.succeeded()
            && !output.stdout.is_empty()
            && output.has(|event| *event == StatusEvent::EndEncryption);
        let signed = request.signer.is_none()
            || output.has(|event| matches!(event, StatusEvent::SigCreated { .. }));
        if !(encrypted && signed) {
            return Err(failure(&output, GpgError::Failed(output.diagnostics())));
        }
        Ok(output.stdout)
    }

    async fn decrypt(&self, data: &[u8], prompt: PassphrasePrompt) -> Result<Decrypted, GpgError> {
        // Always to stdout: gpg 2.5 reports BADSIG for sign+encrypt when decrypting to /dev/null.
        let decrypt = arguments(&["--decrypt", "--output", "-"]);
        let output = run_gpg(&self.runner, decrypt, data, prompt, Network::Forbidden).await?;
        let mut decrypted = evaluate_decryption(output)?;
        decrypted.signatures = self
            .verdicts_with_signer_user_ids(decrypted.signatures)
            .await?;
        Ok(decrypted)
    }

    async fn verify_detached(
        &self,
        data: &[u8],
        signature: &[u8],
    ) -> Result<Vec<SignatureVerdict>, GpgError> {
        let signature_file = signature_file(signature)?;
        let mut verify = arguments(&["--verify", "--"]);
        verify.extend([
            signature_file.path().as_os_str().to_owned(),
            OsString::from("-"),
        ]);
        // Verifying never needs a secret key, so never ask for a passphrase.
        let output = run_gpg(
            &self.runner,
            verify,
            data,
            PassphrasePrompt::Never,
            Network::Forbidden,
        )
        .await?;
        let verdicts = crate::verdict::signature_verdicts(&output.status);
        if verdicts.is_empty() {
            return Err(failure(&output, GpgError::NoSignature));
        }
        self.verdicts_with_signer_user_ids(verdicts).await
    }

    async fn resolve_recipients(
        &self,
        requests: &[RecipientRequest],
    ) -> Result<Vec<RecipientResolution>, GpgError> {
        let keys = self.list_keys(false).await?;
        Ok(requests
            .iter()
            .map(|request| RecipientResolution {
                address: request.address.clone(),
                resolution: resolve(&keys, request),
            })
            .collect())
    }

    async fn locate_external(&self, email: &str) -> Result<Vec<ExternalKey>, GpgError> {
        let email = validated_email(email)?;
        // A fresh home keeps the lookup out of the user's keyring; its prefix stays short for the
        // agent's socket path limit.
        let home = tempfile::Builder::new()
            .prefix("hg")
            .tempdir()
            .map_err(|error| GpgError::Failed(error.to_string()))?;
        let lookup_runner = self.runner.with_homedir(home.path());
        let user_home = self.runner.home_directory().await;
        let found = match copy_dirmngr_config(user_home.as_deref(), home.path()).await {
            Ok(()) => locate_in_home(&lookup_runner, email).await,
            Err(error) => Err(error),
        };
        self.runner.kill_daemons(home.path()).await;
        found
    }

    async fn import(&self, keys: &[u8]) -> Result<ImportSummary, GpgError> {
        let import = arguments(&["--import-options", IMPORT_OPTIONS, "--import"]);
        let output = run_gpg(
            &self.runner,
            import,
            keys,
            PassphrasePrompt::Never,
            Network::Forbidden,
        )
        .await?;
        let summary = import_summary(&output);
        if summary.fingerprints.is_empty() && !output.succeeded() {
            return Err(GpgError::Failed(output.diagnostics()));
        }
        Ok(summary)
    }

    async fn list_keys(&self, secret: bool) -> Result<Vec<Key>, GpgError> {
        list_keys_with(&self.runner, secret, &[]).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn copies_the_users_dirmngr_config_into_the_lookup_home() {
        let user_home = tempfile::tempdir().unwrap();
        let lookup_home = tempfile::tempdir().unwrap();
        copy_dirmngr_config(Some(user_home.path()), lookup_home.path())
            .await
            .unwrap();
        assert!(!lookup_home.path().join(DIRMNGR_CONFIG).exists());

        std::fs::write(user_home.path().join(DIRMNGR_CONFIG), "use-tor\n").unwrap();
        copy_dirmngr_config(Some(user_home.path()), lookup_home.path())
            .await
            .unwrap();
        let copied = std::fs::read_to_string(lookup_home.path().join(DIRMNGR_CONFIG)).unwrap();
        assert_eq!(copied, "use-tor\n");
        copy_dirmngr_config(None, lookup_home.path()).await.unwrap();
    }

    #[test]
    fn accepts_plain_addresses_only() {
        assert_eq!(validated_email(" bob@example.org "), Ok("bob@example.org"));
        assert!(validated_email("-bob@example.org").is_err());
        assert!(validated_email("Bob <bob@example.org>").is_err());
        assert!(validated_email("bob").is_err());
    }
}
