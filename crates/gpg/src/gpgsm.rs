//! [`CryptoBackend`] for S/MIME by calling the user's gpgsm (`GnuPG`'s X.509 and CMS tool), so
//! the user's keybox, trustlist, gpg-agent and pinentry are used.
//!
//! Certificate chains are validated by gpgsm against its trustlist (`trustlist.txt`). By
//! default nothing goes to the network: no CRL or OCSP checks and no dirmngr at all, because
//! fetching a CRL tells the CA (and everyone on the path) whose mail is being read, and can
//! take long. [`RevocationChecks::Online`] turns CRL checks through dirmngr on; verdicts say
//! whether revocation was checked.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::GpgError;
use crate::backend::{
    CryptoBackend, Decrypted, DetachedSignature, EncryptRequest, ExternalKey, ImportSummary,
    PassphrasePrompt,
};
use crate::discovery::{SystemEnvironment, find_gpgsm};
use crate::evaluation::{failure, import_summary, invalid_recipients};
use crate::gpg::{DEFAULT_TIMEOUT, PROMPT_TIMEOUT};
use crate::keys::{
    Fingerprint, Key, Validity, first_certificate_subject, parse_certificate_listing,
};
use crate::resolution::{RecipientRequest, RecipientResolution, resolve};
use crate::runner::{ProcessRunner, RunOutput};
use crate::status::{StatusEvent, TrustLevel};
use crate::verdict::{RevocationCheck, SignatureStatus, SignatureVerdict, signature_verdicts};

/// Log texts gpgsm (through gpg-agent) uses when a passphrase was needed but not given.
const PASSPHRASE_TEXTS: [&str; 4] = [
    "No pinentry",
    "Bad passphrase",
    "Operation cancelled",
    "No passphrase given",
];

/// Log text of an `AuthEnvelopedData` message whose authentication tag does not match.
const NOT_AUTHENTIC_TEXT: &str = "data is not authentic";

/// The DER of the content type `id-ct-authEnvelopedData` (1.2.840.113549.1.9.16.1.23, RFC
/// 5083): the only CMS encryption with integrity protection.
const AUTH_ENVELOPED_DATA: [u8; 13] = [
    0x06, 0x0b, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x10, 0x01, 0x17,
];

/// The line of gpgsm's audit log that sums up the revocation checks of a signer's chain; only
/// `Good` means a CRL (or OCSP) check was made and passed. gpgsm skips certificates without a
/// CRL distribution point silently (`n/a`), so a valid chain alone proves nothing.
const AUDIT_REVOCATION_LINE: &str = "CRL/OCSP check of certificates:";
/// How much of the audit log is read.
const MAX_AUDIT_BYTES: u64 = 1024 * 1024;

/// Whether gpgsm checks certificates for revocation (CRLs through dirmngr).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RevocationChecks {
    /// No network: no CRL or OCSP, dirmngr is not used (the default).
    #[default]
    Offline,
    /// CRL checks through dirmngr, which fetches CRLs from the CAs.
    Online,
}

/// S/MIME through the gpgsm binary.
#[derive(Debug, Clone)]
pub struct GpgsmBackend {
    runner: ProcessRunner,
    revocation: RevocationChecks,
    /// dirmngr was made sure of for this backend's runs ([`Self::for_verification`]).
    dirmngr_ensured: bool,
}

impl GpgsmBackend {
    /// `runner` must run gpgsm; its log is read from stderr (gpgsm ignores `--log-file`).
    pub fn new(runner: ProcessRunner) -> Self {
        Self {
            runner: runner.without_log_file(),
            revocation: RevocationChecks::Offline,
            dirmngr_ensured: false,
        }
    }

    /// Finds gpgsm (configured path first, see [`find_gpgsm`]) and uses the user's `GnuPG`
    /// home, or `homedir` if given. Refuses `GnuPG` older than 2.4.
    pub fn discover(configured: Option<&Path>, homedir: Option<PathBuf>) -> Result<Self, GpgError> {
        crate::gpg::refuse_unusable_program(configured)?;
        let program = find_gpgsm(configured, &SystemEnvironment).ok_or(GpgError::GpgsmNotFound)?;
        crate::version::require_supported_version(&program)?;
        Ok(Self::new(ProcessRunner::new(
            program,
            homedir,
            DEFAULT_TIMEOUT,
        )))
    }

