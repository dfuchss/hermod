//! The well-known lookup (RFC 6764, 5): `GET /.well-known/carddav` or `/.well-known/caldav`
//! and the redirects it answers with. `libdav` follows them without looking at where they go
//! (and sends the login along); here every hop is checked before a request is made.

use crate::client::{Transport, checked_url, has_scheme};
use hermod_core::collections::BackendError;
use http::uri::{Authority, PathAndQuery, Scheme};
use http::{HeaderValue, Uri};

/// The most redirects followed (the lookup sends at most one request more).
pub(crate) const MAX_REDIRECTS: usize = 5;

/// Whether the login may go to `to` after a redirect from the entered host `from`.
pub(crate) type Trust = fn(from: &str, to: &str) -> bool;

/// A host name without the trailing dot of a fully qualified one.
fn bare(host: &str) -> &str {
    host.trim_end_matches('.')
}

/// Whether both URLs name the same host (case and a trailing dot do not matter).
pub(crate) fn same_host(first: &Uri, second: &Uri) -> bool {
    matches!(
        (first.host(), second.host()),
        (Some(ours), Some(theirs)) if bare(ours).eq_ignore_ascii_case(bare(theirs))
    )
}

/// The port `uri` is reached on: the one it names, else its scheme's.
fn port_of(uri: &Uri) -> Option<u16> {
    uri.port_u16().or(match uri.scheme_str() {
        Some("https") => Some(443),
        Some("http") => Some(80),
        _ => None,
    })
}

/// Whether both URLs name the same server: the same host (see [`same_host`]) on the same port.
pub(crate) fn same_server(first: &Uri, second: &Uri) -> bool {
    same_host(first, second) && port_of(first) == port_of(second)
}

/// The URL the redirect answer to `current` leads to, if it may be followed for an account
/// at `base`; nothing is sent to a URL this refuses.
pub(crate) fn next(
    base: &Uri,
    current: &Uri,
    location: Option<&HeaderValue>,
    trust: Trust,
) -> Result<Uri, BackendError> {
    let location =
        location.ok_or_else(|| BackendError::Server("a redirect without a location".to_owned()))?;
    vet(base, &resolve(current, location.as_bytes())?, trust)
}

/// The URL a redirect's `Location` names: absolute, protocol-relative (`//host/path`), an
/// absolute path, or a path relative to that of the URL `from` that answered with it.
pub(crate) fn resolve(from: &Uri, location: &[u8]) -> Result<Uri, BackendError> {
    let invalid = || BackendError::Server("the server redirected to an invalid URL".to_owned());
    let text = std::str::from_utf8(location).map_err(|_| invalid())?.trim();
    let scheme = from.scheme_str().unwrap_or("https");
    let absolute = if has_scheme(text) {
        text.to_owned()
    } else if let Some(rest) = text.strip_prefix("//") {
        format!("{scheme}://{rest}")
    } else {
        let authority = from.authority().ok_or_else(invalid)?;
        let path = if text.starts_with('/') {
            text.to_owned()
        } else {
            join(from.path(), text)
        };
        format!("{scheme}://{authority}{path}")
    };
    absolute.parse().map_err(|_| invalid())
}

