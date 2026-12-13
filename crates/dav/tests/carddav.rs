//! The CardDAV backend through libdav against the in-process fake server: discovery, sync with
//! and without `sync-collection`, invalid tokens, and changes guarded by `ETag`s.

use hermod_core::collections::{BackendError, Changes, CollectionBackend, ItemVersion};
use hermod_core::contacts::ContactsBackend;
use hermod_dav::fake::FakeDavServer;
use hermod_dav::{CardDavBackend, Credentials, Transport};

fn credentials(password: &str) -> Credentials {
    Credentials {
        username: "ada".to_owned(),
        password: password.to_owned(),
    }
}

fn vcard(uid: &str, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{email}\r\nEND:VCARD\r\n"
    )
}

fn backend(url: &str) -> CardDavBackend {
    CardDavBackend::new(url, &credentials("secret"), Transport::PlainLoopback).expect("backend")
}

fn sorted_ids(items: &[ItemVersion]) -> Vec<String> {
    let mut ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn discovery_from_the_server_root_follows_the_well_known_redirect() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.add_address_book("work", "Work & Clients");
    let mut backend = backend(&server.url());
    let books = backend.address_books().await.expect("address books");
    let names: Vec<Option<String>> = books.iter().map(|book| book.display_name.clone()).collect();
    assert_eq!(
        names,
        vec![
            Some("Contacts".to_owned()),
            Some("Work & Clients".to_owned())
        ]
    );
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request == "GET /.well-known/carddav"),
        "{:?}",
        server.requests()
    );
}

/// The GET requests of the discovery with whether they carried the login.
fn gets(server: &FakeDavServer) -> Vec<(String, bool)> {
    server
        .requests_with_login()
        .into_iter()
        .filter(|(request, _)| request.starts_with("GET "))
        .collect()
}

#[tokio::test]
async fn the_well_known_hop_goes_without_the_login_and_the_next_one_gets_it_when_asked() {
    let server = FakeDavServer::start("ada", "secret").await;
    let mut backend = backend(&server.url());
    assert_eq!(backend.address_books().await.expect("books").len(), 1);
    // Hop 0 (the redirect) is anonymous; hop 1 answers 401 and is asked again with the login.
    assert_eq!(
        gets(&server),
        [
            ("GET /.well-known/carddav".to_owned(), false),
            ("GET /remote.php/dav/".to_owned(), false),
            ("GET /remote.php/dav/".to_owned(), true),
        ]
    );
}

#[tokio::test]
async fn a_server_that_wants_the_login_at_the_well_known_path_gets_it_there() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_well_known_needs_login(true);
    let mut backend = backend(&server.url());
    assert_eq!(backend.address_books().await.expect("books").len(), 1);
    let gets = gets(&server);
    assert_eq!(
        gets[..2],
        [
            ("GET /.well-known/carddav".to_owned(), false),
            ("GET /.well-known/carddav".to_owned(), true),
        ]
    );
}

#[tokio::test]
async fn a_redirect_to_another_host_is_reported_when_nothing_else_finds_the_account() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_dav_tree(false);
    server.set_well_known_redirect("https://dav.other.example/remote.php/dav/");
    let mut backend = backend(&server.url());
    let error = backend.address_books().await.expect_err("refused");
    assert_eq!(
        error,
        BackendError::Redirected {
            from: "127.0.0.1".to_owned(),
            to: "https://dav.other.example/remote.php/dav/".to_owned(),
        }
    );
    assert!(error.to_string().contains("dav.other.example"), "{error}");
    // Only the well-known path of the entered host was asked, anonymously and then, as a
    // forward-auth proxy may redirect anonymous requests elsewhere, once with the login.
    let asked: Vec<_> = gets(&server)
        .into_iter()
        .filter(|(request, _)| request.contains("well-known"))
        .collect();
    assert_eq!(
        asked,
        [
            ("GET /.well-known/carddav".to_owned(), false),
            ("GET /.well-known/carddav".to_owned(), true),
        ]
    );
}

