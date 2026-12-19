//! Test only (feature `test-roots`): extra root certificates that the TLS clients of the IMAP,
//! POP3 and SMTP crates trust besides the operating system's, for real servers in containers
//! with a certificate from a throwaway test CA (`hermod-testkit`).
//!
//! The certificate check itself stays on: the server's certificate must still chain to a
//! trusted root and name the host. Roots are only added by code in the same process, never
//! from the environment or a file, and builds without the feature have none of this.
//!
//! Cargo unifies features over every package of one build, so `cargo build --workspace
//! --all-features` (or anything selecting `hermod-testkit/it`) compiles this into the app and
//! the CLI of that build too. Hence the guards: a release build with the feature does not
//! compile (see `lib.rs`), `scripts/check.sh` asserts that neither `hermod` nor `hermod-cli`
//! pulls it in on its own, and only `hermod-testkit` calls [`trust`]; with no roots added,
//! [`client_config`] is exactly the platform verifier's.

use rustls_platform_verifier::Verifier;
use std::sync::{Arc, Mutex, PoisonError};
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::{ClientConfig, Error};

static ROOTS: Mutex<Vec<CertificateDer<'static>>> = Mutex::new(Vec::new());

/// Trusts `der` (a DER-encoded CA certificate) for every TLS connection made from now on.
pub fn trust(der: Vec<u8>) {
    let mut roots = ROOTS.lock().unwrap_or_else(PoisonError::into_inner);
    let root = CertificateDer::from(der);
    if !roots.contains(&root) {
        roots.push(root);
    }
}

/// The roots added with [`trust`].
pub fn roots() -> Vec<CertificateDer<'static>> {
    ROOTS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The client configuration of `ClientConfig::with_platform_verifier()`, plus [`roots`]: aws-lc-rs,
/// the only crypto provider in the tree, and rustls' default protocol versions.
pub fn client_config() -> Result<ClientConfig, Error> {
    let builder = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?;
    let verifier = Verifier::new_with_extra_roots(roots(), builder.crypto_provider().clone())?;
    Ok(builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}