    /// The same backend with `checks` for revocation.
    #[must_use]
    pub fn with_revocation_checks(&self, checks: RevocationChecks) -> Self {
        Self {
            runner: self.runner.clone(),
            revocation: checks,
            dirmngr_ensured: false,
        }
    }

    pub fn revocation_checks(&self) -> RevocationChecks {
        self.revocation
    }

    pub fn runner(&self) -> &ProcessRunner {
        &self.runner
    }

    /// Certificates with an email address, their chains validated; with `secret`, only those
    /// with a secret key. `patterns` narrow the listing (fingerprints, addresses).
    pub async fn list_certificates(
        &self,
        secret: bool,
        patterns: &[String],
    ) -> Result<Vec<Key>, GpgError> {
        let mut listing = arguments(&[
            "--with-colons",
            "--with-validation",
            if secret {
                "--list-secret-keys"
            } else {
                "--list-keys"
            },
            "--",
        ]);
        listing.extend(patterns.iter().map(OsString::from));
        let output = self.run(listing, &[], PassphrasePrompt::Never).await?;
        let certificates = parse_certificate_listing(&String::from_utf8_lossy(&output.stdout));
        // A pattern without a match makes gpgsm fail; an empty keybox does not.
        if certificates.is_empty() && !output.succeeded() && patterns.is_empty() {
            return Err(GpgError::Failed(output.diagnostics()));
        }
        Ok(certificates)
    }

    /// Checks an opaque signed message (`signed-data` with the content inside); returns the
    /// content and the verdicts.
    pub async fn verify_opaque(
        &self,
        data: &[u8],
    ) -> Result<(Vec<u8>, Vec<SignatureVerdict>), GpgError> {
        let verify = arguments(&["--verify", "--output", "-", "--", "-"]);
        let (backend, unavailable) = self.for_verification().await;
        let (output, revocation_checked) = backend.run_verify(verify, data).await?;
        let verdicts = signature_verdicts(&output.status);
        if verdicts.is_empty() {
            return Err(failure(&output, GpgError::NoSignature));
        }
        let revocation = revocation_check(revocation_checked, unavailable);
        let verdicts = backend.with_certificates(verdicts, &revocation).await?;
        Ok((output.stdout, verdicts))
    }

    /// Imports a PKCS#12 file (certificate and secret key); gpg-agent asks for its passphrase
    /// and for the one that protects the key from then on.
    pub async fn import_pkcs12(
        &self,
        data: &[u8],
        prompt: PassphrasePrompt,
    ) -> Result<ImportSummary, GpgError> {
        self.import_with(data, prompt).await
    }

