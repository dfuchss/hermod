//! The fetcher against a server on this machine (allowed by the test-only policy); nothing
//! here reaches the internet: every other address is refused before a connection.

use super::*;
use http::HeaderMap;
use http_body_util::Full;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::sync::Mutex;
use tokio::net::TcpListener;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01";

/// A test server: records the headers of every request and answers by path.
struct TestServer {
    base: String,
    requests: Arc<Mutex<Vec<(String, HeaderMap)>>>,
}

impl TestServer {
    async fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let own = base.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let recorded = Arc::clone(&recorded);
                let own = own.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                        let path = request.uri().path().to_owned();
                        recorded
                            .lock()
                            .unwrap()
                            .push((path.clone(), request.headers().clone()));
                        let own = own.clone();
                        async move { Ok::<_, Infallible>(answer(&path, &own)) }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Self { base, requests }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn requests(&self) -> Vec<(String, HeaderMap)> {
        self.requests.lock().unwrap().clone()
    }
}

fn answer(path: &str, base: &str) -> http::Response<Full<Bytes>> {
    let body = |bytes: Vec<u8>| http::Response::new(Full::new(Bytes::from(bytes)));
    let redirect = |location: String, cookie: bool| {
        let mut response = http::Response::builder()
            .status(StatusCode::FOUND)
            .header(LOCATION, location);
        if cookie {
            response = response.header(http::header::SET_COOKIE, "tracking=1; Path=/");
        }
        response.body(Full::new(Bytes::new())).unwrap()
    };
    match path {
        "/pixel.png" => body(PNG.to_vec()),
        // An SVG document declared as a PNG.
        "/drawing.png" => body(b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec()),
        "/huge.png" => body([PNG, &vec![0; MAX_IMAGE_BYTES]].concat()),
        "/three.png" => body([PNG, &vec![0; 3 * 1024 * 1024]].concat()),
        "/to-private" => redirect("http://10.0.0.1/pixel.png".to_owned(), false),
        "/to-metadata" => redirect("http://169.254.169.254/latest/meta-data".to_owned(), false),
        "/to-ftp" => redirect("ftp://files.example/x.png".to_owned(), false),
        "/loop" => redirect(format!("{base}/loop"), false),
        "/cookie" => redirect(format!("{base}/pixel.png"), true),
        _ => http::Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Full::new(Bytes::new()))
            .unwrap(),
    }
}

async fn fetch(policy: Policy, urls: &[String]) -> Vec<Result<Image, FetchError>> {
    Fetcher::new(policy).unwrap().fetch_all(urls.to_vec()).await
}

#[tokio::test]
async fn a_png_is_fetched_with_a_generic_user_agent_and_no_referer_or_cookie() {
    let server = TestServer::start().await;
    let results = fetch(
        Policy::for_loopback_tests(true),
        &[server.url("/pixel.png"), server.url("/cookie")],
    )
    .await;
    for result in &results {
        assert_eq!(result.as_ref().unwrap().mime_type, "image/png");
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 3, "the redirect was followed");
    for (path, headers) in &requests {
        assert_eq!(headers[USER_AGENT], GENERIC_USER_AGENT, "{path}");
        assert!(!headers.contains_key(http::header::REFERER), "{path}");
        assert!(!headers.contains_key(http::header::COOKIE), "{path}");
        assert!(!headers.contains_key(http::header::AUTHORIZATION), "{path}");
        // Nothing compressed is asked for (and nothing is decompressed).
        assert!(
            !headers.contains_key(http::header::ACCEPT_ENCODING),
            "{path}"
        );
    }
}

#[tokio::test]
async fn this_machine_and_private_networks_are_refused_before_connecting() {
    let server = TestServer::start().await;
    let port = server.base.rsplit(':').next().unwrap().to_owned();
    let refused = [
        server.url("/pixel.png"),
        format!("http://localhost:{port}/pixel.png"),
        format!("http://[::1]:{port}/pixel.png"),
        format!("http://[::ffff:127.0.0.1]:{port}/pixel.png"),
        format!("http://2130706433:{port}/pixel.png"),
        "http://10.1.2.3/pixel.png".to_owned(),
        "http://192.168.1.1/pixel.png".to_owned(),
        "http://172.16.0.1/pixel.png".to_owned(),
        "http://169.254.169.254/latest/meta-data".to_owned(),
        "http://[fe80::1]/pixel.png".to_owned(),
        "http://[fd00::1]/pixel.png".to_owned(),
        "http://0.0.0.0/pixel.png".to_owned(),
        // Other spellings of this machine, normalised by the URL parser before the check.
        format!("http://0x7f.1:{port}/pixel.png"),
        format!("http://0177.0.0.1:{port}/pixel.png"),
        format!("http://127.1:{port}/pixel.png"),
        format!("http://0x7f000001:{port}/pixel.png"),
        format!("http://[::]:{port}/pixel.png"),
        format!("http://[::127.0.0.1]:{port}/pixel.png"),
        format!("http://[::ffff:7f00:1]:{port}/pixel.png"),
        format!("http://[64:ff9b::7f00:1]:{port}/pixel.png"),
        format!("http://[2002:7f00:1::]:{port}/pixel.png"),
    ];
    for (url, result) in refused.iter().zip(fetch(Policy::new(true), &refused).await) {
        assert!(
            matches!(result, Err(FetchError::NotPublic(_))),
            "{url}: {result:?}"
        );
    }
    // An IPv6 zone id is no valid URL host at all.
    let zoned = [format!("http://[fe80::1%25lo0]:{port}/pixel.png")];
    assert_eq!(
        fetch(Policy::new(true), &zoned).await,
        [Err(FetchError::Scheme)]
    );
    assert_eq!(server.requests().len(), 0, "no request reached the server");
}

