//! gpg for Autocrypt: reading a peer's keydata without importing it anywhere, exporting the
//! own key in the minimal form the `Autocrypt` header carries, and encrypting to keys that are
//! not in the keyring.
//!
//! Autocrypt keys never enter a keyring for good: Hermod keeps them in its store (they are an
//! opportunistic key source, not keys the user imported) and gpg only sees them for one run.
//! `--keyring`/`--no-default-keyring` cannot do that instead: an extra keyring mixes into every
//! listing and trust computation of the home it is added to, and a home that uses keyboxd
//! (the default for new homes since `GnuPG` 2.4.1) ignores `--keyring` altogether.

use std::ffi::OsString;

use crate::GpgError;
use crate::backend::{EncryptRequest, PassphrasePrompt};
use crate::gpg::{GpgBackend, Network, arguments, run_gpg, validated_email};
use crate::keys::{Fingerprint, Key, parse_key_listing};
use crate::runner::ProcessRunner;

impl GpgBackend {
    /// The keys in `keydata` (binary or armored) as gpg would list them, without importing
    /// anything (`--show-keys` is a dry run). They are listed as gpg sees them in isolation:
    /// never verified.
    pub async fn show_keys(&self, keydata: &[u8]) -> Result<Vec<Key>, GpgError> {
        let show = arguments(&[
            "--with-colons",
            "--fixed-list-mode",
            "--with-fingerprint",
            "--with-subkey-fingerprint",
            "--import-options",
            "show-only,import-minimal",
            "--import",
        ]);
        let output = run_gpg(
            self.runner(),
            show,
            keydata,
            PassphrasePrompt::Never,
            Network::Forbidden,
        )
        .await?;
        let keys = parse_key_listing(&String::from_utf8_lossy(&output.stdout));
        if keys.is_empty() && !output.succeeded() {
            return Err(GpgError::Failed(output.diagnostics()));
        }
        Ok(keys)
    }

    /// The own public key for the `Autocrypt` header (binary): the primary key, the user ID
    /// for `address` and the usable encryption subkeys, each with only its newest
    /// self-signature (Autocrypt Level 1, "minimal" key).
    pub async fn export_autocrypt_key(
        &self,
        fingerprint: &Fingerprint,
        address: &str,
    ) -> Result<Vec<u8>, GpgError> {
        let keep_user_id = format!("keep-uid=mbox = {}", validated_email(address)?);
        let mut export = arguments(&[
            "--export-options",
            "export-minimal",
            "--export-filter",
            &keep_user_id,
            "--export-filter",
            "drop-subkey=usage !~ e || expired -t || revoked -t",
            "--export",
            "--",
        ]);
        export.push(OsString::from(fingerprint.as_str()));
        let output = run_gpg(
            self.runner(),
            export,
            &[],
            PassphrasePrompt::Never,
            Network::Forbidden,
        )
        .await?;
        if !output.succeeded() || output.stdout.is_empty() {
            return Err(GpgError::Failed(output.diagnostics()));
        }
        Ok(output.stdout)
    }

    /// [`crate::CryptoBackend::encrypt`] to recipients of which some are only in `extra_keys`
    /// (keydata Hermod keeps outside any keyring): runs in a throwaway home holding the public
    /// keys of the request from the keyring plus `extra_keys`, so neither the keyring nor any
    /// other home gains a key. Signing is not done here (no secret key is in that home).
    pub async fn encrypt_with_keys(
        &self,
        data: &[u8],
        request: &EncryptRequest,
        extra_keys: &[Vec<u8>],
    ) -> Result<Vec<u8>, GpgError> {
        if request.signer.is_some() {
            return Err(GpgError::Failed(
                "signing is not possible while encrypting to Autocrypt keys".to_owned(),
            ));
        }
        let home = tempfile::Builder::new()
            .prefix("hg")
            .tempdir()
            .map_err(|error| GpgError::Failed(error.to_string()))?;
        let throwaway = GpgBackend::new(self.runner().with_homedir(home.path()));
        let result = async {
            let mut keys = self.export_public_keys(request).await?;
            keys.extend(extra_keys.iter().flatten());
            import_into(throwaway.runner(), &keys).await?;
            // Only public keys are in that home: nothing to ask for.
            let request = EncryptRequest {
                prompt: PassphrasePrompt::Never,
                ..request.clone()
            };
            crate::CryptoBackend::encrypt(&throwaway, data, &request).await
        }
        .await;
        self.runner().kill_daemons(home.path()).await;
        result
    }

    /// The keyring's public keys of every fingerprint `request` names (missing ones are
    /// simply not exported; the extra keys must provide them).
    async fn export_public_keys(&self, request: &EncryptRequest) -> Result<Vec<u8>, GpgError> {
        let mut export = arguments(&["--export", "--"]);
        export.extend(
            request
                .recipients
                .iter()
                .chain(&request.hidden_recipients)
                .chain([&request.encrypt_to_self])
                .map(|fingerprint| OsString::from(fingerprint.as_str())),
        );
        let output = run_gpg(
            self.runner(),
            export,
            &[],
            PassphrasePrompt::Never,
            Network::Forbidden,
        )
        .await?;
        Ok(output.stdout)
    }
}

/// Imports public keys into the throwaway home `runner` uses.
async fn import_into(runner: &ProcessRunner, keys: &[u8]) -> Result<(), GpgError> {
    let import = arguments(&["--import-options", "import-minimal", "--import"]);
    let output = run_gpg(
        runner,
        import,
        keys,
        PassphrasePrompt::Never,
        Network::Forbidden,
    )
    .await?;
    if output.succeeded()
        || !crate::evaluation::import_summary(&output)
            .fingerprints
            .is_empty()
    {
        Ok(())
    } else {
        Err(GpgError::Failed(output.diagnostics()))
    }
}