    /// The subject (distinguished name) of the certificate `fingerprint`; `None` if gpgsm
    /// does not list it.
    pub async fn certificate_subject(
        &self,
        fingerprint: &Fingerprint,
    ) -> Result<Option<String>, GpgError> {
        let listing = arguments(&["--with-colons", "--list-keys", "--", fingerprint.as_str()]);
        let output = self.run(listing, &[], PassphrasePrompt::Never).await?;
        Ok(first_certificate_subject(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }

    async fn import_with(
        &self,
        data: &[u8],
        prompt: PassphrasePrompt,
    ) -> Result<ImportSummary, GpgError> {
        let output = self.run(arguments(&["--import"]), data, prompt).await?;
        let summary = import_summary(&output);
        if summary.fingerprints.is_empty() {
            return Err(failure(&output, GpgError::Failed(output.diagnostics())));
        }
        Ok(summary)
    }

    /// Runs gpgsm with Hermod's fixed options: never interactive on the terminal, DER output,
    /// only the recipients asked for, the
    /// revocation policy, and no pinentry when `prompt` forbids it.
    async fn run(
        &self,
        arguments: Vec<OsString>,
        stdin: &[u8],
        prompt: PassphrasePrompt,
    ) -> Result<RunOutput, GpgError> {
        // DER output and no extra recipients, whatever the user's gpgsm.conf says: the MIME
        // writer base64-encodes DER, and each Bcc copy must name its recipients only.
        let mut all_arguments = ["--no-tty", "--no-armor", "--no-encrypt-to"]
            .map(OsString::from)
            .to_vec();
        let network: &[&str] = match self.revocation {
            RevocationChecks::Offline => &[
                "--disable-dirmngr",
                "--disable-crl-checks",
                "--disable-ocsp",
            ],
            RevocationChecks::Online => &["--enable-crl-checks"],
        };
        all_arguments.extend(network.iter().map(OsString::from));
        if prompt == PassphrasePrompt::Never {
            all_arguments.extend(["--pinentry-mode", "error"].map(OsString::from));
        }
        all_arguments.extend(arguments);
        let limit = match prompt {
            PassphrasePrompt::Allow => self.runner.timeout().max(PROMPT_TIMEOUT),
            PassphrasePrompt::Never => self.runner.timeout(),
        };
        self.runner
            .prepare_daemons(
                prompt,
                self.revocation == RevocationChecks::Online && !self.dirmngr_ensured,
            )
            .await?;
        run_gpgsm(&self.runner, all_arguments, stdin, limit).await
    }

    /// The backend a verification runs with, and why it cannot check revocation as it should.
    /// On Windows dirmngr must run before gpgsm when it checks online (see
    /// `ProcessRunner::prepare_daemons`), else the run fails; a verification, whose verdicts
    /// say what became of the revocation check, checks offline instead when dirmngr can neither
    /// be started nor answers. dirmngr is made sure of once, here, for all its runs. Elsewhere
    /// gpgsm starts dirmngr itself.
    #[cfg(windows)]
    async fn for_verification(&self) -> (Self, Option<String>) {
        if self.revocation != RevocationChecks::Online {
            return (self.clone(), None);
        }
        match self.runner.ensure_dirmngr().await {
            Ok(()) => (
                Self {
                    dirmngr_ensured: true,
                    ..self.clone()
                },
                None,
            ),
            Err(error) => (
                self.with_revocation_checks(RevocationChecks::Offline),
                Some(error.to_string()),
            ),
        }
    }

    /// See the Windows version: here the backend itself.
    #[cfg(not(windows))]
    fn for_verification(&self) -> std::future::Ready<(Self, Option<String>)> {
        std::future::ready((self.clone(), None))
    }

    /// Runs a verification; with revocation checks on, gpgsm writes an audit log, which tells
    /// whether the signers' certificates were really checked for revocation.
    async fn run_verify(
        &self,
        verify: Vec<OsString>,
        data: &[u8],
    ) -> Result<(RunOutput, bool), GpgError> {
        if self.revocation == RevocationChecks::Offline {
            let output = self.run(verify, data, PassphrasePrompt::Never).await?;
            return Ok((output, false));
        }
        let directory = tempfile::Builder::new()
            .prefix("hermod-gpgsm")
            .tempdir()
            .map_err(|error| GpgError::Launch(error.to_string()))?;
        let audit_log = directory.path().join("audit.txt");
        let mut all_arguments = vec![OsString::from("--audit-log"), audit_log.clone().into()];
        all_arguments.extend(verify);
        let output = self
            .run(all_arguments, data, PassphrasePrompt::Never)
            .await?;
        let mut audit = Vec::new();
        if let Ok(file) = std::fs::File::open(&audit_log) {
            use std::io::Read;
            let _ = file.take(MAX_AUDIT_BYTES).read_to_end(&mut audit);
        }
        Ok((output, revocation_checked(&String::from_utf8_lossy(&audit))))
    }

    /// Adds to each verdict what the signer's certificate says: its addresses (verified only
    /// when gpgsm validated the chain), its issuer, and whether revocation was checked.
    async fn with_certificates(
        &self,
        mut verdicts: Vec<SignatureVerdict>,
        revocation: &RevocationCheck,
    ) -> Result<Vec<SignatureVerdict>, GpgError> {
        for verdict in &mut verdicts {
            let fingerprint = verdict
                .signer_fingerprint
                .clone()
                .unwrap_or_else(|| verdict.key_id.clone());
            if Fingerprint::parse(&fingerprint).is_err() {
                continue;
            }
            let certificates = self.list_certificates(false, &[fingerprint]).await?;
            let chain_valid = verdict.trust == Some(TrustLevel::Fully);
            if let Some(certificate) = certificates.into_iter().next() {
                apply_certificate(verdict, certificate, chain_valid);
            }
            verdict.revocation = verdict_revocation(revocation, chain_valid, verdict.status);
        }
        Ok(verdicts)
    }

    /// Fails unless gpgsm validates the chain of `certificate` to a trusted root (checked
    /// without pinentry, so gpg-agent never asks whether to trust a root).
    async fn require_valid_chain(&self, certificate: &Fingerprint) -> Result<(), GpgError> {
        let listed = self
            .list_certificates(false, &[certificate.to_string()])
            .await?;
        if listed.iter().any(|listed| {
            listed
                .fingerprint
                .eq_ignore_ascii_case(certificate.as_str())
                && listed.validity.is_verified()
        }) {
            Ok(())
        } else {
            Err(GpgError::UntrustedCertificate(certificate.to_string()))
        }
    }

    /// Whether any of the key IDs a message is encrypted to belongs to an own certificate.
    async fn has_secret_key_for(&self, key_ids: &[String]) -> Result<bool, GpgError> {
        let own = self.list_certificates(true, &[]).await?;
        Ok(key_ids.iter().any(|key_id| {
            own.iter().any(|certificate| {
                certificate
                    .fingerprint
                    .to_ascii_uppercase()
                    .ends_with(&key_id.to_ascii_uppercase())
            })
        }))
    }

    async fn decryption_error(
        &self,
        output: &RunOutput,
        encrypted_to: Vec<String>,
    ) -> Result<GpgError, GpgError> {
        if PASSPHRASE_TEXTS
            .iter()
            .any(|text| output.log.contains(text))
        {
            return Ok(GpgError::PassphraseNeeded);
        }
        if output.log.contains(NOT_AUTHENTIC_TEXT) {
            return Ok(GpgError::IntegrityCheckFailed);
        }
        if self.has_secret_key_for(&encrypted_to).await? {
            Ok(GpgError::DecryptionFailed(output.diagnostics()))
        } else {
            Ok(GpgError::NoSecretKey(encrypted_to))
        }
    }
}

/// The signer's certificate details for a verdict; its addresses count as verified only with a
/// valid chain.
fn apply_certificate(verdict: &mut SignatureVerdict, certificate: Key, chain_valid: bool) {
    let validity = if chain_valid {
        Validity::Full
    } else {
        Validity::Undefined
    };
    verdict.signer_user_ids = certificate
        .user_ids
        .into_iter()
        .map(|mut user_id| {
            if !user_id.validity.is_unusable() {
                user_id.validity = validity;
            }
            user_id
        })
        .collect();
    verdict.issuer = certificate.issuer;
    verdict.primary_fingerprint = Some(certificate.fingerprint);
}

/// What became of the revocation check for one signature of a verification whose checks went
/// as `revocation` says: only a good signature with a valid chain is checked at all, so any
/// other is `Off` (a bad or revoked signature never reads "could not be checked").
fn verdict_revocation(
    revocation: &RevocationCheck,
    chain_valid: bool,
    status: SignatureStatus,
) -> RevocationCheck {
    if chain_valid && status == SignatureStatus::Good {
        revocation.clone()
    } else {
        RevocationCheck::Off
    }
}

/// What became of a verification's revocation checks: they could not be made (`unavailable`
/// says why), or the audit log says whether they were.
fn revocation_check(checked: bool, unavailable: Option<String>) -> RevocationCheck {
    match unavailable {
        Some(reason) => RevocationCheck::Unavailable(reason),
        None if checked => RevocationCheck::Checked,
        None => RevocationCheck::Off,
    }
}

/// Whether gpgsm's audit log says that every signer's chain passed a CRL or OCSP check. The
/// log quotes certificate names unescaped, so a hostile name can add lines, but never remove
/// gpgsm's own: every summary line must say `Good`.
fn revocation_checked(audit: &str) -> bool {
    let mut results = audit
        .lines()
        .filter_map(|line| line.split_once(AUDIT_REVOCATION_LINE))
        .map(|(_, result)| result.trim())
        .peekable();
    results.peek().is_some() && results.all(|result| result == "Good")
}

/// The RFC 8551 `micalg` name for a hash algorithm ID (the same IDs as `OpenPGP`'s).
fn smime_micalg(hash_algorithm: u32) -> Option<&'static str> {
    Some(match hash_algorithm {
        2 => "sha-1",
        8 => "sha-256",
        9 => "sha-384",
        10 => "sha-512",
        11 => "sha-224",
        _ => return None,
    })
}

fn arguments(texts: &[&str]) -> Vec<OsString> {
    texts.iter().map(OsString::from).collect()
}

/// The key IDs of the `ENC_TO` lines.
fn encrypted_to(output: &RunOutput) -> Vec<String> {
    output
        .status
        .iter()
        .filter_map(|event| match event {
            StatusEvent::EncTo { key_id } => Some(key_id.clone()),
            _ => None,
        })
        .collect()
}

/// Runs gpgsm with `input` on stdin.
#[cfg(not(windows))]
async fn run_gpgsm(
    runner: &ProcessRunner,
    arguments: Vec<OsString>,
    input: &[u8],
    limit: std::time::Duration,
) -> Result<RunOutput, GpgError> {
    runner.run_within(arguments, input, limit).await
}

/// How long a begun hand-over of gpgsm's input may still take once gpgsm ended.
#[cfg(windows)]
const HAND_OVER_SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

/// Runs gpgsm on Windows with its input through a named pipe ([`crate::input_pipe`]), served
/// while gpgsm runs: in place of the `-` after `--`, or as the last argument where the input
/// was implied. A run that stops before it read its input keeps its own error; one that
/// succeeds without having read all of it, or whose pipe another process opened, fails.
#[cfg(windows)]
async fn run_gpgsm(
    runner: &ProcessRunner,
    mut arguments: Vec<OsString>,
    input: &[u8],
    limit: std::time::Duration,
) -> Result<RunOutput, GpgError> {
    if input.is_empty() {
        return runner.run_within(arguments, input, limit).await;
    }
    let pipe = crate::input_pipe::InputPipe::create()
        .map_err(|error| GpgError::Launch(format!("input pipe: {error}")))?;
    let path = pipe.path().to_owned();
    let separator = arguments.iter().position(|argument| argument == "--");
    let named = arguments
        .iter()
        .rposition(|argument| argument == "-")
        .filter(|&index| separator.is_some_and(|separator| index > separator));
    match named {
        Some(index) => arguments[index] = path,
        None => arguments.push(path),
    }
    let (spawned, reader) = tokio::sync::oneshot::channel();
    let accepted = std::sync::atomic::AtomicBool::new(false);
    let serve = pipe.serve(input, reader, &accepted);
    let run = runner.run_watched(arguments, &[], limit, Some(spawned));
    tokio::pin!(serve, run);
    let mut served = None;
    let output = loop {
        tokio::select! {
            output = &mut run => break output?,
            result = &mut serve, if served.is_none() => served = Some(result),
        }
    };
    // The run can end before the hand-over is seen to: gpgsm can only have read anything once
    // the pipe was accepted (nothing is written before), so a hand-over that never began is not
    // waited for; one that began gets the time to see its last write and flush through.
    if served.is_none() && accepted.load(std::sync::atomic::Ordering::Relaxed) {
        served = tokio::time::timeout(HAND_OVER_SETTLE, &mut serve)
            .await
            .ok();
    }
    // gpgsm gets to the end of its input only once all of it was read (the pipe closes after
    // that), so a run that succeeded without it read something else, or nothing.
    match served {
        Some(Ok(())) => Ok(output),
        Some(Err(error)) if crate::input_pipe::WrongClient::is(&error) => {
            Err(GpgError::Failed(format!(
                "another program opened gpgsm's input ({error}); if {} is a launcher that \
                 starts gpgsm in turn, configure the real gpgsm.exe instead",
                runner.program().display()
            )))
        }
        _ if output.succeeded() => Err(GpgError::Failed(
            "gpgsm finished without reading all of its input".to_owned(),
        )),
        // gpgsm stopped early (a missing passphrase, a bad key): its own error tells why.
        _ => Ok(output),
    }
}

/// Writes the detached signature to a temporary file for `gpgsm --verify <file> -`.
fn signature_file(signature: &[u8]) -> Result<tempfile::NamedTempFile, GpgError> {
    let mut file =
        tempfile::NamedTempFile::new().map_err(|error| GpgError::Failed(error.to_string()))?;
    file.write_all(signature)
        .and_then(|()| file.flush())
        .map_err(|error| GpgError::Failed(error.to_string()))?;
    Ok(file)
}

impl CryptoBackend for GpgsmBackend {
    async fn sign_detached(
        &self,
        data: &[u8],
        signer: &Fingerprint,
        prompt: PassphrasePrompt,
    ) -> Result<DetachedSignature, GpgError> {
        // gpgsm validates the signer's chain while pinentry may be used; with a root not yet
        // trusted, gpg-agent would ask the user to trust it. Checked first, without pinentry.
        if prompt == PassphrasePrompt::Allow {
            self.require_valid_chain(signer).await?;
        }
        let sign = arguments(&[
            "--detach-sign",
            "--local-user",
            signer.as_str(),
            "--output",
            "-",
        ]);
        let output = self.run(sign, data, prompt).await?;
        let hash_algorithm = output.status.iter().find_map(|event| match event {
            StatusEvent::SigCreated { hash_algorithm, .. } => Some(*hash_algorithm),
            _ => None,
        });
        let created = hash_algorithm.filter(|_| output.succeeded() && !output.stdout.is_empty());
        let Some(hash_algorithm) = created else {
            let fallback = if PASSPHRASE_TEXTS
                .iter()
                .any(|text| output.log.contains(text))
            {
                GpgError::PassphraseNeeded
            } else {
                GpgError::Failed(output.diagnostics())
            };
            return Err(failure(&output, fallback));
        };
        let micalg = smime_micalg(hash_algorithm).ok_or_else(|| {
            GpgError::Failed(format!("unsupported hash algorithm {hash_algorithm}"))
        })?;
        Ok(DetachedSignature {
            signature: output.stdout,
            micalg: micalg.to_owned(),
        })
    }