#[tokio::test]
async fn redirects_are_checked_again_and_limited() {
    let server = TestServer::start().await;
    let urls = [
        server.url("/to-private"),
        server.url("/to-metadata"),
        server.url("/to-ftp"),
        server.url("/loop"),
    ];
    let results = fetch(Policy::for_loopback_tests(true), &urls).await;
    assert_eq!(
        results,
        [
            Err(FetchError::NotPublic("10.0.0.1".to_owned())),
            Err(FetchError::NotPublic("169.254.169.254".to_owned())),
            Err(FetchError::Scheme),
            Err(FetchError::Redirects),
        ]
    );
}

#[tokio::test]
async fn plain_http_needs_the_users_permission() {
    let server = TestServer::start().await;
    let results = fetch(
        Policy::for_loopback_tests(false),
        &[
            server.url("/pixel.png"),
            "ftp://files.example/x.png".to_owned(),
            "data:image/png;base64,AAAA".to_owned(),
        ],
    )
    .await;
    assert_eq!(
        results,
        [
            Err(FetchError::PlainHttp),
            Err(FetchError::Scheme),
            Err(FetchError::Scheme)
        ]
    );
    assert_eq!(server.requests().len(), 0);
}

#[tokio::test]
async fn only_raster_images_within_the_caps_are_kept() {
    let server = TestServer::start().await;
    let results = fetch(
        Policy::for_loopback_tests(true),
        &[
            server.url("/drawing.png"),
            server.url("/huge.png"),
            server.url("/missing.png"),
        ],
    )
    .await;
    assert_eq!(
        results,
        [
            Err(FetchError::NotAnImage),
            Err(FetchError::TooLarge),
            Err(FetchError::Status(404))
        ]
    );
    // Four images of 3 MiB: the message's 12 MiB do not hold all of them.
    let urls: Vec<String> = (0..4)
        .map(|index| server.url(&format!("/three.png?{index}")))
        .collect();
    let fetched = fetch(Policy::for_loopback_tests(true), &urls).await;
    let kept: usize = fetched
        .iter()
        .flatten()
        .map(|image| image.bytes.len())
        .sum();
    assert!(kept <= MAX_MESSAGE_BYTES, "{kept}");
    assert!(fetched.contains(&Err(FetchError::TooLarge)), "{fetched:?}");
}

/// A raw HTTP server on this machine answering every request with `head` and then `chunks`
/// chunks of 64 KiB (PNG bytes first), chunked, without a length.
async fn chunked_server(head: &'static str, chunks: usize) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 4096];
                let _ = stream.read(&mut request).await;
                let mut chunk = PNG.to_vec();
                chunk.resize(64 * 1024, 0);
                let mut answer =
                    format!("HTTP/1.1 200 OK\r\n{head}Transfer-Encoding: chunked\r\n\r\n")
                        .into_bytes();
                for _ in 0..chunks {
                    answer.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
                    answer.extend_from_slice(&chunk);
                    answer.extend_from_slice(b"\r\n");
                    if stream.write_all(&answer).await.is_err() {
                        return;
                    }
                    answer.clear();
                }
                let _ = stream.write_all(b"0\r\n\r\n").await;
            });
        }
    });
    base
}

#[tokio::test]
async fn a_body_without_a_length_is_cut_off_at_the_cap_and_never_decompressed() {
    // 5 MiB in chunks: refused once the 4 MiB are passed, not after reading it all.
    let endless = chunked_server("", 80).await;
    let compressed = chunked_server("Content-Encoding: gzip\r\n", 1).await;
    let results = fetch(
        Policy::for_loopback_tests(true),
        &[
            format!("{endless}/big.png"),
            format!("{compressed}/small.png"),
        ],
    )
    .await;
    assert_eq!(results[0], Err(FetchError::TooLarge));
    // Kept as sent: hyper does not decode `Content-Encoding`, the bytes are checked as they are.
    let image = results[1].as_ref().unwrap();
    assert_eq!(image.bytes.len(), 64 * 1024);
    assert!(image.bytes.starts_with(PNG));
}

#[test]
fn only_public_unicast_addresses_count_as_public() {
    for public in [
        "93.184.215.14",
        "2606:2800:21f:cb07:6820:80da:af6b:8b2c",
        "1.1.1.1",
    ] {
        assert!(is_public(public.parse().unwrap()), "{public}");
    }
    for private in [
        "127.0.0.1",
        "10.0.0.1",
        "172.31.255.255",
        "192.168.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "255.255.255.255",
        "224.0.0.1",
        "198.18.0.1",
        "192.0.2.1",
        "::1",
        "::",
        "fe80::1",
        "fc00::1",
        "ff02::1",
        "::ffff:10.0.0.1",
        "64:ff9b::a00:1",
        "2002:c0a8:101::1",
        "2001:db8::1",
        "2001::1",
    ] {
        assert!(!is_public(private.parse().unwrap()), "{private}");
    }
}

#[test]
fn known_open_trackers_are_recognised() {
    for tracker in [
        "https://shop.us1.list-manage.com/track/open.php?u=1",
        "https://u123.ct.sendgrid.net/wf/open?upn=x",
        "https://mailtrack.io/trace/mail/abc.png",
    ] {
        assert!(is_tracker(&Url::parse(tracker).unwrap()), "{tracker}");
    }
    for image in [
        "https://shop.us1.list-manage.com/images/logo.png",
        "https://notmailtrack.io/logo.png",
        "https://cdn.example/track/open.png",
    ] {
        assert!(!is_tracker(&Url::parse(image).unwrap()), "{image}");
    }
}
