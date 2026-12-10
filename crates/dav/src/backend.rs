//! [`CardDavBackend`]: the contacts backend on a CardDAV server, through `libdav`.
//!
//! Ids are hrefs, versions `ETag`s and tokens RFC 6578 sync tokens; above this crate they are
//! opaque strings.

use crate::client::{Credentials, DavHttpClient, Transport, checked_url, http_client};
use crate::error::{from_context_path, from_principal, from_status, from_webdav};
use hermod_core::contacts::{
    ChangeSet, Changes, ContactsBackend, ContactsError, ItemVersion, RemoteAddressBook, RemoteItem,
};
use http::{StatusCode, Uri};
use libdav::carddav::{FindAddressBookHomeSet, FindAddressBooks, GetAddressBookResources};
use libdav::dav::{Delete, ListResources, PutResource, SyncCollection, WebDavClient, WebDavError};
use libdav::sd::DiscoverableService;
use libdav::{CardDavClient, FetchedResource, names};
use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

/// How long one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Items fetched per `addressbook-multiget` report.
const FETCH_BATCH: usize = 100;
/// Content type of the vCards Hermod writes.
const VCARD_TYPE: &str = "text/vcard; charset=utf-8";

/// A CardDAV account (e.g. Nextcloud). Discovery runs on the first
/// [`ContactsBackend::address_books`]: the URL may be the server (found through
/// `/.well-known/carddav`), the DAV root, the principal or an address book home.
pub struct CardDavBackend {
    client: CardDavClient<DavHttpClient>,
    /// Plain HTTP (tests) or HTTPS: decides the well-known lookup's scheme.
    service: DiscoverableService,
    /// Whether an address book announced `sync-collection` (RFC 6578), by id.
    sync_support: HashMap<String, bool>,
}

impl CardDavBackend {
    /// A backend for the account at `url`; nothing is sent yet. Fails if `url` is not usable
    /// with `transport` (plain HTTP only to this machine and only with
    /// [`Transport::PlainLoopback`]).
    pub fn new(
        url: &str,
        credentials: &Credentials,
        transport: Transport,
    ) -> Result<Self, ContactsError> {
        let base = checked_url(url, transport)?;
        let service = if base.scheme_str() == Some("https") {
            DiscoverableService::CardDavs
        } else {
            DiscoverableService::CardDav
        };
        let client = CardDavClient::new(WebDavClient::new(
            base,
            http_client(credentials, transport)?,
        ));
        Ok(Self {
            client,
            service,
            sync_support: HashMap::new(),
        })
    }

    /// The address book homes of the user: from the principal (found at the URL, the server
    /// root, or after following `/.well-known/carddav`); without one, the URL itself.
    async fn home_sets(&mut self) -> Result<Vec<Uri>, ContactsError> {
        let mut principal = self.principal().await?;
        if principal.is_none() && self.follow_well_known().await? {
            principal = self.principal().await?;
        }
        let homes = match principal {
            Some(principal) => {
                timed(
                    self.client
                        .request(FindAddressBookHomeSet::new(principal.path())),
                )
                .await?
                .map_err(from_webdav)?
                .home_sets
            }
            None => Vec::new(),
        };
        if homes.is_empty() {
            return Ok(vec![self.client.base_url().clone()]);
        }
        Ok(homes)
    }

    /// The current user's principal; None if neither the URL nor the server root names one
    /// (or both refuse the question, as a web server outside the DAV tree does).
    async fn principal(&self) -> Result<Option<Uri>, ContactsError> {
        match timed(self.client.find_current_user_principal()).await? {
            Ok(principal) => Ok(principal),
            Err(error) => match from_principal(error) {
                ContactsError::NotFound | ContactsError::Server(_) => Ok(None),
                other => Err(other),
            },
        }
    }