    /// Encrypts to the recipients and the sender's certificate, if any (DER `EnvelopedData`).
    /// Hidden recipients and signing in the same step are refused: CMS names every recipient,
    /// and S/MIME signs the MIME entity before encrypting it. Not `AuthEnvelopedData`: gpgsm's
    /// AES-GCM output is not RFC 5084 (see `gpgsm_gcm_encryption_is_not_usable_yet` in the
    /// tests), so readers show this mail as text only.
    async fn encrypt(&self, data: &[u8], request: &EncryptRequest) -> Result<Vec<u8>, GpgError> {
        if !request.hidden_recipients.is_empty() {
            return Err(GpgError::CannotHideRecipients);
        }
        if request.signer.is_some() {
            return Err(GpgError::Failed(
                "S/MIME signs before encrypting, not in the same step".to_owned(),
            ));
        }
        if request.recipients.is_empty() {
            return Err(GpgError::NoRecipients);
        }
        let mut encrypt = arguments(&["--encrypt", "--output", "-"]);
        for recipient in request.visible_recipients() {
            encrypt.extend(arguments(&["--recipient", recipient.as_str()]));
        }
        // Encrypting needs no passphrase; without pinentry, gpg-agent cannot ask the user to
        // trust the root of a recipient's chain either.
        let output = self.run(encrypt, data, PassphrasePrompt::Never).await?;
        let invalid = invalid_recipients(&output);
        if !invalid.is_empty() {
            return Err(GpgError::InvalidRecipients(invalid));
        }
        if !output.succeeded() || output.stdout.is_empty() {
            return Err(failure(&output, GpgError::Failed(output.diagnostics())));
        }
        Ok(output.stdout)
    }