/// `relative` (a path with an optional query, no fragment) resolved against the path
/// `current` of the URL it came with (RFC 3986, 5.2, without the query-only forms).
fn join(current: &str, relative: &str) -> String {
    let relative = relative.split('#').next().unwrap_or_default();
    let (path, query) = relative
        .find('?')
        .map_or((relative, ""), |at| relative.split_at(at));
    if path.is_empty() {
        return format!("{current}{query}");
    }
    let directory = current.rfind('/').map_or("", |at| &current[..at]);
    let mut segments: Vec<&str> = directory
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    for segment in path.split('/') {
        match segment {
            "." | "" => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let directory_like = path.ends_with('/') || path.ends_with("/.") || path.ends_with("..");
    let trailing = if directory_like && !segments.is_empty() {
        "/"
    } else {
        ""
    };
    format!("/{}{trailing}{query}", segments.join("/"))
}

/// Where the redirect to `target` may be followed, for an account at `base`; nothing is sent
/// to a URL this refuses.
///
/// Another host is for the user to say: by entering its address, or, for a host `trust`
/// accepts (the same registrable domain), silently; otherwise the redirect is reported as
/// [`BackendError::Redirected`]. A redirect from `https` to plain `http` on the same host (a
/// reverse proxy that does not know it is behind TLS) is upgraded: the same host and port as
/// `base`, the redirect's path, over `https`. An account at a loopback `http` URL (tests)
/// may be redirected to loopback `http`.
pub(crate) fn vet(base: &Uri, target: &Uri, trust: Trust) -> Result<Uri, BackendError> {
    // `https://dav.other.example@evil.example/`: shown as one host, goes to another.
    if target
        .authority()
        .is_some_and(|authority| authority.as_str().contains('@'))
    {
        return Err(BackendError::Server(
            "the server redirected to a URL with a user name in it".to_owned(),
        ));
    }
    let same = same_host(base, target);
    if same && target.scheme_str() == Some("http") && base.scheme_str() == Some("https") {
        return upgraded(base, target);
    }
    if same_server(base, target) {
        return checked_url(&target.to_string(), Transport::PlainLoopback);
    }
    let from = bare(base.host().unwrap_or_default());
    let to = bare(target.host().unwrap_or_default());
    if target.scheme_str() != Some("https") {
        return Err(BackendError::Configuration(format!(
            "the server redirected to {target}, which is not https; contacts and calendars \
             are only synced over TLS"
        )));
    }
    // Another port is another service: for the user to confirm, whatever `trust` says of the
    // host, the same host or a sibling.
    if !same && port_of(base) == port_of(target) && trust(from, to) {
        return Ok(target.clone());
    }
    Err(BackendError::Redirected {
        from: from.to_owned(),
        to: target.to_string(),
    })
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

    fn distrust(_: &str, _: &str) -> bool {
        false
    }

    fn vet_all(base: &Uri, target: &Uri) -> Result<Uri, BackendError> {
        vet(base, target, distrust)
    }

    #[test]
    fn a_redirect_to_http_on_the_same_host_is_upgraded() {
        let base = uri("https://cloud.example.org");
        let target = uri("http://cloud.example.org/remote.php/dav/");
        assert_eq!(
            vet_all(&base, &target).expect("upgraded"),
            uri("https://cloud.example.org/remote.php/dav/")
        );
    }

    #[test]
    fn the_upgrade_keeps_the_port_of_the_base_and_the_path_with_its_query() {
        let base = uri("https://Cloud.Example.org:8443/x");
        let target = uri("http://cloud.example.org.:80/dav/?a=b");
        assert_eq!(
            vet_all(&base, &target).expect("upgraded"),
            uri("https://Cloud.Example.org:8443/dav/?a=b")
        );
    }

    #[test]
    fn a_redirect_to_another_https_host_is_reported_with_its_url() {
        let base = uri("https://cloud.example.org");
        let target = uri("https://dav.other.example/dav/");
        assert_eq!(
            vet_all(&base, &target),
            Err(BackendError::Redirected {
                from: "cloud.example.org".to_owned(),
                to: "https://dav.other.example/dav/".to_owned(),
            })
        );
    }

    #[test]
    fn a_trusted_host_is_followed_without_asking() {
        let base = uri("https://icloud.com");
        let target = uri("https://p12-caldav.icloud.com/");
        let trusted = vet(&base, &target, |_, to| to.ends_with(".icloud.com"));
        assert_eq!(trusted.expect("trusted"), target);
        // Plain http is never followed to another host, trusted or not.
        let plain = uri("http://p12-caldav.icloud.com/");
        assert!(matches!(
            vet(&base, &plain, |_, _| true),
            Err(BackendError::Configuration(_))
        ));
    }

    #[test]
    fn a_redirect_to_plain_http_on_another_host_is_refused() {
        let base = uri("https://cloud.example.org");
        for target in [
            "http://evil.example.net/remote.php/dav/",
            "http://cloud.example.org.evil.net/",
            "http://127.0.0.1/remote.php/dav/",
            "http://localhost:8080/",
        ] {
            let error = vet_all(&base, &uri(target)).expect_err(target);
            assert!(matches!(error, BackendError::Configuration(_)), "{error:?}");
        }
    }

    #[test]
    fn a_redirect_to_https_on_the_same_host_is_followed_as_it_is() {
        let base = uri("https://cloud.example.org");
        let dotted = uri("https://cloud.example.org./dav/");
        assert_eq!(vet_all(&base, &dotted).expect("dotted"), dotted);
    }

    #[test]
    fn another_port_of_the_same_host_is_for_the_user_to_confirm_even_if_trusted() {
        let base = uri("https://cloud.example.org");
        let target = uri("https://cloud.example.org:8443/dav/");
        let reported = BackendError::Redirected {
            from: "cloud.example.org".to_owned(),
            to: "https://cloud.example.org:8443/dav/".to_owned(),
        };
        assert_eq!(vet_all(&base, &target), Err(reported.clone()));
        assert_eq!(vet(&base, &target, |_, _| true), Err(reported));
        // The default port written out is the same server.
        let explicit = uri("https://cloud.example.org:443/dav/");
        assert_eq!(vet_all(&base, &explicit).expect("same"), explicit);
        // A trusted sibling host on another port is no silent follow either.
        let sibling = uri("https://files.example.org:8443/dav/");
        assert_eq!(
            vet(&base, &sibling, |_, _| true),
            Err(BackendError::Redirected {
                from: "cloud.example.org".to_owned(),
                to: "https://files.example.org:8443/dav/".to_owned(),
            })
        );
        let same_port = uri("https://files.example.org/dav/");
        assert_eq!(
            vet(&base, &same_port, |_, _| true).expect("trusted"),
            same_port
        );
        assert!(same_server(&uri("https://h"), &uri("https://h:443/x")));
        assert!(!same_server(&uri("https://h"), &uri("https://h:8443/x")));
    }

    #[test]
    fn loopback_http_stays_as_it_was() {
        let base = uri("http://127.0.0.1:8080/");
        let target = uri("http://127.0.0.1:8080/remote.php/dav/");
        assert_eq!(vet_all(&base, &target).expect("loopback"), target);
        assert!(vet_all(&base, &uri("http://cloud.example.org/dav/")).is_err());
    }

    #[test]
    fn a_redirect_with_user_info_is_refused() {
        let base = uri("https://cloud.example.org");
        for target in [
            "https://dav.other.example@evil.example/dav/",
            "https://cloud.example.org@evil.example/",
            "https://ada:secret@cloud.example.org/dav/",
        ] {
            let error = vet(&base, &uri(target), |_, _| true).expect_err(target);
            assert!(matches!(error, BackendError::Server(_)), "{error:?}");
        }
    }

    #[test]
    fn a_relative_location_is_taken_from_the_url_that_redirected() {
        let from = uri("https://cloud.example.org:8443/a/b/caldav");
        let resolved = |location: &str| resolve(&from, location.as_bytes()).expect(location);
        assert_eq!(
            resolved("/remote.php/dav/"),
            uri("https://cloud.example.org:8443/remote.php/dav/")
        );
        assert_eq!(
            resolved("http://cloud.example.org/remote.php/dav/"),
            uri("http://cloud.example.org/remote.php/dav/")
        );
        assert_eq!(
            resolved("dav/"),
            uri("https://cloud.example.org:8443/a/b/dav/")
        );
        assert_eq!(resolved("../x"), uri("https://cloud.example.org:8443/a/x"));
        assert_eq!(
            resolved("../../../x?y=1"),
            uri("https://cloud.example.org:8443/x?y=1")
        );
        assert_eq!(resolved("./c"), uri("https://cloud.example.org:8443/a/b/c"));
        assert_eq!(
            resolved("?r=1"),
            uri("https://cloud.example.org:8443/a/b/caldav?r=1")
        );
    }

    #[test]
    fn a_protocol_relative_location_names_another_host() {
        let base = uri("https://cloud.example.org");
        let from = uri("https://cloud.example.org/.well-known/caldav");
        let target = resolve(&from, b"//other.example/x").expect("resolved");
        assert_eq!(target, uri("https://other.example/x"));
        assert!(matches!(
            vet_all(&base, &target),
            Err(BackendError::Redirected { .. })
        ));
        // The same host is the same host, however it is written.
        let same = resolve(&from, b"//cloud.example.org./x").expect("resolved");
        assert_eq!(vet_all(&base, &same).expect("same host"), same);
    }
}