    /// Follows the server's `/.well-known/carddav` redirect (RFC 6764); true if it led to
    /// another URL, which becomes the base URL.
    async fn follow_well_known(&mut self) -> Result<bool, ContactsError> {
        let base = self.client.base_url().clone();
        let Some(host) = base.host() else {
            return Ok(false);
        };
        let port = base.port_u16().unwrap_or(self.service.default_port());
        let found = timed(self.client.find_context_path(self.service, host, port))
            .await?
            .map_err(from_context_path)?;
        match found {
            Some(context) if context != base => {
                self.client.webdav_client.base_url = context;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Changes through `sync-collection`; None if the server does not support it here.
    async fn sync_collection(
        &mut self,
        book: &str,
        token: Option<&str>,
    ) -> Result<Option<ChangeSet>, ContactsError> {
        let mut request = SyncCollection::new(book);
        if let Some(token) = token {
            request = request.with_sync_token(token);
        }
        let response = match timed(self.client.request(request)).await? {
            Ok(response) => response,
            Err(WebDavError::PreconditionFailed(precondition))
                if *precondition.name() == names::VALID_SYNC_TOKEN =>
            {
                return Err(ContactsError::InvalidSyncToken);
            }
            // Without the `valid-sync-token` body, a refusal of a request with a token may still
            // mean the token: starting over without it costs a full listing, never a loop (the
            // caller retries once without a token).
            Err(WebDavError::BadStatusCode(status)) if token.is_some() && token_refused(status) => {
                return Err(ContactsError::InvalidSyncToken);
            }
            Err(WebDavError::BadStatusCode(status)) if token.is_none() && unsupported(status) => {
                self.sync_support.insert(book.to_owned(), false);
                return Ok(None);
            }
            Err(error) => return Err(from_webdav(error)),
        };
        let listed = response
            .changed
            .into_iter()
            .filter(|resource| is_member(book, &resource.href))
            .filter_map(|resource| item_version(resource.href, resource.etag))
            .collect();
        let changes = match token {
            Some(_) => Changes::Delta {
                changed: listed,
                deleted: response
                    .deleted
                    .into_iter()
                    .filter(|href| is_member(book, href))
                    .collect(),
            },
            // The first report lists every member (RFC 6578, 3.4).
            None => Changes::Complete(listed),
        };
        Ok(Some(ChangeSet {
            changes,
            token: Some(response.new_sync_token),
        }))
    }

    /// Every item with its `ETag` (the fallback without `sync-collection`).
    async fn listing(&self, book: &str) -> Result<ChangeSet, ContactsError> {
        let resources = timed(self.client.request(ListResources::new(book)))
            .await?
            .map_err(from_webdav)?
            .resources;
        let items = resources
            .into_iter()
            .filter(|resource| {
                !resource.resource_type.is_collection && is_member(book, &resource.href)
            })
            // Without an ETag there is no version to compare; fetched every time.
            .map(|resource| ItemVersion {
                id: resource.href,
                version: resource.etag.unwrap_or_default(),
            })
            .collect();
        Ok(ChangeSet {
            changes: Changes::Complete(items),
            token: None,
        })
    }

    /// The item as the server keeps it after a PUT: as sent if the server answered with an
    /// `ETag` (RFC 6352 forbids that when it changed the data), else fetched again.
    async fn saved(
        &mut self,
        book: &str,
        href: &str,
        etag: Option<String>,
        vcard: &str,
    ) -> Result<RemoteItem, ContactsError> {
        if let Some(version) = etag {
            return Ok(RemoteItem {
                id: href.to_owned(),
                version,
                vcard: vcard.to_owned(),
            });
        }
        self.fetch(book, &[href.to_owned()])
            .await?
            .into_iter()
            .next()
            .ok_or(ContactsError::NotFound)
    }
}

/// A status refusing a `sync-collection` report with a token, which may be the token's fault:
/// servers answer an unknown or expired token with 403 or 412 without a precondition body
/// (and some with 400 or 409).
fn token_refused(status: StatusCode) -> bool {
    matches!(status.as_u16(), 400 | 403 | 409 | 412)
}

/// A status saying the server has no `sync-collection` report for this collection.
fn unsupported(status: StatusCode) -> bool {
    matches!(status.as_u16(), 400 | 403 | 405 | 415 | 501)
}

fn item_version(href: String, etag: Option<String>) -> Option<ItemVersion> {
    // A collection inside the address book has no ETag in a sync report; skip it.
    Some(ItemVersion {
        id: href,
        version: etag?,
    })
}

/// Whether `href` names an item directly inside the address book `book`: the server's
/// listings must not smuggle in items of other address books or paths (with `..`) that later
/// changes and deletions would then be sent to.
fn is_member(book: &str, href: &str) -> bool {
    let Some(name) = href
        .strip_prefix(book.trim_end_matches('/'))
        .and_then(|rest| rest.strip_prefix('/'))
    else {
        return false;
    };
    let dots = name.to_ascii_lowercase().replace("%2e", ".");
    !name.is_empty() && !name.contains('/') && !dots.chars().all(|character| character == '.')
}

/// A name usable in an href: only unreserved characters, so the server reports the item
/// under exactly this href again.
fn resource_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '~') {
                character
            } else {
                '-'
            }
        })
        .take(120)
        .collect();
    let cleaned = cleaned.trim_matches('.');
    if cleaned.is_empty() {
        "contact".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// `future`, failing with [`ContactsError::Unavailable`] after [`REQUEST_TIMEOUT`].
async fn timed<Output>(future: impl Future<Output = Output>) -> Result<Output, ContactsError> {
    tokio::time::timeout(REQUEST_TIMEOUT, future)
        .await
        .map_err(|_| ContactsError::Unavailable("the server did not answer in time".to_owned()))
}

/// The fetched item; None if it is gone. Any other status per item fails the fetch: the
/// item exists (it was listed), and leaving it out would drop the stored copy.
fn remote_item(resource: FetchedResource) -> Result<Option<RemoteItem>, ContactsError> {
    match resource.content {
        Ok(content) => Ok(Some(RemoteItem {
            id: resource.href,
            version: content.etag,
            vcard: content.data,
        })),
        Err(StatusCode::NOT_FOUND | StatusCode::GONE) => Ok(None),
        Err(status) => Err(from_status(status)),
    }
}

impl ContactsBackend for CardDavBackend {
    async fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, ContactsError> {
        let mut books: Vec<RemoteAddressBook> = Vec::new();
        for home in self.home_sets().await? {
            let found = timed(self.client.request(FindAddressBooks::new(home.path())))
                .await?
                .map_err(from_webdav)?
                .addressbooks;
            for collection in found {
                if books.iter().any(|book| book.id == collection.href) {
                    continue;
                }
                let display_name = collection
                    .properties
                    .iter()
                    .find(|(name, _)| **name == names::DISPLAY_NAME)
                    .and_then(|(_, value)| value.clone())
                    .filter(|name| !name.trim().is_empty());
                self.sync_support
                    .insert(collection.href.clone(), collection.supports_sync);
                books.push(RemoteAddressBook {
                    id: collection.href,
                    display_name,
                });
            }
        }
        Ok(books)
    }

    async fn changes(
        &mut self,
        book: &str,
        token: Option<&str>,
    ) -> Result<ChangeSet, ContactsError> {
        // A token means sync-collection worked before; without one, try it unless the address
        // book said it has none.
        if (token.is_some() || self.sync_support.get(book) != Some(&false))
            && let Some(changes) = self.sync_collection(book, token).await?
        {
            return Ok(changes);
        }
        self.listing(book).await
    }

    async fn fetch(
        &mut self,
        book: &str,
        ids: &[String],
    ) -> Result<Vec<RemoteItem>, ContactsError> {
        let mut items = Vec::with_capacity(ids.len());
        for batch in ids.chunks(FETCH_BATCH) {
            let request = GetAddressBookResources::new(book).with_hrefs(batch);
            let response = timed(self.client.request(request))
                .await?
                .map_err(from_webdav)?;
            // Only what was asked for: no other items slipped into the answer.
            let asked = response.resources.into_iter().filter(|resource| {
                batch.contains(&resource.href) && is_member(book, &resource.href)
            });
            for resource in asked {
                items.extend(remote_item(resource)?);
            }
        }
        Ok(items)
    }

    async fn create(
        &mut self,
        book: &str,
        name: &str,
        vcard: &str,
    ) -> Result<RemoteItem, ContactsError> {
        let separator = if book.ends_with('/') { "" } else { "/" };
        let href = format!("{book}{separator}{}.vcf", resource_name(name));
        let request = PutResource::new(&href).create(vcard, VCARD_TYPE);
        let etag = timed(self.client.request(request))
            .await?
            .map_err(from_webdav)?
            .etag;
        self.saved(book, &href, etag, vcard).await
    }

    async fn update(
        &mut self,
        book: &str,
        item: &ItemVersion,
        vcard: &str,
    ) -> Result<RemoteItem, ContactsError> {
        let request = PutResource::new(&item.id).update(vcard, VCARD_TYPE, &item.version);
        let etag = timed(self.client.request(request))
            .await?
            .map_err(from_webdav)?
            .etag;
        self.saved(book, &item.id, etag, vcard).await
    }

    async fn delete(&mut self, _book: &str, item: &ItemVersion) -> Result<(), ContactsError> {
        let request = Delete::new(&item.id).with_etag(&item.version);
        match timed(self.client.request(request)).await? {
            Ok(_) => Ok(()),
            Err(WebDavError::BadStatusCode(status)) => Err(from_status(status)),
            Err(error) => Err(from_webdav(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_items_directly_inside_the_address_book_are_members() {
        let book = "/dav/addressbooks/ada/contacts/";
        assert!(is_member(book, "/dav/addressbooks/ada/contacts/a.vcf"));
        assert!(is_member(
            "/dav/addressbooks/ada/contacts",
            "/dav/addressbooks/ada/contacts/a.vcf"
        ));
        assert!(!is_member(book, "/dav/addressbooks/ada/contacts/"));
        assert!(!is_member(book, "/dav/addressbooks/ada/contacts/sub/a.vcf"));
        assert!(!is_member(
            book,
            "/dav/addressbooks/ada/contacts/../work/a.vcf"
        ));
        assert!(!is_member(book, "/dav/addressbooks/ada/contacts/%2E%2e"));
        assert!(!is_member(book, "/dav/addressbooks/ada/contactsX/a.vcf"));
        assert!(!is_member(book, "/dav/addressbooks/ada/work/a.vcf"));
        assert!(!is_member(
            book,
            "https://elsewhere.example/dav/addressbooks/ada/contacts/a.vcf"
        ));
    }

    #[test]
    fn resource_names_keep_only_unreserved_characters() {
        assert_eq!(resource_name("abc-123_X.y~z"), "abc-123_X.y~z");
        assert_eq!(resource_name("urn:uuid:a b/c@d"), "urn-uuid-a-b-c-d");
        assert_eq!(resource_name("../"), "-");
        assert_eq!(resource_name(""), "contact");
        assert_eq!(resource_name("..."), "contact");
    }
}
