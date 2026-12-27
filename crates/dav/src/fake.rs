//! An in-process CardDAV and CalDAV server for tests (feature `fake`), shaped like Nextcloud:
//! `/.well-known/carddav` and `/.well-known/caldav` redirects to `/remote.php/dav/`, the user's
//! principal with an address book home and a calendar home, address books and calendars (with
//! a color and a `supported-calendar-component-set`), `sync-collection` (RFC 6578) with tokens
//! that can be invalidated, `addressbook-multiget` and `calendar-multiget`, and PUT/DELETE with
//! `If-Match` / `If-None-Match` (412 on a mismatch). It checks HTTP Basic credentials and can
//! drop `sync-collection` support (clients then compare `ETag`s) or the `ETag` header of PUT
//! answers. Collections can be made read-only (their `current-user-privilege-set` grants only
//! `read`, and PUT and DELETE are refused with 403), and the whole server unavailable (503).
//! Tests change the collections directly, as another client would.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::net::TcpListener;

const DAV_ROOT: &str = "/remote.php/dav/";
const TOKEN_PREFIX: &str = "http://hermod.invalid/sync/";
/// What `/.well-known/caldav` and `/.well-known/carddav` answer.
#[derive(Clone)]
enum WellKnown {
    /// A redirect to the DAV root, by path.
    Root,
    /// A redirect to this location (e.g. an `http://` URL, as behind a reverse proxy that
    /// does not know it is behind TLS).
    To(String),
    /// 404, as when a proxy does not pass the path on.
    Missing,
}

/// Whether the DAV tree under [`DAV_ROOT`] exists.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tree {
    Served,
    Hidden,
}

/// Whether the well-known paths ask for the login.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WellKnownLogin {
    Ignored,
    Required,
}

/// The key of [`DavState::refused`] that refuses every request.
const EVERYTHING: &str = "*";

/// A running fake server; clones share its state. It serves until the tokio runtime ends.
#[derive(Clone)]
pub struct FakeDavServer {
    state: Arc<Mutex<DavState>>,
    address: SocketAddr,
}

struct DavState {
    username: String,
    password: String,
    sync_collection: bool,
    /// Refuse an invalid sync token with a bare 403, without the `valid-sync-token` body.
    bare_token_refusal: bool,
    etag_on_put: bool,
    well_known: WellKnown,
    /// The well-known paths answer 401 to requests without a login.
    well_known_login: WellKnownLogin,
    /// Where a forward-auth proxy sends well-known requests that come without a login.
    forward_auth: Option<String>,
    /// Whether each request in `requests` carried an `Authorization` header.
    logins: Vec<bool>,
    tree: Tree,
    /// The vCard version multigets hand out unless they ask for 4.0 (sabre/dav, Nextcloud:
    /// 3.0); None: as stored.
    vcard_version: Option<&'static str>,
    /// Bumped by every change; sync tokens name a revision.
    revision: u64,
    /// Tokens of earlier revisions are refused (invalidated).
    oldest_valid: u64,
    etags: u64,
    collections: BTreeMap<String, Collection>,
    requests: Vec<String>,
    /// The body of every PUT so far, with its path, in order.
    puts: Vec<(String, String)>,
    /// The compliance classes OPTIONS answers announce (the `DAV` header); None: OPTIONS is
    /// answered with 503.
    compliance: Option<&'static str>,
    /// The principal's `calendar-user-address-set` (`mailto:` hrefs).
    calendar_addresses: Vec<String>,
    /// How many of the next DELETE requests are answered with 503.
    failing_deletes: u32,
    /// After this many more PUT requests, the next one is answered with 503.
    failing_put: Option<u32>,
    /// Items whose PUT and DELETE requests are answered with this status; `true`: after the
    /// change was made.
    failing_changes: BTreeMap<String, (StatusCode, bool)>,
    /// Items a multiget answers with this status instead of their data, collections whose
    /// REPORTs answer it, and under [`EVERYTHING`] the status of every request.
    refused: BTreeMap<String, StatusCode>,
    /// How long a multiget takes to answer.
    fetch_delay: Option<Duration>,
}

#[derive(Default)]
struct Collection {
    display_name: String,
    /// A calendar; else an address book.
    calendar: Option<CalendarProperties>,
    /// The user may read but not change its items.
    read_only: bool,
    items: BTreeMap<String, Item>,
    /// The revision of the last change (or deletion) of each href.
    changed_at: BTreeMap<String, u64>,
}

struct Item {
    data: String,
    etag: String,
}

struct CalendarProperties {
    color: Option<String>,
    /// The `supported-calendar-component-set`; empty: the property is missing.
    components: Vec<String>,
}

