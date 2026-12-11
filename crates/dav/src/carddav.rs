//! Address books of a [`CardDavBackend`].

use crate::backend::{CardDavBackend, DavBackend, Kind, display_name, is_read_only, timed};
use crate::error::from_webdav;
use hermod_core::collections::{BackendError, RemoteItem};
use hermod_core::contacts::{ContactsBackend, RemoteAddressBook};
use http::{Method, Request, StatusCode, Uri};
use libdav::carddav::FindAddressBooks;
use libdav::dav::{WebDavError, make_relative_url};
use libdav::encoding::normalise_percent_encoded;
use libdav::requests::{DavRequest, ParseResponseError, xml_content_type_header};
use libdav::xmlutils::{XmlNode, check_multistatus, normalise_newlines};
use libdav::{PropertyName, names};
use std::collections::HashMap;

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
/// hold (KIND, ...) and get a mangled photo. So the cards of a fetch that look converted to
/// 3.0 are fetched again in one multiget asking for 4.0 (RFC 6352, 10.4: the version of
/// `address-data`), and each is taken if it then comes as stored (with another PRODID);
/// otherwise the fetched card stays (it is stored as 3.0, the server does not convert, or
/// there is no telling). No extra request when no card looks converted.
pub(crate) async fn as_stored<K: Kind>(
    backend: &DavBackend<K>,
    collection: &str,
    items: Vec<RemoteItem>,
) -> Result<Vec<RemoteItem>, BackendError> {
    let hrefs: Vec<String> = items
        .iter()
        .filter(|item| converted_to_3(&item.data))
        .map(|item| item.id.clone())
        .collect();
    if hrefs.is_empty() {
        return Ok(items);
    }
    let request = MultigetVCard4 {
        collection,
        hrefs: &hrefs,
    };
    let stored = match timed(backend.client.request(request)).await? {
        Ok(stored) => stored,
        // A server that refuses to hand out vCard 4 cannot have converted them.
        Err(WebDavError::BadStatusCode(status)) if refuses_version(status) => return Ok(items),
        Err(error) => return Err(from_webdav(error)),
    };
    Ok(items
        .into_iter()
        .filter_map(|item| take_stored(item, &stored))
        .collect())
}

/// `item` as stored: the vCard 4 fetched again if it came as stored; None if it is gone since.
fn take_stored(
    mut item: RemoteItem,
    stored: &HashMap<String, Result<StoredCard, StatusCode>>,
) -> Option<RemoteItem> {
    match stored.get(&item.id) {
        Some(Ok(card)) if !is_sabre_conversion(&card.data) => {
            item.data.clone_from(&card.data);
            item.version.clone_from(&card.etag);
        }
        Some(Err(StatusCode::NOT_FOUND | StatusCode::GONE)) => return None,
        _ => {}
    }
    Some(item)
}

/// The answer of a server that does not hand out the asked vCard version (RFC 6352, 8.7:
/// `supported-address-data`), not of one that failed.
fn refuses_version(status: StatusCode) -> bool {
    (status.is_client_error()
        && !matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        ))
        || status == StatusCode::NOT_IMPLEMENTED
}

/// `data` is a vCard 3.0 with sabre/dav's PRODID (possibly converted by the server).
fn converted_to_3(data: &str) -> bool {
    data.lines().any(|line| line.trim_end() == "VERSION:3.0") && is_sabre_conversion(data)
}

fn is_sabre_conversion(data: &str) -> bool {
    data.lines().any(|line| line.starts_with(SABRE_PRODID))
}

/// An `addressbook-multiget` of the cards `hrefs` as vCard 4.0.
struct MultigetVCard4<'a> {
    collection: &'a str,
    hrefs: &'a [String],
}

/// The body and `ETag` of a card of a [`MultigetVCard4`].
struct StoredCard {
    data: String,
    etag: String,
}

impl DavRequest for MultigetVCard4<'_> {
    /// The cards by href, or the status the server answered for them.
    type Response = HashMap<String, Result<StoredCard, StatusCode>>;
    type ParseError = ParseResponseError;
    type Error<E> = WebDavError<E>;

    fn prepare_request(&self, base_url: Uri) -> Result<Request<String>, http::Error> {
        let address_data = XmlNode::new(&names::ADDRESS_DATA)
            .with_attributes(vec![("content-type", "text/vcard"), ("version", "4.0")]);
        let prop = XmlNode::new(&names::PROP)
            .with_children(vec![XmlNode::new(&names::GETETAG), address_data]);
        let mut children = vec![prop];
        children.extend(
            self.hrefs
                .iter()
                .map(|href| XmlNode::new(&names::HREF).with_text(href)),
        );
        let body = XmlNode::new(&names::ADDRESSBOOK_MULTIGET)
            .with_children(children)
            .render_node();
        let (name, value) = xml_content_type_header();
        Request::builder()
            .method(Method::from_bytes(b"REPORT")?)
            .uri(make_relative_url(base_url, self.collection)?)
            .header("Depth", "1")
            .header(name, value)
            .body(body)
    }

    fn parse_response(
        &self,
        parts: &http::response::Parts,
        body: &[u8],
    ) -> Result<Self::Response, ParseResponseError> {
        if !parts.status.is_success() {
            return Err(ParseResponseError::BadStatusCode(parts.status));
        }
        let document = roxmltree::Document::parse(std::str::from_utf8(body)?)?;
        Ok(document
            .root_element()
            .children()
            .filter(|node| node.tag_name() == names::RESPONSE)
            .filter_map(stored_card)
            .collect())
    }
}

/// The href of a multiget `response` and its card or status; None if it cannot be read.
fn stored_card(
    response: roxmltree::Node<'_, '_>,
) -> Option<(String, Result<StoredCard, StatusCode>)> {
    let text = |name: &PropertyName| {
        response
            .descendants()
            .find(|node| node.tag_name() == *name)
            .and_then(|node| node.text())
    };
    let href = normalise_percent_encoded(text(&names::HREF)?.trim())
        .ok()?
        .into_owned();
    if let Err(ParseResponseError::BadStatusCode(status)) = check_multistatus(response) {
        return Some((href, Err(status)));
    }
    let card = StoredCard {
        data: normalise_newlines(text(&names::ADDRESS_DATA)?),
        etag: text(&names::GETETAG)?.to_owned(),
    };
    Some((href, Ok(card)))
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
