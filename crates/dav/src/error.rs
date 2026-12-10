//! `libdav`'s errors as the backend-neutral [`ContactsError`].

use hermod_core::contacts::ContactsError;
use http::StatusCode;
use libdav::dav::{
    FindCurrentUserPrincipalError, RequestError, ResolveContextPathError, WebDavError,
};
use std::error::Error;
use tokio_rustls::rustls;

pub(crate) fn from_webdav<E: Error + 'static>(error: WebDavError<E>) -> ContactsError {
    match error {
        WebDavError::Request(request) => from_request(request),
        WebDavError::BadStatusCode(status) => from_status(status),
        WebDavError::PreconditionFailed(precondition) => ContactsError::Server(format!(
            "the server refused the change ({})",
            precondition.name().name()
        )),
        WebDavError::Xml(error) => ContactsError::Server(format!("unreadable answer: {error}")),
        WebDavError::InvalidResponse(error) => {
            ContactsError::Server(format!("unexpected answer: {error}"))
        }
        WebDavError::InvalidInput(error) => {
            ContactsError::Configuration(format!("invalid URL: {error}"))
        }
    }
}

pub(crate) fn from_principal<E: Error + 'static>(
    error: FindCurrentUserPrincipalError<E>,
) -> ContactsError {
    match error {
        FindCurrentUserPrincipalError::RequestError(error) => from_webdav(error),
        FindCurrentUserPrincipalError::InvalidInput(error) => {
            ContactsError::Configuration(format!("invalid URL: {error}"))
        }
    }
}

pub(crate) fn from_context_path<E: Error + 'static>(
    error: ResolveContextPathError<E>,
) -> ContactsError {
    match error {
        ResolveContextPathError::Request(request) => from_request(request),
        ResolveContextPathError::BadStatusCode(status) => from_status(status),
        other => ContactsError::Server(format!("service discovery failed: {other}")),
    }
}

fn from_request<E: Error + 'static>(error: RequestError<E>) -> ContactsError {
    match error {
        RequestError::Client(error) => from_client(&error),
        RequestError::Http(error) => ContactsError::Unavailable(error.to_string()),
    }
}

/// A failed connection: a TLS failure (e.g. an untrusted certificate) is no network trouble
/// that goes away by itself.
fn from_client(error: &(dyn Error + 'static)) -> ContactsError {
    let mut reasons = Vec::new();
    let mut current = Some(error);
    while let Some(cause) = current {
        if let Some(tls) = tls_error(cause) {
            return ContactsError::Tls(tls.to_string());
        }
        reasons.push(cause.to_string());
        current = cause.source();
    }
    ContactsError::Unavailable(reasons.join(": "))
}

fn tls_error<'error>(error: &'error (dyn Error + 'static)) -> Option<&'error rustls::Error> {
    error.downcast_ref::<rustls::Error>().or_else(|| {
        error
            .downcast_ref::<std::io::Error>()?
            .get_ref()?
            .downcast_ref::<rustls::Error>()
    })
}

pub(crate) fn from_status(status: StatusCode) -> ContactsError {
    match status.as_u16() {
        401 => ContactsError::Unauthorized,
        404 | 410 => ContactsError::NotFound,
        412 => ContactsError::Conflict,
        408 | 429 | 500..=599 => {
            ContactsError::Unavailable(format!("the server answered {status}"))
        }
        _ => ContactsError::Server(format!("the server answered {status}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_what_the_engine_acts_on() {
        assert_eq!(
            from_status(StatusCode::UNAUTHORIZED),
            ContactsError::Unauthorized
        );
        assert_eq!(
            from_status(StatusCode::PRECONDITION_FAILED),
            ContactsError::Conflict
        );
        assert_eq!(from_status(StatusCode::NOT_FOUND), ContactsError::NotFound);
        assert!(from_status(StatusCode::SERVICE_UNAVAILABLE).is_transient());
        assert!(!from_status(StatusCode::FORBIDDEN).is_transient());
    }

    #[test]
    fn tls_failures_inside_io_errors_are_found() {
        let io = std::io::Error::other(rustls::Error::General("bad certificate".to_owned()));
        assert!(matches!(from_client(&io), ContactsError::Tls(_)));
        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert!(from_client(&reset).is_transient());
    }
}