impl DavState {
    fn principal(&self) -> String {
        format!("{DAV_ROOT}principals/users/{}/", self.username)
    }

    fn home(&self) -> String {
        format!("{DAV_ROOT}addressbooks/users/{}/", self.username)
    }

    fn calendar_home(&self) -> String {
        format!("{DAV_ROOT}calendars/{}/", self.username)
    }

    fn next_etag(&mut self) -> String {
        self.etags += 1;
        format!("\"etag-{}\"", self.etags)
    }

    /// The collection an item href is in.
    fn collection_of(&mut self, href: &str) -> Option<&mut Collection> {
        let (collection, _) = href.trim_end_matches('/').rsplit_once('/')?;
        self.collections.get_mut(&format!("{collection}/"))
    }

    /// Stores `data` at `href`; returns the new `ETag`.
    fn write(&mut self, href: &str, data: &str) -> Option<String> {
        let etag = self.next_etag();
        self.revision += 1;
        let revision = self.revision;
        let book = self.collection_of(href)?;
        book.items.insert(
            href.to_owned(),
            Item {
                data: data.to_owned(),
                etag: etag.clone(),
            },
        );
        book.changed_at.insert(href.to_owned(), revision);
        Some(etag)
    }

    fn remove(&mut self, href: &str) -> bool {
        self.revision += 1;
        let revision = self.revision;
        let Some(book) = self.collection_of(href) else {
            return false;
        };
        let removed = book.items.remove(href).is_some();
        book.changed_at.insert(href.to_owned(), revision);
        removed
    }

    fn item(&self, href: &str) -> Option<&Item> {
        self.collections
            .values()
            .find_map(|collection| collection.items.get(href))
    }
}