    /// Decrypts `EnvelopedData` or `AuthEnvelopedData`. gpgsm says `DECRYPTION_OKAY` even for
    /// data that is not encrypted at all, and not at all for good `AuthEnvelopedData`, so only
    /// a clean exit for a message with recipients (`ENC_TO`) and content counts. Only
    /// `AuthEnvelopedData` is integrity protected (gpgsm refuses it when its tag fails).
    async fn decrypt(&self, data: &[u8], prompt: PassphrasePrompt) -> Result<Decrypted, GpgError> {
        let decrypt = arguments(&["--decrypt", "--output", "-"]);
        let output = self.run(decrypt, data, prompt).await?;
        let encrypted_to = encrypted_to(&output);
        let failed = decryption_failed(&output);
        if encrypted_to.is_empty() {
            return Err(if output.succeeded() {
                GpgError::NotEncrypted
            } else {
                GpgError::DecryptionFailed(output.diagnostics())
            });
        }
        if failed {
            return Err(self.decryption_error(&output, encrypted_to).await?);
        }
        Ok(Decrypted {
            plaintext: output.stdout,
            integrity_protected: is_auth_enveloped(data),
            signatures: Vec::new(),
            encrypted_to,
        })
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
        let (backend, unavailable) = self.for_verification().await;
        let (output, revocation_checked) = backend.run_verify(verify, data).await?;
        let verdicts = signature_verdicts(&output.status);
        if verdicts.is_empty() {
            return Err(failure(&output, GpgError::NoSignature));
        }
        let revocation = revocation_check(revocation_checked, unavailable);
        backend.with_certificates(verdicts, &revocation).await
    }

