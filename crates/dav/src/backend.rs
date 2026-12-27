//! [`DavBackend`]: contacts (CardDAV, RFC 6352) or calendars (CalDAV, RFC 4791) on a DAV
//! server, through `libdav`. Both share discovery, sync, fetching and guarded changes; only the
//! home set, the collections and the multiget report differ by [`Protocol`].
//!
//! Ids are hrefs, versions `ETag`s and tokens RFC 6578 sync tokens; above this crate they are
//! opaque strings.

use crate::client::{Anonymous, Credentials, DavHttpClient, Transport, checked_url, http_client};
use crate::error::{from_change_status, from_principal, from_request, from_status, from_webdav};
use crate::wellknown;
use hermod_core::collections::{
    BackendError, ChangeSet, Changes, CollectionBackend, ItemVersion, RemoteItem,
};
use http::header::LOCATION;
use http::{Method, Request, StatusCode, Uri};
use libdav::caldav::{FindCalendarHomeSet, GetCalendarResources};
use libdav::carddav::{FindAddressBookHomeSet, GetAddressBookResources};
use libdav::dav::{
    Delete, ListResources, Propfind, PutResource, PutResourceParseError, PutResourceResponse,
    SyncCollection, WebDavClient, WebDavError,
};
use libdav::requests::DavRequest;
use libdav::sd::DiscoverableService;
use libdav::{Depth, FetchedResource, PropertyName, names};
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::marker::PhantomData;
use std::time::Duration;

/// How long one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Nextcloud's DAV root, tried when the well-known lookup leads nowhere.
const NEXTCLOUD_ROOT: &str = "/remote.php/dav/";
/// Items fetched per multiget report.
const FETCH_BATCH: usize = 100;
/// What the user may do with a resource (RFC 3744, 5.4).
static CURRENT_USER_PRIVILEGE_SET: PropertyName =
    PropertyName::from_static(names::DAV, "current-user-privilege-set");
/// Privileges that let the user change the items of a collection (RFC 3744, 3.1 and 3.9).
const WRITING_PRIVILEGES: [&str; 4] = ["all", "write", "write-content", "bind"];

/// Which DAV extension a [`DavBackend`] speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// Address books of vCards.
    CardDav,
    /// Calendars of iCalendar objects.
    CalDav,
}

/// A marker type naming the [`Protocol`] of a [`DavBackend`].
pub trait Kind: Send + Sync + 'static {
    const PROTOCOL: Protocol;
}

/// Contacts: [`CardDavBackend`].
#[derive(Debug)]
pub enum CardDav {}

/// Calendars: [`CalDavBackend`].
#[derive(Debug)]
pub enum CalDav {}

impl Kind for CardDav {
    const PROTOCOL: Protocol = Protocol::CardDav;
}

impl Kind for CalDav {
    const PROTOCOL: Protocol = Protocol::CalDav;
}

/// The address books of a CardDAV account.
pub type CardDavBackend = DavBackend<CardDav>;
/// The calendars of a CalDAV account.
pub type CalDavBackend = DavBackend<CalDav>;

impl Protocol {
    fn service(self, tls: bool) -> DiscoverableService {
        match (self, tls) {
            (Self::CardDav, true) => DiscoverableService::CardDavs,
            (Self::CardDav, false) => DiscoverableService::CardDav,
            (Self::CalDav, true) => DiscoverableService::CalDavs,
            (Self::CalDav, false) => DiscoverableService::CalDav,
        }
    }

    /// The content type of the items Hermod writes.
    fn content_type(self) -> &'static str {
        match self {
            Self::CardDav => "text/vcard; charset=utf-8",
            Self::CalDav => "text/calendar; charset=utf-8",
        }
    }

    /// The file name extension of new items, and the name of one without a usable name.
    fn item_name(self) -> (&'static str, &'static str) {
        match self {
            Self::CardDav => ("vcf", "contact"),
            Self::CalDav => ("ics", "event"),
        }
    }
}