#[tokio::test]
async fn a_protocol_relative_redirect_is_another_host_not_a_path() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_dav_tree(false);
    server.set_well_known_redirect("//dav.other.example/remote.php/dav/");
    let mut backend = backend(&server.url());
    let error = backend.address_books().await.expect_err("refused");
    // The fake speaks plain http, so the host is refused as not https.
    assert!(matches!(error, BackendError::Configuration(_)), "{error:?}");
    assert!(error.to_string().contains("dav.other.example"), "{error}");
}

#[tokio::test]
async fn a_redirect_that_cannot_be_followed_does_not_stop_the_dav_root_fallback() {
    for target in [
        "https://dav.other.example/remote.php/dav/",
        "http://localhost/remote.php/dav/",
    ] {
        let server = FakeDavServer::start("ada", "secret").await;
        server.set_well_known_redirect(target);
        let mut backend = backend(&server.url());
        assert_eq!(backend.address_books().await.expect("books").len(), 1);
    }
}

#[tokio::test]
async fn a_redirect_without_a_location_or_in_a_circle_ends_in_the_fallback_or_an_error() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_well_known_redirect("/.well-known/carddav");
    let mut first = backend(&server.url());
    // The DAV root is there: found through the fallback after the redirects ran out.
    assert_eq!(first.address_books().await.expect("books").len(), 1);
    let circle = gets(&server)
        .iter()
        .filter(|(path, _)| path == "GET /.well-known/carddav")
        .count();
    assert_eq!(
        circle, 6,
        "five redirects followed, then the sixth answer refused"
    );

    let server = FakeDavServer::start("ada", "secret").await;
    server.set_dav_tree(false);
    server.set_well_known_redirect("/.well-known/carddav");
    let mut backend = backend(&server.url());
    let error = backend.address_books().await.expect_err("circle");
    assert!(error.to_string().contains("too many redirects"), "{error}");
}

#[tokio::test]
async fn a_forward_auth_redirect_is_asked_again_with_the_login_whoever_the_target_is() {
    for trust in [
        (|_: &str, _: &str| false) as fn(&str, &str) -> bool,
        |_: &str, _: &str| true,
    ] {
        let server = FakeDavServer::start("ada", "secret").await;
        // Anonymous requests go to a sign-on server (another port of this computer), which
        // must get nothing: the login makes the first server answer itself.
        let sign_on = FakeDavServer::start("sso", "sso").await;
        server.set_forward_auth(&sign_on.url());
        let mut backend = backend(&server.url()).trusting_redirects(trust);
        assert_eq!(backend.address_books().await.expect("books").len(), 1);
        assert_eq!(sign_on.requests(), Vec::<String>::new());
        let well_known: Vec<(String, bool)> = gets(&server)
            .into_iter()
            .filter(|(request, _)| request.contains("well-known"))
            .collect();
        assert_eq!(
            well_known,
            [
                ("GET /.well-known/carddav".to_owned(), false),
                ("GET /.well-known/carddav".to_owned(), true),
            ]
        );
        assert!(
            server
                .requests()
                .iter()
                .any(|request| request.starts_with("PROPFIND /remote.php/dav")),
            "{:?}",
            server.requests()
        );
    }
}

#[tokio::test]
async fn another_port_of_the_same_host_is_asked_again_with_the_login_and_never_followed() {
    // The second server is the same host on another port: the login goes to it never.
    let server = FakeDavServer::start("ada", "secret").await;
    let other_port = FakeDavServer::start("ada", "secret").await;
    server.set_well_known_redirect(&other_port.dav_url());
    server.set_dav_tree(false);
    let mut backend = backend(&server.url()).trusting_redirects(|_, _| true);
    let error = backend.address_books().await.expect_err("not followed");
    assert!(matches!(error, BackendError::Configuration(_)), "{error:?}");
    assert_eq!(other_port.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn a_redirect_with_a_user_name_in_it_is_refused() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_dav_tree(false);
    server.set_well_known_redirect("https://dav.other.example@evil.example/dav/");
    let mut backend = backend(&server.url()).trusting_redirects(|_, _| true);
    let error = backend.address_books().await.expect_err("refused");
    assert!(error.to_string().contains("user name"), "{error}");
}

#[tokio::test]
async fn a_redirect_to_loopback_http_still_works() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_well_known_redirect(&server.dav_url());
    let mut backend = backend(&server.url());
    assert_eq!(backend.address_books().await.expect("books").len(), 1);
}