impl FakeDavServer {
    /// Starts a server on a free port of 127.0.0.1 for the user `username`, with one empty
    /// address book `contacts` ("Contacts") and one empty calendar `personal` ("Personal").
    pub async fn start(username: &str, password: &str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap_or_else(|error| panic!("binding the fake DAV server: {error}"));
        let address = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("address of the fake DAV server: {error}"));
        let server = Self {
            state: Arc::new(Mutex::new(DavState {
                username: username.to_owned(),
                password: password.to_owned(),
                sync_collection: true,
                bare_token_refusal: false,
                etag_on_put: true,
                well_known: WellKnown::Root,
                well_known_login: WellKnownLogin::Ignored,
                forward_auth: None,
                logins: Vec::new(),
                tree: Tree::Served,
                vcard_version: None,
                revision: 0,
                oldest_valid: 0,
                etags: 0,
                collections: BTreeMap::new(),
                requests: Vec::new(),
                puts: Vec::new(),
                compliance: Some(COMPLIANCE),
                calendar_addresses: Vec::new(),
                failing_deletes: 0,
                failing_put: None,
                failing_changes: BTreeMap::new(),
                refused: BTreeMap::new(),
                fetch_delay: None,
            })),
            address,
        };
        server.add_address_book("contacts", "Contacts");
        server.add_calendar("personal", "Personal", Some("#0082C9FF"), &["VEVENT"]);
        tokio::spawn(serve(listener, server.clone()));
        server
    }

    /// The server root (discovery goes through `/.well-known/carddav`).
    pub fn url(&self) -> String {
        format!("http://{}/", self.address)
    }

    /// The DAV root, as a Nextcloud user would enter it.
    pub fn dav_url(&self) -> String {
        format!("http://{}{DAV_ROOT}", self.address)
    }

    /// The DAV root's calendar URL, as some users enter it.
    pub fn calendar_home_url(&self) -> String {
        format!("http://{}{}", self.address, self.state().calendar_home())
    }

    /// Adds an address book; returns its href.
    pub fn add_address_book(&self, name: &str, display_name: &str) -> String {
        let mut state = self.state();
        let href = format!("{}{name}/", state.home());
        state.collections.insert(
            href.clone(),
            Collection {
                display_name: display_name.to_owned(),
                ..Collection::default()
            },
        );
        href
    }

    /// Adds a calendar for the `components` (e.g. `VEVENT`; none: the property is missing);
    /// returns its href.
    pub fn add_calendar(
        &self,
        name: &str,
        display_name: &str,
        color: Option<&str>,
        components: &[&str],
    ) -> String {
        let mut state = self.state();
        let href = format!("{}{name}/", state.calendar_home());
        state.collections.insert(
            href.clone(),
            Collection {
                display_name: display_name.to_owned(),
                calendar: Some(CalendarProperties {
                    color: color.map(str::to_owned),
                    components: components.iter().map(|&name| name.to_owned()).collect(),
                }),
                ..Collection::default()
            },
        );
        href
    }

    /// The href of the calendar `name` (as given to [`Self::add_calendar`]).
    pub fn calendar(&self, name: &str) -> String {
        format!("{}{name}/", self.state().calendar_home())
    }

    /// Removes an address book or calendar with its items.
    pub fn remove_collection(&self, href: &str) {
        self.state().collections.remove(href);
    }

    /// Creates or replaces an item as another client would; returns its href.
    pub fn put(&self, collection: &str, name: &str, data: &str) -> String {
        let href = format!("{collection}{name}");
        self.state()
            .write(&href, data)
            .unwrap_or_else(|| panic!("no collection {collection}"));
        href
    }

    /// Lists an item under `href` in `book` though the href lies outside it, as a hostile or
    /// broken server might (another address book, `..`, another path).
    pub fn put_foreign(&self, book: &str, href: &str, data: &str) {
        let mut state = self.state();
        let etag = state.next_etag();
        state.revision += 1;
        let revision = state.revision;
        let book = state
            .collections
            .get_mut(book)
            .unwrap_or_else(|| panic!("no collection {book}"));
        book.items.insert(
            href.to_owned(),
            Item {
                data: data.to_owned(),
                etag,
            },
        );
        book.changed_at.insert(href.to_owned(), revision);
    }

    /// From now on a multiget answers `status` for the item instead of its data.
    pub fn refuse_fetch(&self, href: &str, status: StatusCode) {
        self.state().refused.insert(href.to_owned(), status);
    }

    /// From now on every REPORT on the collection (sync, multiget) answers `status`.
    pub fn refuse_reports(&self, collection: &str, status: StatusCode) {
        self.state().refused.insert(collection.to_owned(), status);
    }

    /// Answers REPORTs on the collection normally again.
    pub fn accept_reports(&self, collection: &str) {
        self.state().refused.remove(collection);
    }

    /// Deletes an item as another client would.
    pub fn remove(&self, href: &str) {
        self.state().remove(href);
    }

    /// The stored vCard or iCalendar of an item.
    pub fn data(&self, href: &str) -> Option<String> {
        self.state().item(href).map(|item| item.data.clone())
    }

    /// The hrefs of a collection's items.
    pub fn hrefs(&self, book: &str) -> Vec<String> {
        self.state()
            .collections
            .get(book)
            .map_or_else(Vec::new, |book| book.items.keys().cloned().collect())
    }

    /// Without it, collections announce no `sync-collection` and the report fails.
    pub fn set_sync_collection(&self, supported: bool) {
        self.state().sync_collection = supported;
    }

    /// Every sync token handed out so far is refused from now on.
    pub fn invalidate_sync_tokens(&self) {
        let mut state = self.state();
        state.revision += 1;
        state.oldest_valid = state.revision;
    }

    /// With it, an invalid sync token is refused with a bare 403 (no precondition body), as
    /// some servers do.
    pub fn set_bare_token_refusal(&self, bare: bool) {
        self.state().bare_token_refusal = bare;
    }

    /// Without it, PUT answers carry no `ETag` (as when a server changed the data).
    pub fn set_etag_on_put(&self, send: bool) {
        self.state().etag_on_put = send;
    }

    /// With it, multigets hand out vCards as 3.0 unless they ask for version 4.0, converting
    /// (crudely) and setting sabre/dav's PRODID, as Nextcloud does.
    pub fn set_converts_vcards(&self, converts: bool) {
        self.state().vcard_version = converts.then_some("3.0");
    }

    /// From now on the well-known paths redirect to `location` (an absolute URL, say with
    /// `http://` for another scheme or host) instead of the DAV root.
    pub fn set_well_known_redirect(&self, location: &str) {
        self.state().well_known = WellKnown::To(location.to_owned());
    }

    /// From now on the well-known paths demand the login (401 without it), as some servers do.
    pub fn set_well_known_needs_login(&self, needs: bool) {
        self.state().well_known_login = if needs {
            WellKnownLogin::Required
        } else {
            WellKnownLogin::Ignored
        };
    }

    /// From now on well-known requests without a login are sent to `location` (a sign-on
    /// host), as a forward-auth proxy does; with the login they are answered as usual.
    pub fn set_forward_auth(&self, location: &str) {
        self.state().forward_auth = Some(location.to_owned());
    }

    /// The requests so far (as [`Self::requests`]) with whether each carried a login.
    pub fn requests_with_login(&self) -> Vec<(String, bool)> {
        let state = self.state();
        state
            .requests
            .iter()
            .cloned()
            .zip(state.logins.iter().copied())
            .collect()
    }

    /// Without it, nothing under `/remote.php/dav/` exists (404), as when a server's DAV
    /// tree is not where Nextcloud keeps it.
    pub fn set_dav_tree(&self, served: bool) {
        self.state().tree = if served { Tree::Served } else { Tree::Hidden };
    }

    /// From now on the well-known paths answer 404.
    pub fn set_well_known_missing(&self) {
        self.state().well_known = WellKnown::Missing;
    }

    /// Makes the collection read-only for the user (or writable again).
    pub fn set_read_only(&self, href: &str, read_only: bool) {
        if let Some(collection) = self.state().collections.get_mut(href) {
            collection.read_only = read_only;
        }
    }

    /// From now on every multiget takes `delay` to answer (it is in [`Self::requests`] at once).
    pub fn set_fetch_delay(&self, delay: Duration) {
        self.state().fetch_delay = Some(delay);
    }

    /// The next DELETE request is answered with 503, as if the connection broke off.
    pub fn fail_next_delete(&self) {
        self.state().failing_deletes += 1;
    }

    /// After `successes` more PUT requests, the next one is answered with 503, as if the
    /// connection broke off.
    pub fn fail_put_after(&self, successes: u32) {
        self.state().failing_put = Some(successes);
    }

    /// From now on every PUT and DELETE of the item is answered with `status`, unmade.
    pub fn fail_changes(&self, href: &str, status: StatusCode) {
        self.state()
            .failing_changes
            .insert(href.to_owned(), (status, false));
    }

    /// From now on every PUT and DELETE of the item that is made is answered with `status`
    /// all the same.
    pub fn fail_after_changes(&self, href: &str, status: StatusCode) {
        self.state()
            .failing_changes
            .insert(href.to_owned(), (status, true));
    }

    /// Takes back [`Self::fail_changes`] and [`Self::fail_after_changes`].
    pub fn accept_changes(&self, href: &str) {
        self.state().failing_changes.remove(href);
    }

    /// With it, every request is answered with 503, as by a server that is down.
    pub fn set_unavailable(&self, unavailable: bool) {
        let mut state = self.state();
        if unavailable {
            state
                .refused
                .insert(EVERYTHING.to_owned(), StatusCode::SERVICE_UNAVAILABLE);
        } else {
            state.refused.remove(EVERYTHING);
        }
    }

    /// With it, OPTIONS answers announce that the server schedules itself
    /// (`calendar-auto-schedule`, RFC 6638), as Nextcloud, iCloud or Fastmail do.
    pub fn set_auto_schedule(&self, schedules: bool) {
        self.state().compliance = Some(if schedules {
            SCHEDULING_COMPLIANCE
        } else {
            COMPLIANCE
        });
    }

    /// From now on OPTIONS requests are answered with 503, as by a server busy for a moment.
    pub fn refuse_options(&self) {
        self.state().compliance = None;
    }

    /// The user's calendar addresses (`calendar-user-address-set` of the principal), e.g.
    /// `ada@example.invalid`; none at first.
    pub fn set_calendar_addresses(&self, addresses: &[&str]) {
        self.state().calendar_addresses = addresses
            .iter()
            .map(|address| format!("mailto:{address}"))
            .collect();
    }

    /// Only this password is accepted from now on.
    pub fn set_password(&self, password: &str) {
        password.clone_into(&mut self.state().password);
    }

    /// The requests so far, as `METHOD path` (REPORTs with their report name).
    pub fn requests(&self) -> Vec<String> {
        self.state().requests.clone()
    }

    /// Every PUT so far as path and body, in order (refused ones too).
    pub fn puts(&self) -> Vec<(String, String)> {
        self.state().puts.clone()
    }

    fn state(&self) -> MutexGuard<'_, DavState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