/// A DAV account (e.g. Nextcloud). Discovery runs on the first listing of collections: the URL
/// may be the server (found through `/.well-known/carddav` or `/.well-known/caldav`), the DAV
/// root, the principal or a home set.
pub struct DavBackend<K: Kind> {
    pub(crate) client: WebDavClient<DavHttpClient>,
    /// Plain HTTP (tests) or HTTPS: decides the well-known lookup's scheme.
    service: DiscoverableService,
    /// Whether a collection announced `sync-collection` (RFC 6578), by id.
    pub(crate) sync_support: HashMap<String, bool>,
    /// Which other hosts discovery may follow a redirect to without asking the user.
    trust: wellknown::Trust,
    /// Whether the server schedules itself (RFC 6638) and for which addresses, as the last
    /// listing of calendars found out.
    pub(crate) scheduling: Option<hermod_core::calendar::Scheduling>,
    kind: PhantomData<K>,
}

/// What the well-known lookup found.
enum Lookup {
    /// No redirect (or none to anything new).
    Nothing,
    /// The URL it leads to.
    At(Uri),
    /// A redirect that may not be followed, and why.
    Refused(BackendError),
}

/// What one request of the well-known lookup led to.
enum Hop {
    /// The end of the redirects: the URL reached, if there is one.
    End(Option<Uri>),
    /// A redirect to follow.
    Next(Uri),
    /// A redirect that may not be followed.
    Refused(BackendError),
}

/// Nextcloud's DAV roots on the server of `current`: under its path, then at the root.
fn nextcloud_roots(current: &Uri) -> Vec<Uri> {
    let path = current.path().trim_end_matches('/');
    if format!("{path}/").contains(NEXTCLOUD_ROOT) {
        return Vec::new();
    }
    let mut prefixes = vec![path];
    if !path.is_empty() {
        prefixes.push("");
    }
    prefixes
        .into_iter()
        .filter_map(|prefix| {
            let mut parts = current.clone().into_parts();
            parts.path_and_query = format!("{prefix}{NEXTCLOUD_ROOT}").parse().ok();
            Uri::from_parts(parts).ok()
        })
        .collect()
}

impl<K: Kind> DavBackend<K> {
    /// A backend for the account at `url`; nothing is sent yet. Fails if `url` is not usable
    /// with `transport` (plain HTTP only to this machine and only with
    /// [`Transport::PlainLoopback`]).
    pub fn new(
        url: &str,
        credentials: &Credentials,
        transport: Transport,
    ) -> Result<Self, BackendError> {
        let base = checked_url(url, transport)?;
        let service = K::PROTOCOL.service(base.scheme_str() == Some("https"));
        let client = WebDavClient::new(base, http_client(credentials, transport)?);
        Ok(Self {
            client,
            service,
            sync_support: HashMap::new(),
            trust: |_, _| false,
            scheduling: None,
            kind: PhantomData,
        })
    }

    /// Lets discovery follow a redirect from the entered host `from` to another host `to`
    /// (https only) if `trust(from, to)`; otherwise it stops with [`BackendError::Redirected`]
    /// for the user to confirm. The login goes to a host so accepted.
    #[must_use]
    pub fn trusting_redirects(mut self, trust: fn(from: &str, to: &str) -> bool) -> Self {
        self.trust = trust;
        self
    }

    /// The home sets of the user's collections: from the principal (found at the URL, the
    /// server root, after following the well-known URL, or at Nextcloud's DAV root); without
    /// one, the URL itself. A redirect that was refused is reported only if nothing else
    /// finds the principal.
    pub(crate) async fn home_sets(&mut self) -> Result<Vec<Uri>, BackendError> {
        let entered = self.client.base_url().clone();
        let mut principal = self.principal().await?;
        let mut refusal = None;
        if principal.is_none() {
            match self.follow_well_known().await? {
                Lookup::At(_) => principal = self.principal().await?,
                Lookup::Nothing => {}
                Lookup::Refused(error) => refusal = Some(error),
            }
        }
        if principal.is_none() {
            principal = self.nextcloud_principal(&entered).await;
        }
        if let Some(error) = refusal.filter(|_| principal.is_none()) {
            return Err(error);
        }
        let homes = match principal {
            Some(principal) => self.home_sets_of(principal.path()).await?,
            None => Vec::new(),
        };
        if homes.is_empty() {
            return Ok(vec![self.client.base_url().clone()]);
        }
        Ok(homes)
    }