#[tokio::test]
async fn a_relative_location_is_resolved_against_the_well_known_path() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_well_known_redirect("../remote.php/dav/");
    let mut backend = backend(&server.url());
    assert_eq!(backend.address_books().await.expect("books").len(), 1);
    assert!(
        gets(&server)
            .iter()
            .any(|(request, _)| request == "GET /remote.php/dav/"),
        "{:?}",
        gets(&server)
    );
}

#[tokio::test]
async fn nextcloud_s_dav_root_is_tried_when_the_well_known_path_is_missing() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_well_known_missing();
    let mut backend = backend(&server.url());
    assert_eq!(backend.address_books().await.expect("books").len(), 1);
}

#[tokio::test]
async fn the_dav_root_under_the_url_s_folder_is_tried_before_the_server_root() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_well_known_missing();
    let mut backend = backend(&format!("{}nextcloud", server.url()));
    assert_eq!(backend.address_books().await.expect("books").len(), 1);
    let propfinds: Vec<String> = server
        .requests()
        .into_iter()
        .filter(|request| request.starts_with("PROPFIND /nextcloud"))
        .collect();
    assert!(
        propfinds
            .iter()
            .any(|request| request.contains("/nextcloud/remote.php/dav/")),
        "{propfinds:?}"
    );
}

#[tokio::test]
async fn a_bare_host_name_is_an_https_address() {
    let tls = |url: &str| CardDavBackend::new(url, &credentials("secret"), Transport::Tls);
    assert!(tls("cloud.example.org").is_ok());
    assert!(tls(" cloud.example.org:8443 ").is_ok());
    assert!(tls("https://cloud.example.org").is_ok());
}

#[tokio::test]
async fn an_explicit_http_address_is_refused_for_other_computers() {
    for transport in [Transport::Tls, Transport::PlainLoopback] {
        let result = CardDavBackend::new(
            "http://cloud.example.org",
            &credentials("secret"),
            transport,
        );
        assert!(
            matches!(result, Err(BackendError::Configuration(_))),
            "{transport:?}"
        );
    }
}

#[tokio::test]
async fn a_wrong_password_is_reported_as_such() {
    let server = FakeDavServer::start("ada", "secret").await;
    let mut backend = CardDavBackend::new(
        &server.dav_url(),
        &credentials("wrong"),
        Transport::PlainLoopback,
    )
    .expect("backend");
    assert_eq!(
        backend.address_books().await,
        Err(BackendError::Unauthorized)
    );
}

#[tokio::test]
async fn plain_http_is_refused_without_the_loopback_allowance() {
    let server = FakeDavServer::start("ada", "secret").await;
    assert!(matches!(
        CardDavBackend::new(&server.dav_url(), &credentials("secret"), Transport::Tls),
        Err(BackendError::Configuration(_))
    ));
}

