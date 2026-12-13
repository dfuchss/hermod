//! The well-known lookup (RFC 6764, 5): `GET /.well-known/carddav` or `/.well-known/caldav`
//! and the redirects it answers with. `libdav` follows them without looking at where they go
//! (and sends the login along); here every hop is checked before a request is made.

use crate::client::{Transport, checked_url};
use hermod_core::collections::BackendError;
use http::Uri;
use http::uri::{Authority, PathAndQuery, Scheme};

/// The most redirects followed.
pub(crate) const MAX_REDIRECTS: usize = 5;

/// The URL a redirect's `Location` names, relative to the URL `from` that answered with it.
pub(crate) fn resolve(from: &Uri, location: &[u8]) -> Result<Uri, BackendError> {
    let invalid = || BackendError::Server("the server redirected to an invalid URL".to_owned());
    let target = Uri::try_from(location).map_err(|_| invalid())?;
    let mut parts = target.into_parts();
    if parts.authority.is_none() {
        parts.scheme = from.scheme().cloned();
        parts.authority = from.authority().cloned();
    } else if parts.scheme.is_none() {
        parts.scheme = from.scheme().cloned();
    }
    Uri::from_parts(parts).map_err(|_| invalid())
}

/// Where the redirect to `target` may be followed, for an account at `base`; nothing is sent
/// to a URL this refuses.
///
/// A redirect from `https` to plain `http` on the same host (a reverse proxy that does not
/// know it is behind TLS) is upgraded: the same host and port as `base`, the redirect's path,
/// over `https`. Plain `http` to another host is refused, as is plain `http` from an `https`
/// account to any other computer; an account at a loopback `http` URL (tests) may be
/// redirected to loopback `http`.
pub(crate) fn vet(base: &Uri, target: &Uri) -> Result<Uri, BackendError> {
    if target.scheme_str() != Some("http") || base.scheme_str() == Some("http") {
        return checked_url(&target.to_string(), Transport::PlainLoopback);
    }
    let same_host = matches!(
        (base.host(), target.host()),
        (Some(ours), Some(theirs)) if ours.eq_ignore_ascii_case(theirs)
    );
    if !same_host {
        return Err(BackendError::Configuration(format!(
            "the server redirected to {target}, which is not https on the same server; \
             contacts and calendars are only synced over TLS"
        )));
    }
    upgraded(base, target)
}

/// `target` over `https` at the host and port of `base`.
fn upgraded(base: &Uri, target: &Uri) -> Result<Uri, BackendError> {
    let invalid = || BackendError::Configuration(format!("{target} is not a usable URL"));
    let host = base.host().ok_or_else(invalid)?;
    let authority: Authority = match base.port_u16() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
    .parse()
    .map_err(|_| invalid())?;
    let path = target
        .path_and_query()
        .cloned()
        .unwrap_or_else(|| PathAndQuery::from_static("/"));
    Uri::builder()
        .scheme(Scheme::HTTPS)
        .authority(authority)
        .path_and_query(path)
        .build()
        .map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri(text: &str) -> Uri {
        text.parse().expect("uri")
    }

    #[test]
    fn a_redirect_to_http_on_the_same_host_is_upgraded() {
        let base = uri("https://cloud.example.org");
        let target = uri("http://cloud.example.org/remote.php/dav/");
        assert_eq!(
            vet(&base, &target).expect("upgraded"),
            uri("https://cloud.example.org/remote.php/dav/")
        );
    }

    #[test]
    fn the_upgrade_keeps_the_port_of_the_base_and_the_path_with_its_query() {
        let base = uri("https://Cloud.Example.org:8443/x");
        let target = uri("http://cloud.example.org:80/dav/?a=b");
        assert_eq!(
            vet(&base, &target).expect("upgraded"),
            uri("https://Cloud.Example.org:8443/dav/?a=b")
        );
    }

    #[test]
    fn a_redirect_to_http_on_another_host_is_refused() {
        let base = uri("https://cloud.example.org");
        for target in [
            "http://evil.example.net/remote.php/dav/",
            "http://cloud.example.org.evil.net/",
            "http://127.0.0.1/remote.php/dav/",
            "http://localhost:8080/",
        ] {
            let error = vet(&base, &uri(target)).expect_err(target);
            assert!(matches!(error, BackendError::Configuration(_)), "{error:?}");
        }
    }

    #[test]
    fn a_redirect_to_https_is_followed_as_it_is() {
        let base = uri("https://cloud.example.org");
        let target = uri("https://dav.example.org/dav/");
        assert_eq!(vet(&base, &target).expect("https"), target);
    }

    #[test]
    fn loopback_http_stays_as_it_was() {
        let base = uri("http://127.0.0.1:8080/");
        let target = uri("http://127.0.0.1:8080/remote.php/dav/");
        assert_eq!(vet(&base, &target).expect("loopback"), target);
        assert!(vet(&base, &uri("http://cloud.example.org/dav/")).is_err());
    }

    #[test]
    fn a_relative_location_is_taken_from_the_url_that_redirected() {
        let from = uri("https://cloud.example.org:8443/.well-known/caldav");
        assert_eq!(
            resolve(&from, b"/remote.php/dav/").expect("resolved"),
            uri("https://cloud.example.org:8443/remote.php/dav/")
        );
        assert_eq!(
            resolve(&from, b"http://cloud.example.org/remote.php/dav/").expect("resolved"),
            uri("http://cloud.example.org/remote.php/dav/")
        );
    }
}
