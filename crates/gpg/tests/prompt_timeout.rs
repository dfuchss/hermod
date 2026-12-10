//! The run timeout must not cut off a passphrase prompt: with a stand-in gpg that takes longer
//! than the runner's timeout (as pinentry does while the user types), a call that may prompt
//! still completes, and one that may not is stopped.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use hermod_gpg::{CryptoBackend, GpgBackend, GpgError, PassphrasePrompt, ProcessRunner};

#[tokio::test]
async fn a_slow_passphrase_prompt_is_not_timed_out() {
    let directory = tempfile::tempdir().expect("temp dir");
    let slow_gpg = directory.path().join("gpg");
    std::fs::write(&slow_gpg, "#!/bin/sh\nsleep 1\nexit 2\n").expect("script");
    std::fs::set_permissions(&slow_gpg, std::fs::Permissions::from_mode(0o700))
        .expect("executable");
    let runner = ProcessRunner::new(slow_gpg, None, Duration::from_millis(200));
    let backend = GpgBackend::new(runner);

    let background = backend.decrypt(b"data", PassphrasePrompt::Never).await;
    assert!(
        matches!(background, Err(GpgError::TimedOut)),
        "{background:?}"
    );
    let prompting = backend.decrypt(b"data", PassphrasePrompt::Allow).await;
    assert!(prompting.is_err());
    assert!(
        !matches!(prompting, Err(GpgError::TimedOut)),
        "{prompting:?}"
    );
}
