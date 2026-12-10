//! Test only (feature `test-roots`): extra root certificates that the TLS clients of the IMAP,
//! POP3 and SMTP crates trust besides the operating system's, for real servers in containers
//! with a certificate from a throwaway test CA (`hermod-testkit`).
//!
//! The certificate check itself stays on: the server's certificate must still chain to a
//! trusted root and name the host. Roots are only added by code in the same process, never
//! from the environment or a file, and builds without the feature have none of this.

use rustls_platform_verifier::Verifier;
use std::sync::{Arc, Mutex, PoisonError};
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

/// The client configuration of `ClientConfig::with_platform_verifier()`, plus [`roots`].
pub fn client_config() -> Result<ClientConfig, Error> {
    let builder = ClientConfig::builder();
    let verifier = Verifier::new_with_extra_roots(roots(), builder.crypto_provider().clone())?;
    Ok(builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}