#[tokio::test]
async fn sync_collection_lists_everything_first_then_only_changes() {
    let server = FakeDavServer::start("ada", "secret").await;
    let book = backend(&server.dav_url())
        .address_books()
        .await
        .expect("address books")[0]
        .id
        .clone();
    let ann = server.put(
        &book,
        "ann.vcf",
        &vcard("ann", "Ann", "ann@example.invalid"),
    );
    let bob = server.put(
        &book,
        "bob.vcf",
        &vcard("bob", "Bob", "bob@example.invalid"),
    );
    let mut backend = backend(&server.dav_url());
    backend.address_books().await.expect("address books");

    let first = backend.changes(&book, None).await.expect("first sync");
    let Changes::Complete(all) = &first.changes else {
        panic!("a first sync lists everything: {first:?}");
    };
    assert_eq!(sorted_ids(all), vec![ann.clone(), bob.clone()]);
    let token = first.token.expect("a sync token");

    server.put(
        &book,
        "ann.vcf",
        &vcard("ann", "Ann B.", "ann@example.invalid"),
    );
    server.remove(&bob);
    let carl = server.put(
        &book,
        "carl.vcf",
        &vcard("carl", "Carl", "carl@example.invalid"),
    );
    let next = backend.changes(&book, Some(&token)).await.expect("delta");
    let Changes::Delta { changed, deleted } = &next.changes else {
        panic!("a delta: {next:?}");
    };
    assert_eq!(sorted_ids(changed), vec![ann.clone(), carl.clone()]);
    assert_eq!(deleted, &vec![bob]);

    let fetched = backend
        .fetch(&book, &[ann.clone(), "/gone.vcf".to_owned()])
        .await
        .expect("fetch");
    assert_eq!(fetched.len(), 1);
    assert!(
        fetched[0].data.contains("FN:Ann B.\r\n"),
        "{}",
        fetched[0].data
    );
    assert_eq!(fetched[0].id, ann);
}

#[tokio::test]
async fn an_invalidated_token_is_reported_so_the_caller_starts_over() {
    let server = FakeDavServer::start("ada", "secret").await;
    let mut backend = backend(&server.dav_url());
    let book = backend.address_books().await.expect("books")[0].id.clone();
    let token = backend
        .changes(&book, None)
        .await
        .expect("first sync")
        .token
        .expect("token");
    server.invalidate_sync_tokens();
    assert_eq!(
        backend.changes(&book, Some(&token)).await,
        Err(BackendError::InvalidSyncToken)
    );
    assert!(backend.changes(&book, None).await.is_ok());
}

#[tokio::test]
async fn a_bare_refusal_of_a_token_is_taken_as_an_invalid_token() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_bare_token_refusal(true);
    let mut backend = backend(&server.dav_url());
    let book = backend.address_books().await.expect("books")[0].id.clone();
    let token = backend
        .changes(&book, None)
        .await
        .expect("first sync")
        .token
        .expect("token");
    server.invalidate_sync_tokens();
    assert_eq!(
        backend.changes(&book, Some(&token)).await,
        Err(BackendError::InvalidSyncToken)
    );
    let again = backend.changes(&book, None).await.expect("full sync");
    assert!(matches!(again.changes, Changes::Complete(_)), "{again:?}");
}

#[tokio::test]
async fn without_sync_collection_every_etag_is_listed() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_sync_collection(false);
    let mut backend = backend(&server.dav_url());
    let book = backend.address_books().await.expect("books")[0].id.clone();
    let ann = server.put(
        &book,
        "ann.vcf",
        &vcard("ann", "Ann", "ann@example.invalid"),
    );
    let set = backend.changes(&book, None).await.expect("listing");
    assert_eq!(set.token, None);
    let Changes::Complete(items) = set.changes else {
        panic!("a complete listing");
    };
    assert_eq!(sorted_ids(&items), vec![ann]);
    assert!(items[0].version.starts_with("\"etag-"), "{items:?}");
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.ends_with("sync-collection")),
        "{:?}",
        server.requests()
    );
}

