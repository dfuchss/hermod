//! `libdav`'s errors as the backend-neutral [`BackendError`].

use crate::client::MAX_RESPONSE_BYTES;
use hermod_core::collections::BackendError;
use http::StatusCode;
use http_body_util::LengthLimitError;
use libdav::dav::{FindCurrentUserPrincipalError, RequestError, WebDavError};
use std::error::Error;
use tokio_rustls::rustls;

pub(crate) fn from_webdav<E: Error + 'static>(error: WebDavError<E>) -> BackendError {
    match error {
        WebDavError::Request(request) => from_request(request),
        WebDavError::BadStatusCode(status) => from_status(status),
        WebDavError::PreconditionFailed(precondition) => BackendError::Server(format!(
            "the server refused the change ({})",
            precondition.name().name()
        )),
        WebDavError::Xml(error) => BackendError::Server(format!("unreadable answer: {error}")),
        WebDavError::InvalidResponse(error) => {
            BackendError::Server(format!("unexpected answer: {error}"))
        }
        WebDavError::InvalidInput(error) => {
            BackendError::Configuration(format!("invalid URL: {error}"))
        }
    }
}

pub(crate) fn from_principal<E: Error + 'static>(
    error: FindCurrentUserPrincipalError<E>,
) -> BackendError {
    match error {
        FindCurrentUserPrincipalError::RequestError(error) => from_webdav(error),
        FindCurrentUserPrincipalError::InvalidInput(error) => {
            BackendError::Configuration(format!("invalid URL: {error}"))
        }
    }
}

pub(crate) fn from_request<E: Error + 'static>(error: RequestError<E>) -> BackendError {
    match error {
        RequestError::Client(error) => from_client(&error),
        // Not transient: the same answer would come again.
        RequestError::Http(error) if error.is::<LengthLimitError>() => {
            BackendError::Server(format!(
                "the server's answer is larger than {} MiB",
                MAX_RESPONSE_BYTES / (1024 * 1024)
            ))
        }
        RequestError::Http(error) => BackendError::Unavailable(error.to_string()),
    }
}

/// A failed connection: a TLS failure (e.g. an untrusted certificate) is no network trouble
/// that goes away by itself.
fn from_client(error: &(dyn Error + 'static)) -> BackendError {
    let mut reasons = Vec::new();
    let mut current = Some(error);
    while let Some(cause) = current {
        if let Some(tls) = tls_error(cause) {
            return BackendError::Tls(tls.to_string());
        }
        reasons.push(cause.to_string());
        current = cause.source();
    }
    BackendError::Unavailable(reasons.join(": "))
}

fn tls_error<'error>(error: &'error (dyn Error + 'static)) -> Option<&'error rustls::Error> {
    error.downcast_ref::<rustls::Error>().or_else(|| {
        error
            .downcast_ref::<std::io::Error>()?
            .get_ref()?
            .downcast_ref::<rustls::Error>()
    })
}

/// The answer to a change (PUT, DELETE) as an error: what the server cannot do (501) or has no
/// space for (507) is a refusal, as the same change would fail again; the rest is
/// [`from_status`].
pub(crate) fn from_change_status(status: StatusCode) -> BackendError {
    match status {
        StatusCode::NOT_IMPLEMENTED => {
            BackendError::Server(format!("this change is not supported ({status})"))
        }
        StatusCode::INSUFFICIENT_STORAGE => {
            BackendError::Server(format!("no space left for this change ({status})"))
        }
        _ => from_status(status),
    }
}

/// A 5xx is about this one request, except those that say the server (503) or the network
/// (511) as a whole does not serve now.
pub(crate) fn from_status(status: StatusCode) -> BackendError {
    match status.as_u16() {
        401 => BackendError::Unauthorized,
        404 | 410 => BackendError::NotFound,
        412 => BackendError::Conflict,
        408 | 429 | 503 | 511 => BackendError::Unavailable(format!("the server answered {status}")),
        500..=599 => BackendError::Failed(format!("the server answered {status}")),
        _ => BackendError::Server(format!("the server answered {status}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_what_the_engine_acts_on() {
        assert_eq!(
            from_status(StatusCode::UNAUTHORIZED),
            BackendError::Unauthorized
        );
        assert_eq!(
            from_status(StatusCode::PRECONDITION_FAILED),
            BackendError::Conflict
        );
        assert_eq!(from_status(StatusCode::NOT_FOUND), BackendError::NotFound);
        assert!(from_status(StatusCode::SERVICE_UNAVAILABLE).is_transient());
        assert!(!from_status(StatusCode::FORBIDDEN).is_transient());
    }

    #[test]
    fn a_failure_of_one_request_is_told_from_a_server_that_is_down() {
        for down in [408, 429, 503, 511] {
            let status = StatusCode::from_u16(down).unwrap();
            for error in [from_status(status), from_change_status(status)] {
                assert!(matches!(error, BackendError::Unavailable(_)), "{error:?}");
            }
        }
        for failed in [500, 502, 504] {
            let status = StatusCode::from_u16(failed).unwrap();
            for error in [from_status(status), from_change_status(status)] {
                assert!(matches!(error, BackendError::Failed(_)), "{error:?}");
                assert!(error.is_transient());
            }
        }
    }

    #[test]
    fn no_space_and_no_support_refuse_a_change_but_no_read() {
        for refused in [
            StatusCode::NOT_IMPLEMENTED,
            StatusCode::INSUFFICIENT_STORAGE,
        ] {
            let error = from_change_status(refused);
            assert!(matches!(error, BackendError::Server(_)), "{error:?}");
            assert!(from_status(refused).is_transient());
        }
    }

    #[tokio::test]
    async fn an_answer_too_large_is_no_passing_trouble() {
        use http_body_util::{BodyExt, Full, Limited};
        use hyper::body::Bytes;
        let too_large = Limited::new(Full::new(Bytes::from_static(b"0123456789")), 4)
            .collect()
            .await
            .unwrap_err();
        let error: RequestError<std::io::Error> = RequestError::Http(too_large);
        let mapped = from_request(error);
        assert!(matches!(mapped, BackendError::Server(_)), "{mapped:?}");
    }

    #[test]
    fn tls_failures_inside_io_errors_are_found() {
        let io = std::io::Error::other(rustls::Error::General("bad certificate".to_owned()));
        assert!(matches!(from_client(&io), BackendError::Tls(_)));
        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert!(from_client(&reset).is_transient());
    }
}