    async fn home_sets_of(&self, principal: &str) -> Result<Vec<Uri>, BackendError> {
        let homes = match K::PROTOCOL {
            Protocol::CardDav => {
                timed(self.client.request(FindAddressBookHomeSet::new(principal)))
                    .await?
                    .map_err(from_webdav)?
                    .home_sets
            }
            Protocol::CalDav => {
                timed(self.client.request(FindCalendarHomeSet::new(principal)))
                    .await?
                    .map_err(from_webdav)?
                    .home_sets
            }
        };
        Ok(homes)
    }

    /// The current user's principal; None if neither the URL nor the server root names one
    /// (or both refuse the question, as a web server outside the DAV tree does).
    async fn principal(&self) -> Result<Option<Uri>, BackendError> {
        match timed(self.client.find_current_user_principal()).await? {
            Ok(principal) => Ok(principal),
            Err(error) => match from_principal(error) {
                BackendError::NotFound | BackendError::Server(_) => Ok(None),
                other => Err(other),
            },
        }
    }

    /// Follows the server's well-known redirect (RFC 6764); if it led to another URL, that
    /// becomes the base URL.
    async fn follow_well_known(&mut self) -> Result<Lookup, BackendError> {
        let base = self.client.base_url().clone();
        match self.well_known(&base).await? {
            Lookup::At(context) if context != base => {
                self.client.base_url = context.clone();
                Ok(Lookup::At(context))
            }
            Lookup::At(_) | Lookup::Nothing => Ok(Lookup::Nothing),
            refused @ Lookup::Refused(_) => Ok(refused),
        }
    }

    /// The URL the well-known path redirects to. Redirects are followed here rather than by
    /// `libdav`, so that no request, and no login, goes to a URL [`wellknown::next`] refuses
    /// (the hyper client follows none itself). A redirect that cannot be followed (another
    /// host, a bad `Location`, too many redirects) is no failure: the caller tries other ways
    /// before it reports it.
    async fn well_known(&self, base: &Uri) -> Result<Lookup, BackendError> {
        let Some(host) = base.host() else {
            return Ok(Lookup::Nothing);
        };
        let port = base.port_u16().unwrap_or(self.service.default_port());
        let mut uri = Uri::builder()
            .scheme(self.service.scheme())
            .authority(format!("{host}:{port}"))
            .path_and_query(self.service.well_known_path())
            .build()
            .map_err(|error| BackendError::Configuration(format!("invalid URL: {error}")))?;
        for depth in 0..=wellknown::MAX_REDIRECTS {
            match self.hop(base, &uri, depth).await? {
                Hop::End(Some(url)) => return Ok(Lookup::At(url)),
                Hop::End(None) => return Ok(Lookup::Nothing),
                Hop::Refused(error) => return Ok(Lookup::Refused(error)),
                Hop::Next(next) => uri = next,
            }
        }
        Ok(Lookup::Refused(BackendError::Server(
            "service discovery failed: too many redirects".to_owned(),
        )))
    }

