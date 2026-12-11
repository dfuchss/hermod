//! A throwaway certificate authority and a server certificate for `localhost` signed by it.
//! The servers in the containers present the certificate; Hermod's TLS clients trust the CA
//! through the test-only `hermod_core::test_roots`, so the certificate check stays on.

use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
#[cfg(feature = "it")]
use std::sync::LazyLock;

/// The host name the tests connect to; the certificate names it (and the loopback addresses).
pub const HOST: &str = "localhost";

/// The PEM files a server needs.
pub struct ServerCertificate {
    /// The server certificate followed by the CA certificate.
    pub chain_pem: String,
    pub key_pem: String,
}

/// The CA certificate (DER), the server certificate it signed, and the CA to sign more.
type TestCa = (Vec<u8>, ServerCertificate, Issuer<'static, KeyPair>);

#[cfg(feature = "it")]
static CA: LazyLock<TestCa> = LazyLock::new(generate);

/// Trusts the test CA in this process; returns the server certificate it signed.
#[cfg(feature = "it")]
pub fn server_certificate() -> &'static ServerCertificate {
    hermod_core::test_roots::trust(CA.0.clone());
    &CA.1
}

/// A certificate for `names` from the test CA (trusted in this process), as DER: the chain
/// (server certificate, then the CA's) and the PKCS #8 key. For test servers other than the
/// containers', e.g. an autoconfig server for mail server discovery.
#[cfg(feature = "it")]
pub fn certificate_for(names: &[&str]) -> (Vec<Vec<u8>>, Vec<u8>) {
    hermod_core::test_roots::trust(CA.0.clone());
    let key = KeyPair::generate().expect("server key");
    let params = server_params(names.iter().map(|name| (*name).to_owned()).collect());
    let certificate = params.signed_by(&key, &CA.2).expect("server certificate");
    (
        vec![certificate.der().to_vec(), CA.0.clone()],
        key.serialize_der(),
    )
}

/// A server certificate from a new throwaway CA that nobody trusts: for the local test
/// servers of `scripts/dev-servers.sh`, which Hermod reaches without TLS; their TLS ports show
/// that Hermod refuses an unknown issuer.
#[cfg(feature = "dev")]
pub fn untrusted_server_certificate() -> ServerCertificate {
    generate().1
}

/// Valid from yesterday for 30 days: Apple's verifier refuses server certificates valid for
/// longer than 825 days, and clocks of the containers may lag a little.
fn validity(params: &mut CertificateParams) {
    let today = jiff::tz::TimeZone::UTC
        .to_datetime(jiff::Timestamp::now())
        .date();
    let from = today.yesterday().expect("a date before today");
    let until = today
        .checked_add(jiff::Span::new().days(30))
        .expect("a date in 30 days");
    params.not_before = rcgen::date_time_ymd(
        i32::from(from.year()),
        u8::try_from(from.month()).expect("month"),
        u8::try_from(from.day()).expect("day"),
    );
    params.not_after = rcgen::date_time_ymd(
        i32::from(until.year()),
        u8::try_from(until.month()).expect("month"),
        u8::try_from(until.day()).expect("day"),
    );
}

fn generate() -> TestCa {
    let ca_key = KeyPair::generate().expect("CA key");
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("CA parameters");
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Hermod testkit CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    validity(&mut ca_params);
    let ca_certificate = ca_params.self_signed(&ca_key).expect("CA certificate");
    let issuer = Issuer::new(ca_params, ca_key);

    let server_key = KeyPair::generate().expect("server key");
    let names = vec![HOST.to_owned(), "127.0.0.1".to_owned(), "::1".to_owned()];
    let server_certificate = server_params(names)
        .signed_by(&server_key, &issuer)
        .expect("server certificate");
    (
        ca_certificate.der().to_vec(),
        ServerCertificate {
            chain_pem: format!("{}{}", server_certificate.pem(), ca_certificate.pem()),
            key_pem: server_key.serialize_pem(),
        },
        issuer,
    )
}

/// The parameters of a server certificate for `names`.
fn server_params(names: Vec<String>) -> CertificateParams {
    let common_name = names.first().cloned().unwrap_or_default();
    let mut params = CertificateParams::new(names).expect("server parameters");
    params
        .distinguished_name
        .push(DnType::CommonName, common_name);
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    validity(&mut params);
    params
}
