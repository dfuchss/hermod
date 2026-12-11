//! Address books of a [`CardDavBackend`].

use crate::backend::{CardDavBackend, DavBackend, Kind, display_name, is_read_only, timed};
use crate::error::from_webdav;
use hermod_core::collections::{BackendError, RemoteItem};
use hermod_core::contacts::{ContactsBackend, RemoteAddressBook};
use http::header::{ACCEPT, ETAG};
use http::{Method, Request, StatusCode, Uri};
use libdav::carddav::FindAddressBooks;
use libdav::dav::{WebDavError, make_relative_url};
use libdav::requests::{DavRequest, ParseResponseError};

impl ContactsBackend for CardDavBackend {
    async fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, BackendError> {
        let mut books: Vec<RemoteAddressBook> = Vec::new();
        for home in self.home_sets().await? {
            let found = timed(self.client.request(FindAddressBooks::new(home.path())))
                .await?
                .map_err(from_webdav)?
                .addressbooks;
            let read_only = self.read_only_collections(home.path()).await?;
            for collection in found {
                if books.iter().any(|book| book.id == collection.href) {
                    continue;
                }
                self.sync_support
                    .insert(collection.href.clone(), collection.supports_sync);
                books.push(RemoteAddressBook {
                    display_name: display_name(&collection.properties),
                    read_only: is_read_only(&read_only, &collection.href),
                    id: collection.href,
                });
            }
        }
        Ok(books)
    }
}

/// What Nextcloud (sabre/dav) writes as PRODID into a vCard it converted.
const SABRE_PRODID: &str = "PRODID:-//Sabre//Sabre VObject ";

/// sabre/dav (Nextcloud) hands out every vCard in the version the client asks for, 3.0 unless
/// it asks for another, converting it if it is stored in another and then setting its own
/// PRODID. A vCard 4 card fetched as 3.0 and written back would lose what vCard 3 cannot
/// hold (KIND, ...) and get a mangled photo. So a card that looks converted to 3.0 is fetched
/// again as 4.0 and taken if it then comes as stored (with another PRODID); otherwise the
/// fetched card stays (it is stored as 3.0, or there is no telling).
pub(crate) async fn as_stored<K: Kind>(
    backend: &DavBackend<K>,
    mut item: RemoteItem,
) -> Result<Option<RemoteItem>, BackendError> {
    if !converted_to_3(&item.data) {
        return Ok(Some(item));
    }
    let answer = timed(backend.client.request(GetVCard4 { href: &item.id })).await?;
    match answer {
        Ok(Some(stored)) if !is_sabre_conversion(&stored.data) => {
            item.data = stored.data;
            if let Some(etag) = stored.etag {
                item.version = etag;
            }
            Ok(Some(item))
        }
        Ok(Some(_)) => Ok(Some(item)),
        // Gone since the multiget.
        Ok(None) => Ok(None),
        Err(error) => Err(from_webdav(error)),
    }
}

/// `data` is a vCard 3.0 with sabre/dav's PRODID (possibly converted by the server).
fn converted_to_3(data: &str) -> bool {
    data.lines().any(|line| line.trim_end() == "VERSION:3.0") && is_sabre_conversion(data)
}

fn is_sabre_conversion(data: &str) -> bool {
    data.lines().any(|line| line.starts_with(SABRE_PRODID))
}

/// A GET of one vCard as version 4.0 (RFC 6350, 10.1: `text/vcard; version=4.0`).
struct GetVCard4<'a> {
    href: &'a str,
}

/// The body and `ETag` of a [`GetVCard4`]; None if the card is gone.
struct VCard4 {
    data: String,
    etag: Option<String>,
}

impl DavRequest for GetVCard4<'_> {
    type Response = Option<VCard4>;
    type ParseError = ParseResponseError;
    type Error<E> = WebDavError<E>;

    fn prepare_request(&self, base_url: Uri) -> Result<Request<String>, http::Error> {
        Request::builder()
            .method(Method::GET)
            .uri(make_relative_url(base_url, self.href)?)
            .header(ACCEPT, "text/vcard; version=4.0")
            .body(String::new())
    }

    fn parse_response(
        &self,
        parts: &http::response::Parts,
        body: &[u8],
    ) -> Result<Self::Response, ParseResponseError> {
        if matches!(parts.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
            return Ok(None);
        }
        if !parts.status.is_success() {
            return Err(ParseResponseError::BadStatusCode(parts.status));
        }
        let etag = parts
            .headers
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let data = std::str::from_utf8(body)?.to_owned();
        Ok(Some(VCard4 { data, etag }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_vcard_3_with_the_prodid_of_sabre_looks_converted() {
        let card = |version: &str, prodid: &str| {
            format!("BEGIN:VCARD\r\nVERSION:{version}\r\nPRODID:{prodid}\r\nFN:A\r\nEND:VCARD\r\n")
        };
        let sabre = "-//Sabre//Sabre VObject 4.5.6//EN";
        assert!(converted_to_3(&card("3.0", sabre)));
        assert!(!converted_to_3(&card("4.0", sabre)));
        assert!(!converted_to_3(&card(
            "3.0",
            "-//Apple Inc.//macOS 15.0//EN"
        )));
        assert!(!converted_to_3(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:A\r\nEND:VCARD\r\n"
        ));
    }
}