    /// One step of the well-known lookup: a GET of `uri` without the login (a redirect needs
    /// none). The login is added, once, if the server asks for it (401) or sends the
    /// request somewhere it is not allowed to go (a forward-auth proxy sends anonymous
    /// requests to its login host); only to the host the user entered.
    async fn hop(&self, base: &Uri, uri: &Uri, depth: usize) -> Result<Hop, BackendError> {
        let mut login = false;
        loop {
            let head = self.get_once(uri, !login).await?;
            let may_log_in = !login && wellknown::same_server(base, uri);
            if head.status == StatusCode::UNAUTHORIZED && may_log_in {
                login = true;
                continue;
            }
            if !head.status.is_redirection() {
                return Ok(Hop::End(Self::well_known_end(depth, uri, head.status)?));
            }
            let next = wellknown::next(base, uri, head.headers.get(LOCATION), self.trust);
            // Leaving the entered host for another (trusted or not) is what a forward-auth
            // proxy does to an anonymous request: asked again with the login first.
            let leaves = next
                .as_ref()
                .map_or(true, |next| !wellknown::same_server(base, next));
            if leaves && may_log_in {
                login = true;
                continue;
            }
            return Ok(match next {
                Ok(next) => Hop::Next(next),
                Err(error) => Hop::Refused(error),
            });
        }
    }

    async fn get_once(
        &self,
        uri: &Uri,
        anonymous: bool,
    ) -> Result<http::response::Parts, BackendError> {
        let mut request = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(String::new())
            .map_err(|error| BackendError::Configuration(format!("invalid URL: {error}")))?;
        if anonymous {
            request.extensions_mut().insert(Anonymous);
        }
        let (head, _) = timed(self.client.request_raw(request))
            .await?
            .map_err(from_request)?;
        Ok(head)
    }

    /// The compliance classes in the `DAV` header of the answer to an OPTIONS request of
    /// `uri` (RFC 4918, 10.1), lowercase; None if the server did not answer it (an error, a
    /// connection that broke off), which is not the same as announcing none.
    pub(crate) async fn compliance(&self, uri: &Uri) -> Option<Vec<String>> {
        let request = Request::builder()
            .method(Method::OPTIONS)
            .uri(self.absolute(uri))
            .body(String::new())
            .ok()?;
        let (head, _) = timed(self.client.request_raw(request)).await.ok()?.ok()?;
        if !head.status.is_success() {
            return None;
        }
        Some(
            head.headers
                .get_all("dav")
                .iter()
                .filter_map(|value| value.to_str().ok())
                .flat_map(|value| value.split(','))
                .map(|class| class.trim().to_ascii_lowercase())
                .filter(|class| !class.is_empty())
                .collect(),
        )
    }

    /// The current user's principal, also after discovery moved the base URL.
    pub(crate) async fn current_principal(&self) -> Option<Uri> {
        self.principal().await.ok().flatten()
    }

    /// `uri` on the server of the base URL if it names no server itself (a home set's href is
    /// often only a path).
    pub(crate) fn absolute(&self, uri: &Uri) -> Uri {
        if uri.scheme().is_some() {
            return uri.clone();
        }
        let mut parts = self.client.base_url().clone().into_parts();
        parts.path_and_query = uri.path_and_query().cloned();
        Uri::from_parts(parts).unwrap_or_else(|_| uri.clone())
    }

    /// The outcome of a well-known answer that is no redirect: the URL reached after at least
    /// one redirect is usable whatever it answers to a GET; no redirect means no well-known.
    fn well_known_end(
        depth: usize,
        uri: &Uri,
        status: StatusCode,
    ) -> Result<Option<Uri>, BackendError> {
        if depth > 0 {
            Ok(Some(uri.clone()))
        } else if status == StatusCode::UNAUTHORIZED {
            Err(from_status(status))
        } else if status.is_success() || status.is_client_error() {
            Ok(None)
        } else {
            Err(from_status(status))
        }
    }

    /// The principal at Nextcloud's DAV root on the same server (under the URL's path, as
    /// Nextcloud often lives in a folder, or at the root), for a server whose well-known
    /// redirect is missing, lost or leads nowhere usable (a reverse proxy that does not pass
    /// it on). Best effort: whatever goes wrong (a login refused in another realm, a proxy's
    /// 502) leaves things as they were, the base URL used as the home set. The base URL moves
    /// only to a root that names a principal.
    async fn nextcloud_principal(&mut self, entered: &Uri) -> Option<Uri> {
        let current = self.client.base_url().clone();
        // Under the URL the user entered, not where a redirect (to a sign-on host, say) led.
        for candidate in nextcloud_roots(entered) {
            self.client.base_url = candidate;
            if let Ok(Some(principal)) = self.principal().await {
                return Some(principal);
            }
        }
        self.client.base_url = current;
        None
    }