#[tokio::test]
async fn changes_based_on_an_old_version_are_refused() {
    let server = FakeDavServer::start("ada", "secret").await;
    let mut backend = backend(&server.dav_url());
    let book = backend.address_books().await.expect("books")[0].id.clone();
    let created = backend
        .create(
            &book,
            "urn:uuid:dee",
            &vcard("urn:uuid:dee", "Dee", "dee@example.invalid"),
        )
        .await
        .expect("create");
    assert!(created.id.ends_with("/urn-uuid-dee.vcf"), "{}", created.id);
    assert_eq!(
        backend
            .create(&book, "urn:uuid:dee", &vcard("x", "X", "x@example.invalid"))
            .await,
        Err(BackendError::Conflict)
    );

    // Someone else changes it: the old version no longer updates or deletes it.
    server.put(
        &book,
        "urn-uuid-dee.vcf",
        &vcard("urn:uuid:dee", "Dee (theirs)", "dee@example.invalid"),
    );
    let stale = ItemVersion {
        id: created.id.clone(),
        version: created.version.clone(),
    };
    let mine = vcard("urn:uuid:dee", "Dee (mine)", "dee@example.invalid");
    assert_eq!(
        backend.update(&book, &stale, &mine).await,
        Err(BackendError::Conflict)
    );
    assert_eq!(
        backend.delete(&book, &stale).await,
        Err(BackendError::Conflict)
    );
    assert!(server.data(&created.id).expect("kept").contains("theirs"));
}

#[tokio::test]
async fn changes_based_on_the_current_version_go_through() {
    let server = FakeDavServer::start("ada", "secret").await;
    let mut backend = backend(&server.dav_url());
    let book = backend.address_books().await.expect("books")[0].id.clone();
    let href = server.put(
        &book,
        "dee.vcf",
        &vcard("dee", "Dee", "dee@example.invalid"),
    );
    let current = backend
        .fetch(&book, std::slice::from_ref(&href))
        .await
        .expect("fetch")[0]
        .clone();
    // Without an ETag in the answer, the item is fetched again.
    server.set_etag_on_put(false);
    let current = ItemVersion {
        id: current.id,
        version: current.version,
    };
    let mine = vcard("dee", "Dee (mine)", "dee@example.invalid");
    let updated = backend
        .update(&book, &current, &mine)
        .await
        .expect("update");
    assert!(updated.data.contains("Dee (mine)"));
    assert_ne!(updated.version, current.version);
    let latest = ItemVersion {
        id: updated.id,
        version: updated.version,
    };
    backend.delete(&book, &latest).await.expect("delete");
    assert_eq!(server.hrefs(&book), Vec::<String>::new());
    assert_eq!(
        backend.delete(&book, &latest).await,
        Err(BackendError::NotFound)
    );
}

#[tokio::test]
async fn items_listed_outside_the_address_book_are_ignored() {
    let server = FakeDavServer::start("ada", "secret").await;
    let work = server.add_address_book("work", "Work");
    let mut backend = backend(&server.dav_url());
    let books = backend.address_books().await.expect("address books");
    let book = books
        .iter()
        .find(|book| book.id != work)
        .expect("contacts")
        .id
        .clone();
    let ann = server.put(
        &book,
        "ann.vcf",
        &vcard("ann", "Ann", "ann@example.invalid"),
    );
    let hostile = [
        format!("{work}boss.vcf"),
        format!("{book}../work/boss.vcf"),
        format!("{book}nested/boss.vcf"),
        "/elsewhere/boss.vcf".to_owned(),
    ];
    for href in &hostile {
        server.put_foreign(&book, href, &vcard("boss", "Boss", "boss@example.invalid"));
    }

    for sync_collection in [true, false] {
        server.set_sync_collection(sync_collection);
        let set = backend.changes(&book, None).await.expect("changes");
        let Changes::Complete(all) = &set.changes else {
            panic!("everything is listed: {set:?}");
        };
        assert_eq!(sorted_ids(all), vec![ann.clone()], "{sync_collection}");
    }
    let fetched = backend.fetch(&book, &hostile).await.expect("fetch");
    assert!(fetched.is_empty(), "{fetched:?}");
}