    /// One certificate per address among those whose chain gpgsm validates; certificates of
    /// untrusted CAs, expired or revoked ones are never candidates.
    async fn resolve_recipients(
        &self,
        requests: &[RecipientRequest],
    ) -> Result<Vec<RecipientResolution>, GpgError> {
        let valid: Vec<Key> = self
            .list_certificates(false, &[])
            .await?
            .into_iter()
            .filter(|certificate| certificate.validity.is_verified())
            .collect();
        Ok(requests
            .iter()
            .map(|request| RecipientResolution {
                address: request.address.clone(),
                resolution: resolve(&valid, request),
            })
            .collect())
    }

    /// S/MIME has no lookup by address that Hermod uses (no LDAP directories): certificates
    /// come from signed mail or are imported.
    fn locate_external(
        &self,
        _email: &str,
    ) -> impl std::future::Future<Output = Result<Vec<ExternalKey>, GpgError>> + Send {
        std::future::ready(Ok(Vec::new()))
    }

    /// Imports certificates (DER or PEM); never asks for a passphrase.
    async fn import(&self, certificates: &[u8]) -> Result<ImportSummary, GpgError> {
        self.import_with(certificates, PassphrasePrompt::Never)
            .await
    }

    async fn list_keys(&self, secret: bool) -> Result<Vec<Key>, GpgError> {
        self.list_certificates(secret, &[]).await
    }
}

/// Whether a decryption run failed: an error exit (except the one gpgsm 2.4 gives after another
/// recipient's key), `DECRYPTION_FAILED`, or no content.
fn decryption_failed(output: &RunOutput) -> bool {
    !(output.succeeded() || decrypted_past_other_recipients(output))
        || output.has(|event| *event == StatusEvent::DecryptionFailed)
        || output.stdout.is_empty()
}

/// The log lines of a recipient whose key could not decrypt the session key (another
/// recipient's, without a secret key here), without the `gpgsm: ` prefix.
const OTHER_RECIPIENT_LOG: [&str; 3] = [
    "encrypted to ",
    "error decrypting session key: ",
    "decrypting session key failed: ",
];

/// Whether gpgsm decrypted although it exited with an error: gpgsm 2.4 (Linux distributions)
/// exits with 2 when a recipient before the user's could not be used, though it then decrypted
/// with the user's key and said `DECRYPTION_OKAY`; 2.5 exits cleanly. Counts only when every
/// log line is about recipients, so any other error still fails the decryption.
fn decrypted_past_other_recipients(output: &RunOutput) -> bool {
    output.exit_code == Some(2)
        && output.has(|event| *event == StatusEvent::DecryptionOkay)
        && output.log.lines().all(|line| {
            let message = line.strip_prefix("gpgsm: ").unwrap_or(line).trim();
            message.is_empty()
                || OTHER_RECIPIENT_LOG
                    .iter()
                    .any(|prefix| message.starts_with(prefix))
        })
}

/// Whether the DER `ContentInfo` `data` is `AuthEnvelopedData`: a SEQUENCE whose first
/// element is that content type. Anything else, or anything unreadable, counts as not.
fn is_auth_enveloped(data: &[u8]) -> bool {
    let Some((&0x30, rest)) = data.split_first() else {
        return false;
    };
    let Some((&length, rest)) = rest.split_first() else {
        return false;
    };
    // Short form, indefinite (BER, 0x80) or long form with up to 4 length bytes.
    let skip = match length {
        0..=0x80 => 0,
        0x81..=0x84 => usize::from(length & 0x7f),
        _ => return false,
    };
    rest.get(skip..)
        .is_some_and(|content| content.starts_with(&AUTH_ENVELOPED_DATA))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decrypt_output(exit_code: i32, okay: bool, log: &str) -> RunOutput {
        RunOutput {
            exit_code: Some(exit_code),
            stdout: b"plaintext".to_vec(),
            status: if okay {
                vec![StatusEvent::DecryptionOkay]
            } else {
                Vec::new()
            },
            log: log.to_owned(),
        }
    }

    #[test]
    fn gpgsm_2_4_failing_on_another_recipient_still_decrypted() {
        let other_first = "gpgsm: encrypted to rsa2048 key 5FDD4B315B2AA1FF\n\
            gpgsm: error decrypting session key: Not supported\n\
            gpgsm: decrypting session key failed: Not supported\n\
            gpgsm: encrypted to rsa2048 key C590D4F808B6C2EF\n";
        assert!(decrypted_past_other_recipients(&decrypt_output(
            2,
            true,
            other_first
        )));
        assert!(!decrypted_past_other_recipients(&decrypt_output(
            2,
            false,
            other_first
        )));
        assert!(!decrypted_past_other_recipients(&decrypt_output(
            2,
            true,
            &format!("{other_first}gpgsm: invalid padding with value 0\n")
        )));
        assert!(!decrypted_past_other_recipients(&decrypt_output(
            1,
            true,
            other_first
        )));
    }

    /// The exit gpgsm 2.4 gives after another recipient's key excuses nothing else.
    #[test]
    fn gpgsm_2_4_failing_on_another_recipient_excuses_no_failed_decryption() {
        let other_first = "gpgsm: encrypted to rsa2048 key 5FDD4B315B2AA1FF\n\
            gpgsm: error decrypting session key: Not supported\n\
            gpgsm: decrypting session key failed: Not supported\n";
        assert!(!decryption_failed(&decrypt_output(2, true, other_first)));
        let mut failed = decrypt_output(2, true, other_first);
        failed.status.push(StatusEvent::DecryptionFailed);
        assert!(decryption_failed(&failed));
        let mut empty = decrypt_output(2, true, other_first);
        empty.stdout.clear();
        assert!(decryption_failed(&empty));
        assert!(decryption_failed(&decrypt_output(
            2,
            true,
            &format!("{other_first}gpgsm: message decryption failed: Invalid data\n")
        )));
    }

    #[test]
    fn only_auth_enveloped_data_counts_as_integrity_protected() {
        let content_info = |length: &[u8], oid: &[u8]| {
            let mut der = vec![0x30];
            der.extend_from_slice(length);
            der.extend_from_slice(oid);
            der.extend_from_slice(&[0xa0, 0x80]);
            der
        };
        let enveloped = [
            0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x03,
        ];
        for length in [&[0x80][..], &[0x7f], &[0x81, 0xff], &[0x82, 0x12, 0x34]] {
            assert!(is_auth_enveloped(&content_info(
                length,
                &AUTH_ENVELOPED_DATA
            )));
            assert!(!is_auth_enveloped(&content_info(length, &enveloped)));
        }
        assert!(!is_auth_enveloped(&content_info(
            &[0x85, 0, 0, 0, 0, 1],
            &AUTH_ENVELOPED_DATA
        )));
        assert!(!is_auth_enveloped(b""));
        assert!(!is_auth_enveloped(&[0x30]));
        // Base64 or anything else is not DER of that type.
        assert!(!is_auth_enveloped(b"MIAGCyqGSIb3DQEJEAEXoIA"));
    }

    #[test]
    fn maps_hash_algorithms_to_smime_micalg_names() {
        assert_eq!(smime_micalg(8), Some("sha-256"));
        assert_eq!(smime_micalg(10), Some("sha-512"));
        assert_eq!(smime_micalg(1), None);
    }

    #[test]
    fn only_a_good_audit_summary_counts_as_a_revocation_check() {
        let line =
            |result: &str| format!("*     CRL/OCSP check of certificates:         {result}\n");
        assert!(revocation_checked(&line("Good")));
        assert!(!revocation_checked(""));
        assert!(!revocation_checked(&line("n/a")));
        assert!(!revocation_checked(&line("Not enabled")));
        assert!(!revocation_checked(&line("Bad")));
        // A certificate name cannot vouch for a check gpgsm did not make.
        let injected = format!("{}{}", line("n/a"), line("Good"));
        assert!(!revocation_checked(&injected));
    }

    #[test]
    fn only_a_good_signature_with_a_valid_chain_carries_the_revocation_check() {
        let unavailable = RevocationCheck::Unavailable("dirmngr did not start".to_owned());
        assert_eq!(
            verdict_revocation(&unavailable, true, SignatureStatus::Good),
            unavailable
        );
        for (chain_valid, status) in [
            (true, SignatureStatus::Bad),
            (true, SignatureStatus::RevokedKey),
            (false, SignatureStatus::Good),
        ] {
            assert_eq!(
                verdict_revocation(&unavailable, chain_valid, status),
                RevocationCheck::Off
            );
            assert_eq!(
                verdict_revocation(&RevocationCheck::Checked, chain_valid, status),
                RevocationCheck::Off
            );
        }
    }

    #[test]
    fn revocation_checks_are_off_by_default() {
        let backend = GpgsmBackend::new(ProcessRunner::new("gpgsm".into(), None, DEFAULT_TIMEOUT));
        assert_eq!(backend.revocation_checks(), RevocationChecks::Offline);
        let online = backend.with_revocation_checks(RevocationChecks::Online);
        assert_eq!(online.revocation_checks(), RevocationChecks::Online);
    }
}