async fn serve(listener: TcpListener, server: FakeDavServer) {
    while let Ok((stream, _)) = listener.accept().await {
        let server = server.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let server = server.clone();
                async move { Ok::<_, Infallible>(server.answer(request).await) }
            });
            // A client that goes away mid-request is no failure of the server.
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

/// What a handler needs of a request.
struct Call {
    method: Method,
    path: String,
    depth: Option<String>,
    if_match: Option<String>,
    if_none_match: Option<String>,
    body: String,
}

impl FakeDavServer {
    /// Adds the request to [`Self::requests`]; returns how long its answer takes.
    fn note_request(&self, call: &Call, with_login: bool) -> Option<Duration> {
        let mut state = self.state();
        let request = describe(call);
        let delay = state.fetch_delay.filter(|_| request.ends_with("-multiget"));
        state.requests.push(request);
        state.logins.push(with_login);
        delay
    }

    async fn answer(&self, request: Request<Incoming>) -> Response<Full<Bytes>> {
        let header = |name: &str| {
            request
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let authorization = header("authorization");
        let mut call = Call {
            method: request.method().clone(),
            path: request.uri().path().to_owned(),
            depth: header("depth"),
            if_match: header("if-match"),
            if_none_match: header("if-none-match"),
            body: String::new(),
        };
        let Ok(body) = request.into_body().collect().await else {
            return status(StatusCode::BAD_REQUEST);
        };
        call.body = String::from_utf8_lossy(&body.to_bytes()).into_owned();
        if let Some(delay) = self.note_request(&call, authorization.is_some()) {
            tokio::time::sleep(delay).await;
        }
        let mut state = self.state();
        if let Some(refused) = state.refused.get(EVERYTHING) {
            return status(*refused);
        }
        if call.path == "/.well-known/carddav" || call.path == "/.well-known/caldav" {
            if let Some(location) = &state.forward_auth
                && !authorized(&state, authorization.as_deref())
            {
                return redirect(location);
            }
            if state.well_known_login == WellKnownLogin::Required
                && !authorized(&state, authorization.as_deref())
            {
                return unauthorized();
            }
            return match &state.well_known {
                WellKnown::Root => redirect(DAV_ROOT),
                WellKnown::To(location) => redirect(location),
                WellKnown::Missing => status(StatusCode::NOT_FOUND),
            };
        }
        if !authorized(&state, authorization.as_deref()) {
            return unauthorized();
        }
        if state.tree == Tree::Hidden && call.path.starts_with(DAV_ROOT) {
            return status(StatusCode::NOT_FOUND);
        }
        route(&mut state, &call)
    }
}

fn describe(call: &Call) -> String {
    let report = if call.method.as_str() == "REPORT" {
        root_name(&call.body).map(|name| format!(" {name}"))
    } else {
        None
    };
    format!(
        "{} {}{}",
        call.method,
        call.path,
        report.unwrap_or_default()
    )
}

fn authorized(state: &DavState, header: Option<&str>) -> bool {
    let expected = STANDARD.encode(format!("{}:{}", state.username, state.password));
    header
        .and_then(|value| value.strip_prefix("Basic "))
        .is_some_and(|token| token == expected)
}

fn route(state: &mut DavState, call: &Call) -> Response<Full<Bytes>> {
    match call.method.as_str() {
        "PROPFIND" => propfind(state, call),
        "REPORT" => report(state, call),
        "PUT" => put(state, call),
        "DELETE" => delete(state, call),
        "GET" if call.path.starts_with(DAV_ROOT) => status(StatusCode::OK),
        "OPTIONS" if call.path.starts_with(DAV_ROOT) => options(state),
        _ => status(StatusCode::METHOD_NOT_ALLOWED),
    }
}

fn propfind(state: &DavState, call: &Call) -> Response<Full<Bytes>> {
    let wanted = requested_properties(&call.body);
    let asks = |name: &str| wanted.iter().any(|property| property == name);
    if !call.path.starts_with(DAV_ROOT) {
        return status(StatusCode::NOT_FOUND);
    }
    if asks("current-user-principal") {
        let property = format!(
            "<d:current-user-principal><d:href>{}</d:href></d:current-user-principal>",
            state.principal()
        );
        return multistatus(&found(&call.path, &property));
    }
    if call.path == state.principal() {
        return principal_properties(state, &call.path, &asks);
    }
    let depth_one = call.depth.as_deref() == Some("1");
    if depth_one && (call.path == state.home() || call.path == state.calendar_home()) {
        return multistatus(&home_listing(state, &call.path));
    }
    match state.collections.get(&call.path) {
        Some(collection) if depth_one => multistatus(&collection_listing(&call.path, collection)),
        Some(collection) if asks("supported-calendar-component-set") => {
            match &collection.calendar {
                Some(calendar) => multistatus(&components(&call.path, calendar)),
                None => status(StatusCode::NOT_FOUND),
            }
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

fn principal_properties(
    state: &DavState,
    path: &str,
    asks: &dyn Fn(&str) -> bool,
) -> Response<Full<Bytes>> {
    let mut properties = String::new();
    if asks("addressbook-home-set") {
        let _ = write!(
            properties,
            "<card:addressbook-home-set><d:href>{}</d:href></card:addressbook-home-set>",
            state.home()
        );
    }
    if asks("calendar-home-set") {
        let _ = write!(
            properties,
            "<cal:calendar-home-set><d:href>{}</d:href></cal:calendar-home-set>",
            state.calendar_home()
        );
    }
    if asks("calendar-user-address-set") {
        properties.push_str("<cal:calendar-user-address-set>");
        for address in &state.calendar_addresses {
            let _ = write!(properties, "<d:href>{}</d:href>", escape(address));
        }
        properties.push_str("</cal:calendar-user-address-set>");
    }
    if properties.is_empty() {
        return status(StatusCode::NOT_FOUND);
    }
    multistatus(&found(path, &properties))
}

/// The `supported-calendar-component-set` of a calendar; a 404 propstat without one.
fn components(href: &str, calendar: &CalendarProperties) -> String {
    if calendar.components.is_empty() {
        return format!(
            "<d:response><d:href>{}</d:href><d:propstat><d:prop>\
             <cal:supported-calendar-component-set/></d:prop>\
             <d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>",
            escape(href)
        );
    }
    let mut set = String::from("<cal:supported-calendar-component-set>");
    for component in &calendar.components {
        let _ = write!(set, "<cal:comp name=\"{}\"/>", escape(component));
    }
    set.push_str("</cal:supported-calendar-component-set>");
    found(href, &set)
}

/// The collections of the address book home or the calendar home.
fn home_listing(state: &DavState, home: &str) -> String {
    let reports = if state.sync_collection {
        "<d:supported-report-set><d:supported-report><d:report><d:sync-collection/></d:report>\
         </d:supported-report></d:supported-report-set>"
    } else {
        "<d:supported-report-set/>"
    };
    let mut listing = found(home, "<d:resourcetype><d:collection/></d:resourcetype>");
    let inside = state
        .collections
        .iter()
        .filter(|(href, _)| href.starts_with(home));
    for (href, collection) in inside {
        let color = collection
            .calendar
            .as_ref()
            .and_then(|calendar| calendar.color.as_deref())
            .map_or_else(String::new, |color| {
                format!("<x:calendar-color>{}</x:calendar-color>", escape(color))
            });
        let write = if collection.read_only {
            ""
        } else {
            "<d:privilege><d:write/></d:privilege>"
        };
        let properties = format!(
            "<d:resourcetype><d:collection/>{}</d:resourcetype>\
             <d:displayname>{}</d:displayname>{color}{reports}\
             <d:current-user-privilege-set><d:privilege><d:read/></d:privilege>{write}\
             </d:current-user-privilege-set>",
            resource_type(collection),
            escape(&collection.display_name)
        );
        listing.push_str(&found(href, &properties));
    }
    listing
}

fn resource_type(collection: &Collection) -> &'static str {
    if collection.calendar.is_some() {
        "<cal:calendar/>"
    } else {
        "<card:addressbook/>"
    }
}

fn collection_listing(href: &str, collection: &Collection) -> String {
    let mut listing = found(
        href,
        &format!(
            "<d:resourcetype><d:collection/>{}</d:resourcetype>",
            resource_type(collection)
        ),
    );
    let content_type = if collection.calendar.is_some() {
        "text/calendar; charset=utf-8"
    } else {
        "text/vcard; charset=utf-8"
    };
    for (item_href, item) in &collection.items {
        let properties = format!(
            "<d:resourcetype/><d:getcontenttype>{content_type}</d:getcontenttype>\
             <d:getetag>{}</d:getetag>",
            escape(&item.etag)
        );
        listing.push_str(&found(item_href, &properties));
    }
    listing
}

fn report(state: &DavState, call: &Call) -> Response<Full<Bytes>> {
    let Some(book) = state.collections.get(&call.path) else {
        return status(StatusCode::NOT_FOUND);
    };
    if let Some(refused) = state.refused.get(&call.path) {
        return status(*refused);
    }
    match root_name(&call.body).as_deref() {
        Some("sync-collection") if state.sync_collection => sync_report(state, book, &call.body),
        Some("addressbook-multiget") if book.calendar.is_none() => {
            multiget(state, book, &call.body)
        }
        Some("calendar-multiget") if book.calendar.is_some() => multiget(state, book, &call.body),
        _ => status(StatusCode::NOT_IMPLEMENTED),
    }
}

fn sync_report(state: &DavState, book: &Collection, body: &str) -> Response<Full<Bytes>> {
    let token = element_texts(body, "sync-token")
        .into_iter()
        .next()
        .unwrap_or_default();
    let since = if token.is_empty() {
        None
    } else {
        match token
            .strip_prefix(TOKEN_PREFIX)
            .and_then(|revision| revision.parse::<u64>().ok())
        {
            Some(revision) if revision >= state.oldest_valid && revision <= state.revision => {
                Some(revision)
            }
            _ if state.bare_token_refusal => return status(StatusCode::FORBIDDEN),
            _ => return invalid_sync_token(),
        }
    };
    let mut responses = String::new();
    for (href, changed_at) in &book.changed_at {
        if since.is_some_and(|since| *changed_at <= since) {
            continue;
        }
        match book.items.get(href) {
            Some(item) => {
                let etag = format!("<d:getetag>{}</d:getetag>", escape(&item.etag));
                responses.push_str(&found(href, &etag));
            }
            // A first sync lists only what exists.
            None if since.is_some() => {
                let _ = write!(
                    responses,
                    "<d:response><d:href>{}</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>",
                    escape(href)
                );
            }
            None => {}
        }
    }
    let _ = write!(
        responses,
        "<d:sync-token>{TOKEN_PREFIX}{}</d:sync-token>",
        state.revision
    );
    multistatus(&responses)
}

fn multiget(state: &DavState, book: &Collection, body: &str) -> Response<Full<Bytes>> {
    let mut responses = String::new();
    for href in element_texts(body, "href") {
        if let Some(refused) = state.refused.get(&href) {
            let _ = write!(
                responses,
                "<d:response><d:href>{}</d:href><d:status>HTTP/1.1 {refused}</d:status></d:response>",
                escape(&href)
            );
            continue;
        }
        match book.items.get(&href) {
            Some(item) => {
                let data = if book.calendar.is_some() {
                    "cal:calendar-data"
                } else {
                    "card:address-data"
                };
                let text = match state.vcard_version {
                    Some(version) if book.calendar.is_none() => {
                        let asked = body.contains("version=\"4.0\"");
                        converted(&item.data, if asked { "4.0" } else { version })
                    }
                    _ => item.data.clone(),
                };
                let properties = format!(
                    "<d:getetag>{}</d:getetag><{data}>{}</{data}>",
                    escape(&item.etag),
                    escape(&text)
                );
                responses.push_str(&found(&href, &properties));
            }
            None => {
                let _ = write!(
                    responses,
                    "<d:response><d:href>{}</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>",
                    escape(&href)
                );
            }
        }
    }
    multistatus(&responses)
}

/// The vCard `data` as `version`; converted (crudely: the version and sabre/dav's PRODID) if
/// it is stored as another.
fn converted(data: &str, version: &str) -> String {
    let stored = format!("VERSION:{version}");
    if data.lines().any(|line| line.trim_end() == stored) {
        return data.to_owned();
    }
    let mut text = String::new();
    for line in data.split_inclusive('\n') {
        if line.starts_with("PRODID:") || line.starts_with("KIND:") {
            continue;
        }
        if line.starts_with("VERSION:") {
            let _ = write!(
                text,
                "{stored}\r\nPRODID:-//Sabre//Sabre VObject 4.5.6//EN\r\n"
            );
        } else {
            text.push_str(line);
        }
    }
    text
}

fn put(state: &mut DavState, call: &Call) -> Response<Full<Bytes>> {
    state.puts.push((call.path.clone(), call.body.clone()));
    match state.failing_put {
        Some(0) => {
            state.failing_put = None;
            return status(StatusCode::SERVICE_UNAVAILABLE);
        }
        Some(left) => state.failing_put = Some(left - 1),
        None => {}
    }
    let failing = state.failing_changes.get(&call.path).copied();
    if let Some((code, false)) = failing {
        return status(code);
    }
    match state.collection_of(&call.path) {
        None => return status(StatusCode::CONFLICT),
        Some(collection) if collection.read_only => return status(StatusCode::FORBIDDEN),
        Some(_) => {}
    }
    let current = state.item(&call.path).map(|item| item.etag.clone());
    if let Some(refused) = precondition(current.as_deref(), call) {
        return refused;
    }
    let Some(etag) = state.write(&call.path, &call.body) else {
        return status(StatusCode::CONFLICT);
    };
    if let Some((code, true)) = failing {
        return status(code);
    }
    let code = if current.is_some() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    };
    let mut response = status(code);
    if state.etag_on_put
        && let Ok(value) = etag.parse()
    {
        response.headers_mut().insert(http::header::ETAG, value);
    }
    response
}

fn delete(state: &mut DavState, call: &Call) -> Response<Full<Bytes>> {
    if state.failing_deletes > 0 {
        state.failing_deletes -= 1;
        return status(StatusCode::SERVICE_UNAVAILABLE);
    }
    let failing = state.failing_changes.get(&call.path).copied();
    if let Some((code, false)) = failing {
        return status(code);
    }
    if state
        .collection_of(&call.path)
        .is_some_and(|collection| collection.read_only)
    {
        return status(StatusCode::FORBIDDEN);
    }
    let Some(current) = state.item(&call.path).map(|item| item.etag.clone()) else {
        return status(StatusCode::NOT_FOUND);
    };
    if let Some(refused) = precondition(Some(&current), call) {
        return refused;
    }
    state.remove(&call.path);
    status(failing.map_or(StatusCode::NO_CONTENT, |(code, _)| code))
}

/// 412 if `If-Match` or `If-None-Match: *` does not hold for an item at `current`.
fn precondition(current: Option<&str>, call: &Call) -> Option<Response<Full<Bytes>>> {
    let matches = match (&call.if_match, &call.if_none_match) {
        (Some(expected), _) => current == Some(expected.as_str()),
        (None, Some(any)) if any == "*" => current.is_none(),
        _ => true,
    };
    (!matches).then(precondition_failed)
}

/// A 412 as Nextcloud (sabre/dav) sends it: with an error body whose first element is not a
/// DAV precondition but sabre's `exception`.
fn precondition_failed() -> Response<Full<Bytes>> {
    let body = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
        <d:error xmlns:d=\"DAV:\" xmlns:s=\"http://sabredav.org/ns\">\
        <s:exception>Sabre\\DAV\\Exception\\PreconditionFailed</s:exception>\
        <s:message>An If-Match header was specified, but none of the specified ETags matched.\
        </s:message><s:header>If-Match</s:header></d:error>";
    xml(StatusCode::PRECONDITION_FAILED, body.to_owned())
}

fn found(href: &str, properties: &str) -> String {
    format!(
        "<d:response><d:href>{}</d:href><d:propstat><d:prop>{properties}</d:prop>\
         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
        escape(href)
    )
}

fn multistatus(responses: &str) -> Response<Full<Bytes>> {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <d:multistatus xmlns:d=\"DAV:\" xmlns:card=\"urn:ietf:params:xml:ns:carddav\" \
         xmlns:cal=\"urn:ietf:params:xml:ns:caldav\" xmlns:x=\"http://apple.com/ns/ical/\">\
         {responses}</d:multistatus>"
    );
    xml(StatusCode::MULTI_STATUS, body)
}

/// A 403 for an invalid sync token as Nextcloud (sabre/dav) sends it: the `valid-sync-token`
/// precondition comes after sabre's `exception` and `message` elements.
fn invalid_sync_token() -> Response<Full<Bytes>> {
    xml(
        StatusCode::FORBIDDEN,
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <d:error xmlns:d=\"DAV:\" xmlns:s=\"http://sabredav.org/ns\">\
         <s:exception>Sabre\\DAV\\Exception\\InvalidSyncToken</s:exception>\
         <s:message>Invalid or unknown sync token</s:message><d:valid-sync-token/></d:error>"
            .to_owned(),
    )
}

fn xml(code: StatusCode, body: String) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = code;
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    response
}