#[tokio::test]
async fn an_item_the_server_fails_to_deliver_is_no_deleted_item() {
    let server = FakeDavServer::start("ada", "secret").await;
    let mut backend = backend(&server.dav_url());
    let book = backend.address_books().await.expect("address books")[0]
        .id
        .clone();
    let ann = server.put(
        &book,
        "ann.vcf",
        &vcard("ann", "Ann", "ann@example.invalid"),
    );
    let gone = format!("{book}gone.vcf");

    server.refuse_fetch(&ann, http::StatusCode::SERVICE_UNAVAILABLE);
    let error = backend
        .fetch(&book, &[ann.clone(), gone.clone()])
        .await
        .expect_err("a failed item fails the fetch");
    assert!(error.is_transient(), "{error:?}");

    server.refuse_fetch(&ann, http::StatusCode::GONE);
    let fetched = backend.fetch(&book, &[ann, gone]).await.expect("fetch");
    assert!(fetched.is_empty(), "{fetched:?}");
}

#[tokio::test]
async fn a_read_only_address_book_is_reported_and_refuses_changes() {
    let server = FakeDavServer::start("ada", "secret").await;
    let shared = server.add_address_book("shared", "Company directory");
    server.set_read_only(&shared, true);
    let href = server.put(&shared, "a.vcf", &vcard("a", "Ada", "ada@example.invalid"));
    let mut backend = backend(&server.dav_url());
    let books = backend.address_books().await.expect("books");
    let read_only: Vec<(Option<&str>, bool)> = books
        .iter()
        .map(|book| (book.display_name.as_deref(), book.read_only))
        .collect();
    assert_eq!(
        read_only,
        vec![(Some("Contacts"), false), (Some("Company directory"), true)]
    );
    let current = ItemVersion {
        id: href.clone(),
        version: "\"etag-1\"".to_owned(),
    };
    assert!(matches!(
        backend.delete(&shared, &current).await,
        Err(BackendError::Server(_))
    ));
    assert!(server.data(&href).is_some());
}

#[tokio::test]
async fn a_server_that_is_down_is_a_transient_failure() {
    let server = FakeDavServer::start("ada", "secret").await;
    let mut backend = backend(&server.dav_url());
    let books = backend.address_books().await.expect("books");
    server.set_unavailable(true);
    let failure = backend
        .create(&books[0].id, "a", &vcard("a", "Ada", "ada@example.invalid"))
        .await
        .expect_err("down");
    assert!(failure.is_transient(), "{failure:?}");
}

#[tokio::test]
async fn cards_converted_to_vcard_3_are_fetched_again_as_stored_in_one_report() {
    let server = FakeDavServer::start("ada", "secret").await;
    server.set_converts_vcards(true);
    let mut backend = backend(&server.dav_url());
    let book = backend.address_books().await.expect("address books")[0]
        .id
        .clone();
    let four =
        "BEGIN:VCARD\r\nVERSION:4.0\r\nKIND:individual\r\nUID:four\r\nFN:Four\r\nEND:VCARD\r\n";
    let sabre = "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Sabre//Sabre VObject 4.5.6//EN\r\n\
        UID:sabre\r\nFN:Sabre\r\nEND:VCARD\r\n";
    let plain = vcard("plain", "Plain", "plain@example.invalid");
    let hrefs: Vec<String> = [("a.vcf", four), ("b.vcf", sabre), ("c.vcf", plain.as_str())]
        .iter()
        .map(|(name, data)| server.put(&book, name, data))
        .collect();
    let multigets = || {
        server
            .requests()
            .iter()
            .filter(|request| request.contains("addressbook-multiget"))
            .count()
    };

    let fetched = backend.fetch(&book, &hrefs).await.expect("fetch");
    let data: Vec<&str> = fetched.iter().map(|item| item.data.as_str()).collect();
    assert_eq!(data, [four, sabre, plain.as_str()]);
    assert_eq!(multigets(), 2);

    // A server that does not convert costs one report more, only if a card looks converted.
    server.set_converts_vcards(false);
    let fetched = backend.fetch(&book, &hrefs[1..]).await.expect("fetch");
    let data: Vec<&str> = fetched.iter().map(|item| item.data.as_str()).collect();
    assert_eq!(data, [sabre, plain.as_str()]);
    assert_eq!(multigets(), 4);
    backend.fetch(&book, &hrefs[2..]).await.expect("fetch");
    assert_eq!(multigets(), 5);
}