    /// The collections in `home` the server lets the user read but not change, by href
    /// without a trailing slash: their `current-user-privilege-set` grants none of
    /// [`WRITING_PRIVILEGES`]. A server that does not answer is taken to allow changes (a
    /// refused change is reported when it is replayed).
    pub(crate) async fn read_only_collections(
        &self,
        home: &str,
    ) -> Result<Vec<String>, BackendError> {
        let request = Propfind::new(home)
            .with_properties(&[&CURRENT_USER_PRIVILEGE_SET])
            .with_depth(Depth::One);
        let response = match timed(self.client.request(request)).await? {
            Ok(response) => response,
            Err(error) => {
                return match from_webdav(error) {
                    error if error == BackendError::Unauthorized || error.is_transient() => {
                        Err(error)
                    }
                    _ => Ok(Vec::new()),
                };
            }
        };
        Ok(response
            .xml_tree()
            .map_or_else(|_| Vec::new(), |document| read_only_hrefs(&document)))
    }

    /// Changes through `sync-collection`; None if the server does not support it here.
    async fn sync_collection(
        &mut self,
        collection: &str,
        token: Option<&str>,
    ) -> Result<Option<ChangeSet>, BackendError> {
        let mut request = SyncCollection::new(collection);
        if let Some(token) = token {
            request = request.with_sync_token(token);
        }
        let response = match timed(self.client.request(request)).await? {
            Ok(response) => response,
            Err(WebDavError::PreconditionFailed(precondition))
                if *precondition.name() == names::VALID_SYNC_TOKEN =>
            {
                return Err(BackendError::InvalidSyncToken);
            }
            // Without the `valid-sync-token` body, a refusal of a request with a token may still
            // mean the token, or the report is gone (a server downgrade): starting over without
            // the token costs a full listing, never a loop (the caller retries once without a
            // token, and then falls back to the listing if the report is unsupported).
            Err(WebDavError::BadStatusCode(status))
                if token.is_some() && (token_refused(status) || unsupported(status)) =>
            {
                return Err(BackendError::InvalidSyncToken);
            }
            Err(WebDavError::BadStatusCode(status)) if token.is_none() && unsupported(status) => {
                self.sync_support.insert(collection.to_owned(), false);
                return Ok(None);
            }
            Err(error) => return Err(from_webdav(error)),
        };
        let listed = response
            .changed
            .into_iter()
            .filter(|resource| is_member(collection, &resource.href))
            .filter_map(|resource| item_version(resource.href, resource.etag))
            .collect();
        let changes = match token {
            Some(_) => Changes::Delta {
                changed: listed,
                deleted: response
                    .deleted
                    .into_iter()
                    .filter(|href| is_member(collection, href))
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
    async fn listing(&self, collection: &str) -> Result<ChangeSet, BackendError> {
        let resources = timed(self.client.request(ListResources::new(collection)))
            .await?
            .map_err(from_webdav)?
            .resources;
        let items = resources
            .into_iter()
            .filter(|resource| {
                !resource.resource_type.is_collection && is_member(collection, &resource.href)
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

    /// One multiget report for `hrefs` of the collection.
    async fn multiget(
        &self,
        collection: &str,
        hrefs: &[String],
    ) -> Result<Vec<FetchedResource>, BackendError> {
        let resources = match K::PROTOCOL {
            Protocol::CardDav => {
                let request = GetAddressBookResources::new(collection).with_hrefs(hrefs);
                timed(self.client.request(request))
                    .await?
                    .map_err(from_webdav)?
                    .resources
            }
            Protocol::CalDav => {
                let request = GetCalendarResources::new(collection).with_hrefs(hrefs);
                timed(self.client.request(request))
                    .await?
                    .map_err(from_webdav)?
                    .resources
            }
        };
        Ok(resources)
    }

    /// The item as the server keeps it after a PUT: as sent if the server answered with an
    /// `ETag` (RFC 6352 and RFC 4791 forbid that when it changed the data), else fetched
    /// again.
    async fn saved(
        &mut self,
        collection: &str,
        href: &str,
        etag: Option<String>,
        data: &str,
    ) -> Result<RemoteItem, BackendError> {
        if let Some(version) = etag {
            return Ok(RemoteItem {
                id: href.to_owned(),
                version,
                data: data.to_owned(),
            });
        }
        self.fetch(collection, &[href.to_owned()])
            .await?
            .into_iter()
            .next()
            .ok_or(BackendError::NotFound)
    }
}

/// The hrefs (without a trailing slash) of the responses of a privilege PROPFIND whose
/// `current-user-privilege-set` grants none of [`WRITING_PRIVILEGES`].
fn read_only_hrefs(document: &roxmltree::Document<'_>) -> Vec<String> {
    let dav = |node: &roxmltree::Node<'_, '_>, name: &str| {
        node.is_element()
            && node.tag_name().name() == name
            && node.tag_name().namespace() == Some(names::DAV)
    };
    document
        .descendants()
        .filter(|node| dav(node, "response"))
        .filter_map(|response| {
            let href = response.children().find(|node| dav(node, "href"))?.text()?;
            let set = response
                .descendants()
                .find(|node| dav(node, "current-user-privilege-set"))?;
            let writable = set
                .descendants()
                .filter(|node| dav(node, "privilege"))
                .flat_map(|privilege| privilege.children().filter(roxmltree::Node::is_element))
                .any(|granted| {
                    granted.tag_name().namespace() == Some(names::DAV)
                        && WRITING_PRIVILEGES.contains(&granted.tag_name().name())
                });
            (!writable).then(|| href.trim().trim_end_matches('/').to_owned())
        })
        .collect()
}

/// Whether `href` is among the read-only `hrefs` of [`DavBackend::read_only_collections`].
pub(crate) fn is_read_only(read_only: &[String], href: &str) -> bool {
    read_only
        .iter()
        .any(|known| known == href.trim_end_matches('/'))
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

/// Whether `href` names an item directly inside the collection: the server's listings must not
/// smuggle in items of other collections or paths (with `..`) that later changes and deletions
/// would then be sent to.
pub(crate) fn is_member(collection: &str, href: &str) -> bool {
    let Some(name) = href
        .strip_prefix(collection.trim_end_matches('/'))
        .and_then(|rest| rest.strip_prefix('/'))
    else {
        return false;
    };
    let dots = name.to_ascii_lowercase().replace("%2e", ".");
    !name.is_empty() && !name.contains('/') && !dots.chars().all(|character| character == '.')
}

/// The href of a new item named `name` (e.g. its UID) in the collection.
fn item_href<K: Kind>(collection: &str, name: &str) -> String {
    let separator = if collection.ends_with('/') { "" } else { "/" };
    let (extension, fallback) = K::PROTOCOL.item_name();
    format!(
        "{collection}{separator}{}.{extension}",
        resource_name(name, fallback)
    )
}

/// A name usable in an href: only unreserved characters, so the server reports the item
/// under exactly this href again; `fallback` if none is left.
fn resource_name(name: &str, fallback: &str) -> String {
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
        fallback.to_owned()
    } else {
        cleaned.to_owned()
    }
}

impl<K: Kind> DavBackend<K> {
    /// Sends a guarded PUT; returns the new `ETag` if the server sent one. A refusal counts
    /// by its status where that says enough (412 a conflict, 5xx a failure): `libdav`
    /// takes the first element of any error body for a failed DAV precondition, and
    /// sabre/dav (Nextcloud) puts its `exception` element there for every error.
    async fn put<R>(&self, request: R) -> Result<Option<String>, BackendError>
    where
        R: DavRequest<Response = PutResourceResponse, ParseError = PutResourceParseError>,
    {
        let prepared = request
            .prepare_request(self.client.base_url().clone())
            .map_err(|error| BackendError::Configuration(format!("invalid URL: {error}")))?;
        let (head, body) = timed(self.client.request_raw(prepared))
            .await?
            .map_err(|error| from_webdav(WebDavError::Request(error)))?;
        match request.parse_response(&head, &body) {
            Ok(response) => Ok(response.etag),
            Err(error) => match from_change_status(head.status) {
                BackendError::Server(_)
                    if !head.status.is_server_error() && !is_sabre_exception(&error) =>
                {
                    Err(from_webdav(WebDavError::<Infallible>::from(error)))
                }
                by_status => Err(by_status),
            },
        }
    }
}

/// Whether a PUT was refused with sabre/dav's `exception` element where a DAV precondition
/// belongs: it names no precondition, so the status says more.
fn is_sabre_exception(error: &PutResourceParseError) -> bool {
    matches!(error, PutResourceParseError::PreconditionFailed(precondition)
        if precondition.name().namespace() == "http://sabredav.org/ns")
}

/// `future`, failing with [`BackendError::Unavailable`] after [`REQUEST_TIMEOUT`].
pub(crate) async fn timed<Output>(
    future: impl Future<Output = Output>,
) -> Result<Output, BackendError> {
    tokio::time::timeout(REQUEST_TIMEOUT, future)
        .await
        .map_err(|_| BackendError::Unavailable("the server did not answer in time".to_owned()))
}

/// The fetched item; None if it is gone. Any other status per item fails the fetch: the
/// item exists (it was listed), and leaving it out would drop the stored copy.
fn remote_item(resource: FetchedResource) -> Result<Option<RemoteItem>, BackendError> {
    match resource.content {
        Ok(content) => Ok(Some(RemoteItem {
            id: resource.href,
            version: content.etag,
            data: content.data,
        })),
        Err(StatusCode::NOT_FOUND | StatusCode::GONE) => Ok(None),
        Err(status) => Err(from_status(status)),
    }
}

impl<K: Kind> CollectionBackend for DavBackend<K> {
    async fn changes(
        &mut self,
        collection: &str,
        token: Option<&str>,
    ) -> Result<ChangeSet, BackendError> {
        // A token means sync-collection worked before; without one, try it unless the
        // collection said it has none.
        if (token.is_some() || self.sync_support.get(collection) != Some(&false))
            && let Some(changes) = self.sync_collection(collection, token).await?
        {
            return Ok(changes);
        }
        self.listing(collection).await
    }

    async fn fetch(
        &mut self,
        collection: &str,
        ids: &[String],
    ) -> Result<Vec<RemoteItem>, BackendError> {
        let mut items = Vec::with_capacity(ids.len());
        for batch in ids.chunks(FETCH_BATCH) {
            let resources = self.multiget(collection, batch).await?;
            // Only what was asked for: no other items slipped into the answer.
            let asked = resources.into_iter().filter(|resource| {
                batch.contains(&resource.href) && is_member(collection, &resource.href)
            });
            let mut fetched = Vec::with_capacity(batch.len());
            for resource in asked {
                fetched.extend(remote_item(resource)?);
            }
            if K::PROTOCOL == Protocol::CardDav {
                fetched = crate::carddav::as_stored(self, collection, fetched).await?;
            }
            items.append(&mut fetched);
        }
        Ok(items)
    }

    async fn create(
        &mut self,
        collection: &str,
        name: &str,
        data: &str,
    ) -> Result<RemoteItem, BackendError> {
        let href = item_href::<K>(collection, name);
        let request = PutResource::new(&href).create(data, K::PROTOCOL.content_type());
        let etag = self.put(request).await?;
        self.saved(collection, &href, etag, data).await
    }

    fn created_id(&self, collection: &str, name: &str) -> Option<String> {
        Some(item_href::<K>(collection, name))
    }

    async fn update(
        &mut self,
        collection: &str,
        item: &ItemVersion,
        data: &str,
    ) -> Result<RemoteItem, BackendError> {
        let request =
            PutResource::new(&item.id).update(data, K::PROTOCOL.content_type(), &item.version);
        let etag = self.put(request).await?;
        self.saved(collection, &item.id, etag, data).await
    }

    async fn delete(&mut self, _collection: &str, item: &ItemVersion) -> Result<(), BackendError> {
        let request = Delete::new(&item.id).with_etag(&item.version);
        match timed(self.client.request(request)).await? {
            Ok(_) => Ok(()),
            Err(WebDavError::BadStatusCode(status)) => Err(from_change_status(status)),
            Err(error) => Err(from_webdav(error)),
        }
    }
}

/// The display name a collection listing reported, if it is not blank.
pub(crate) fn display_name(
    properties: &[(&'static libdav::PropertyName, Option<String>)],
) -> Option<String> {
    property(properties, &names::DISPLAY_NAME).filter(|name| !name.trim().is_empty())
}

/// The value of a property of a collection listing.
pub(crate) fn property(
    properties: &[(&'static libdav::PropertyName, Option<String>)],
    wanted: &libdav::PropertyName,
) -> Option<String> {
    properties
        .iter()
        .find(|(name, _)| *name == wanted)
        .and_then(|(_, value)| value.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sabre_exceptions_give_way_to_the_status() {
        let refused = |namespace: &str, name: &str| {
            PutResourceParseError::PreconditionFailed(libdav::Precondition::from(
                libdav::PropertyName::from_owned(namespace.to_owned(), name.to_owned()),
            ))
        };
        assert!(is_sabre_exception(&refused(
            "http://sabredav.org/ns",
            "exception"
        )));
        assert!(!is_sabre_exception(&refused(
            "urn:ietf:params:xml:ns:carddav",
            "no-uid-conflict"
        )));
        assert!(!is_sabre_exception(&PutResourceParseError::BadStatusCode(
            StatusCode::FORBIDDEN
        )));
    }

    #[test]
    fn collections_without_a_writing_privilege_are_read_only() {
        let body = "<d:multistatus xmlns:d=\"DAV:\" xmlns:x=\"urn:x\">\
            <d:response><d:href>/home/</d:href><d:propstat><d:prop>\
            <d:current-user-privilege-set><d:privilege><d:all/></d:privilege>\
            </d:current-user-privilege-set></d:prop></d:propstat></d:response>\
            <d:response><d:href>/home/shared/</d:href><d:propstat><d:prop>\
            <d:current-user-privilege-set><d:privilege><d:read/></d:privilege>\
            <d:privilege><d:write-properties/></d:privilege><d:privilege><x:write/></d:privilege>\
            </d:current-user-privilege-set></d:prop></d:propstat></d:response>\
            <d:response><d:href>/home/mine/</d:href><d:propstat><d:prop>\
            <d:current-user-privilege-set><d:privilege><d:read/></d:privilege>\
            <d:privilege><d:write-content/></d:privilege></d:current-user-privilege-set>\
            </d:prop></d:propstat></d:response>\
            <d:response><d:href>/home/unknown/</d:href><d:propstat><d:prop/></d:propstat>\
            </d:response></d:multistatus>";
        let document = roxmltree::Document::parse(body).expect("xml");
        let read_only = read_only_hrefs(&document);
        assert_eq!(read_only, vec!["/home/shared".to_owned()]);
        assert!(is_read_only(&read_only, "/home/shared/"));
        assert!(!is_read_only(&read_only, "/home/mine/"));
    }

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
        assert_eq!(resource_name("abc-123_X.y~z", "x"), "abc-123_X.y~z");
        assert_eq!(resource_name("urn:uuid:a b/c@d", "x"), "urn-uuid-a-b-c-d");
        assert_eq!(resource_name("../", "x"), "-");
        assert_eq!(resource_name("", "contact"), "contact");
        assert_eq!(resource_name("...", "event"), "event");
    }
}