fn status(code: StatusCode) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = code;
    response
}

/// The compliance classes of the server (RFC 4918, 10.1; RFC 4791, 5.1).
const COMPLIANCE: &str = "1, 3, access-control, addressbook, calendar-access";
/// Those of a server that schedules itself (RFC 6638, 2.1).
const SCHEDULING_COMPLIANCE: &str =
    "1, 3, access-control, addressbook, calendar-access, calendar-auto-schedule";

fn options(state: &DavState) -> Response<Full<Bytes>> {
    let Some(compliance) = state.compliance else {
        return status(StatusCode::SERVICE_UNAVAILABLE);
    };
    let mut response = status(StatusCode::OK);
    response
        .headers_mut()
        .insert("dav", http::HeaderValue::from_static(compliance));
    response
}

fn redirect(location: &str) -> Response<Full<Bytes>> {
    let mut response = status(StatusCode::MOVED_PERMANENTLY);
    if let Ok(value) = location.parse() {
        response.headers_mut().insert(http::header::LOCATION, value);
    }
    response
}

fn unauthorized() -> Response<Full<Bytes>> {
    let mut response = status(StatusCode::UNAUTHORIZED);
    response.headers_mut().insert(
        http::header::WWW_AUTHENTICATE,
        http::HeaderValue::from_static("Basic realm=\"fake\""),
    );
    response
}

fn root_name(body: &str) -> Option<String> {
    let document = roxmltree::Document::parse(body).ok()?;
    Some(document.root_element().tag_name().name().to_owned())
}

/// The local names of the properties a PROPFIND asks for.
fn requested_properties(body: &str) -> Vec<String> {
    let Ok(document) = roxmltree::Document::parse(body) else {
        return Vec::new();
    };
    document
        .descendants()
        .filter(|node| node.tag_name().name() == "prop")
        .flat_map(|prop| prop.children().filter(roxmltree::Node::is_element))
        .map(|property| property.tag_name().name().to_owned())
        .collect()
}

/// The texts of every element with this local name.
fn element_texts(body: &str, name: &str) -> Vec<String> {
    let Ok(document) = roxmltree::Document::parse(body) else {
        return Vec::new();
    };
    document
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == name)
        .map(|node| node.text().unwrap_or_default().trim().to_owned())
        .collect()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
