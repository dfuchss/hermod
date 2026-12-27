use super::*;
use smtp_proto::Request;
use smtp_proto::request::receiver::{DataReceiver, RequestReceiver};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn envelope_has_sender_and_every_recipient() {
    let envelope = envelope(
        "ada@example.org",
        &strings(&["bob@example.com", " carol@example.com", "dave@example.net"]),
    )
    .unwrap();
    assert_eq!(
        envelope.from().map(ToString::to_string).as_deref(),
        Some("ada@example.org")
    );
    let to: Vec<String> = envelope.to().iter().map(ToString::to_string).collect();
    assert_eq!(
        to,
        ["bob@example.com", "carol@example.com", "dave@example.net"]
    );
}

#[test]
fn envelope_needs_recipients_and_valid_addresses() {
    assert!(matches!(
        envelope("ada@example.org", &[]),
        Err(SmtpError::NoRecipients)
    ));
    assert!(matches!(
        envelope("ada@example.org", &strings(&["Bob <bob@example.com>"])),
        Err(SmtpError::InvalidAddress { address, .. }) if address == "Bob <bob@example.com>"
    ));
    assert!(matches!(
        envelope("not an address", &strings(&["bob@example.com"])),
        Err(SmtpError::InvalidAddress { .. })
    ));
}

#[test]
fn credentials_debug_hides_the_password() {
    let credentials = SmtpCredentials {
        username: "ada".to_owned(),
        password: "secret".to_owned(),
    };
    assert!(!format!("{credentials:?}").contains("secret"));
}

/// Connects as `connection` says and sends one message.
async fn deliver(
    connection: &Connection,
    envelope: &Envelope,
    raw_message: &[u8],
) -> Result<(), SmtpError> {
    hand_over(log_in(connection).await?, envelope, raw_message).await
}

/// The local test server on `port` in the explicit plain mode.
fn plain_server(port: u16) -> SmtpServer {
    SmtpServer {
        host: "127.0.0.1".to_owned(),
        port,
        security: Security::InsecurePlainLoopback,
    }
}

/// What the in-process server received.
#[derive(Debug, Default)]
struct Received {
    from: String,
    to: Vec<String>,
    data: Vec<u8>,
}

/// A plaintext connection to the local test server on `port`, without login.
fn plain(port: u16) -> Connection {
    Connection {
        host: "127.0.0.1".to_owned(),
        port,
        encryption: Encryption::None,
        credentials: None,
    }
}

/// What the test server does once it has the whole message, at RCPT or at QUIT.
#[derive(Clone, Copy)]
enum Script {
    /// Takes it (250).
    Accept,
    /// Answers the end of the message with this reply.
    AnswerData(&'static [u8]),
    /// Answers RCPT with this reply.
    AnswerRcpt(&'static [u8]),
    /// Closes the connection before answering the end of the message.
    DropAfterData,
    /// Closes the connection instead of answering RCPT.
    DropAtRcpt,
    /// Accepts the connection but never greets.
    StallAtGreeting,
    /// Never answers RCPT, the connection left open.
    StallAtRcpt,
    /// Never answers the end of the message.
    StallAfterData,
    /// Takes the message (250) but never answers QUIT.
    StallAtQuit,
}

/// What the test server does next.
enum Answer {
    Reply(&'static [u8]),
    /// The request or message is not complete yet.
    NeedsMore,
    Close,
    /// Stops answering, the connection left open.
    Stall,
}

/// The answer to the end of the message.
fn answer_message(script: Script) -> Answer {
    match script {
        Script::DropAfterData => Answer::Close,
        Script::StallAfterData => Answer::Stall,
        Script::AnswerData(reply) => Answer::Reply(reply),
        _ => Answer::Reply(b"250 queued\r\n"),
    }
}

/// The answer to a command; smtp-proto parsed it.
fn answer_command(
    script: Script,
    request: Result<Request<std::borrow::Cow<'_, str>>, smtp_proto::Error>,
    record: &Mutex<Received>,
) -> Answer {
    Answer::Reply(match request {
        Ok(Request::Ehlo { .. }) => b"250-localhost\r\n250 AUTH PLAIN\r\n",
        Ok(Request::Auth { .. }) => b"235 accepted\r\n",
        Ok(Request::Mail { from }) => {
            record.lock().unwrap().from = from.address.into_owned();
            b"250 ok\r\n"
        }
        Ok(Request::Rcpt { .. }) if matches!(script, Script::DropAtRcpt) => return Answer::Close,
        Ok(Request::Rcpt { .. }) if matches!(script, Script::StallAtRcpt) => return Answer::Stall,
        Ok(Request::Rcpt { to }) => {
            if let Script::AnswerRcpt(reply) = script {
                return Answer::Reply(reply);
            }
            record.lock().unwrap().to.push(to.address.into_owned());
            b"250 ok\r\n"
        }
        Ok(Request::Data) => b"354 go ahead\r\n",
        Ok(Request::Quit) if matches!(script, Script::StallAtQuit) => return Answer::Stall,
        Ok(Request::Quit) => b"221 bye\r\n",
        Ok(_) => b"502 not implemented\r\n",
        Err(smtp_proto::Error::NeedsMoreData { .. }) => return Answer::NeedsMore,
        Err(_) => b"500 syntax error\r\n",
    })
}

/// Starts a plaintext SMTP server on a free local port that records one mail; smtp-proto
/// parses the commands and removes the dot-stuffing, so only the replies are scripted.
async fn start_server() -> (u16, Arc<Mutex<Received>>) {
    start_scripted(Script::Accept).await
}

async fn start_scripted(script: Script) -> (u16, Arc<Mutex<Received>>) {
    let (port, received, _) = start_stalling(script).await;
    (port, received)
}

/// [`start_scripted`], also telling when the server stopped answering.
async fn start_stalling(script: Script) -> (u16, Arc<Mutex<Received>>, Arc<Notify>) {
    let stalled = Arc::new(Notify::new());
    let tell = Arc::clone(&stalled);
    let received = Arc::new(Mutex::new(Received::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let record = Arc::clone(&received);
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        if matches!(script, Script::StallAtGreeting) {
            tell.notify_one();
            return std::future::pending().await;
        }
        stream.write_all(b"220 localhost ESMTP\r\n").await.unwrap();
        let mut requests = RequestReceiver::default();
        let mut data: Option<DataReceiver> = None;
        let mut buffer = [0u8; 4096];
        loop {
            let read = stream.read(&mut buffer).await.unwrap();
            if read == 0 {
                return;
            }
            let mut bytes = buffer[..read].iter();
            while !bytes.as_slice().is_empty() {
                let answer = if let Some(receiver) = data.as_mut() {
                    if !receiver.ingest(&mut bytes, &mut record.lock().unwrap().data) {
                        continue;
                    }
                    data = None;
                    answer_message(script)
                } else {
                    let request = requests.ingest(&mut bytes);
                    if matches!(request, Ok(Request::Data)) {
                        data = Some(DataReceiver::new());
                    }
                    answer_command(script, request, &record)
                };
                match answer {
                    Answer::Reply(reply) => stream.write_all(reply).await.unwrap(),
                    Answer::NeedsMore => {}
                    Answer::Close => return,
                    Answer::Stall => {
                        tell.notify_one();
                        return std::future::pending().await;
                    }
                }
            }
        }
    });
    (port, received, stalled)
}

/// A server that does not speak TLS on the TLS port: a TLS failure, which retrying cannot fix,
/// so the mail is reported instead of waiting silently.
#[tokio::test]
async fn failed_tls_handshake_is_permanent() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.write_all(b"220 localhost ESMTP\r\n").await;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    });
    let server = SmtpServer {
        host: "127.0.0.1".to_owned(),
        port,
        security: Security::ImplicitTls,
    };
    let credentials = SmtpCredentials {
        username: "ada".to_owned(),
        password: "secret".to_owned(),
    };
    let connection = connection(&server, &server.host, &credentials).unwrap();
    let envelope = envelope("ada@example.org", &strings(&["bob@example.com"])).unwrap();

    let error = deliver(&connection, &envelope, b"Subject: x\r\n\r\nx\r\n")
        .await
        .unwrap_err();

    assert!(error.tls_failed(), "{error:?}");
    assert!(error.is_permanent());
    assert!(!SmtpError::NoRecipients.tls_failed());
}

/// Nobody listens: the mail waits for the next try, with or without TLS.
#[tokio::test]
async fn a_refused_connection_is_not_permanent() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let envelope = envelope("ada@example.org", &strings(&["bob@example.com"])).unwrap();
    for encryption in [
        Encryption::None,
        Encryption::Implicit(ImplicitTls::new("127.0.0.1").unwrap()),
    ] {
        let connection = Connection {
            encryption,
            ..plain(port)
        };

        let error = deliver(&connection, &envelope, b"x").await.unwrap_err();

        assert!(error.connection_refused(), "{error:?}");
        assert!(!error.tls_failed());
        assert!(!error.is_permanent());
        assert!(!error.may_have_been_sent());
    }
}

/// Starts a server on a free local port that refuses the login of one connection.
async fn start_refusing_login() -> u16 {
    start_answering_login(b"535 5.7.8 Authentication credentials invalid\r\n").await
}

/// Starts a server on a free local port that answers the login of one connection with `reply`.
async fn start_answering_login(reply: &'static [u8]) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        writer.write_all(b"220 localhost\r\n").await.unwrap();
        while let Ok(Some(line)) = lines.next_line().await {
            let answer: &[u8] = if line.starts_with("EHLO") {
                b"250-localhost\r\n250 AUTH PLAIN\r\n"
            } else if line.starts_with("AUTH") {
                reply
            } else {
                b"221 bye\r\n"
            };
            writer.write_all(answer).await.unwrap();
        }
    });
    port
}

/// Checking the login sends no message, and a QUIT that is never answered does not fail it.
#[tokio::test]
async fn check_login_accepts_the_password_without_sending() {
    let credentials = SmtpCredentials {
        username: "ada".to_owned(),
        password: "secret".to_owned(),
    };
    let (port, received) = start_server().await;
    check_login(&plain_server(port), &credentials)
        .await
        .unwrap();
    assert_eq!(received.lock().unwrap().from, "");

    let (port, received, stalled) = start_stalling(Script::StallAtQuit).await;
    let server = plain_server(port);
    let (result, ()) = tokio::join!(check_login(&server, &credentials), async {
        stalled.notified().await;
        tokio::time::pause();
    });
    result.unwrap();
    assert_eq!(received.lock().unwrap().from, "");
}

/// A refused password is the same error as when sending.
#[tokio::test]
async fn check_login_reports_a_refused_password() {
    let credentials = SmtpCredentials {
        username: "ada".to_owned(),
        password: "wrong".to_owned(),
    };
    let server = plain_server(start_refusing_login().await);
    let error = check_login(&server, &credentials).await.unwrap_err();
    assert!(error.refused_credentials(), "{error:?}");
    assert!(!error.is_permanent());
}

/// A refused login (535) asks for the password again and keeps the mail, unlike other 5xx.
#[tokio::test]
async fn refused_login_is_not_a_permanent_failure() {
    let port = start_refusing_login().await;
    let connection = Connection {
        credentials: Some(Credentials::new("ada".to_owned(), "wrong".to_owned())),
        ..plain(port)
    };
    let envelope = envelope("ada@example.org", &strings(&["bob@example.com"])).unwrap();

    let error = deliver(&connection, &envelope, b"Subject: x\r\n\r\nx\r\n")
        .await
        .unwrap_err();

    assert!(error.refused_credentials(), "{error:?}");
    assert!(!error.is_permanent());
    assert!(!SmtpError::NoRecipients.refused_credentials());
}

/// `deliver` passes the bytes through unchanged, lines starting with a dot included (lettre
/// dot-stuffs them, the server removes the stuffing). Plaintext is only used here: `send`
/// always requires TLS, which a local server cannot offer with a trusted certificate.
#[tokio::test]
async fn deliver_sends_the_raw_bytes_unchanged() {
    let (port, received) = start_server().await;
    let raw = b"From: <ada@example.org>\r\nTo: <bob@example.com>\r\nSubject: Hi\r\n\r\n\
        .leading dot\r\n..two dots\r\nend\r\n";
    let envelope = envelope(
        "ada@example.org",
        &strings(&["bob@example.com", "dave@example.net"]),
    )
    .unwrap();

    deliver(&plain(port), &envelope, raw).await.unwrap();

    let received = received.lock().unwrap();
    assert_eq!(received.from, "ada@example.org");
    assert_eq!(received.to, ["bob@example.com", "dave@example.net"]);
    assert_eq!(
        String::from_utf8_lossy(&received.data),
        String::from_utf8_lossy(raw)
    );
}

/// The connection breaks after the whole message went to the server, before its reply: the
/// server may have taken it, so it must not be sent again unasked.
#[tokio::test]
async fn a_connection_lost_after_the_message_may_have_sent_it() {
    let (port, received) = start_scripted(Script::DropAfterData).await;
    let envelope = envelope("ada@example.org", &strings(&["bob@example.com"])).unwrap();

    let error = deliver(&plain(port), &envelope, b"Subject: x\r\n\r\nx\r\n")
        .await
        .unwrap_err();

    assert!(error.may_have_been_sent(), "{error:?}");
    assert!(!error.is_permanent());
    assert_eq!(received.lock().unwrap().data, b"Subject: x\r\n\r\nx\r\n");
}

/// Before the message is handed over, or with a refusal after it, the mail was not taken:
/// it may be sent again.
#[tokio::test]
async fn a_failure_the_server_answered_or_before_data_was_not_sent() {
    let envelope = envelope("ada@example.org", &strings(&["bob@example.com"])).unwrap();
    let (port, _) = start_scripted(Script::DropAtRcpt).await;
    let error = deliver(&plain(port), &envelope, b"Subject: x\r\n\r\nx\r\n")
        .await
        .unwrap_err();
    assert!(!error.may_have_been_sent(), "{error:?}");
    assert!(!error.is_permanent());

    let (port, _) = start_scripted(Script::AnswerData(b"451 try again later\r\n")).await;
    let error = deliver(&plain(port), &envelope, b"Subject: x\r\n\r\nx\r\n")
        .await
        .unwrap_err();
    assert!(!error.may_have_been_sent(), "{error:?}");
    assert!(!error.is_permanent());
}

/// A 4xx answer to a recipient or to the message puts off only that message; one that ends the
/// session (421) or refuses the login for now concerns every mail.
#[tokio::test]
async fn only_an_answer_about_the_message_defers_it_alone() {
    let envelope = envelope("ada@example.org", &strings(&["bob@example.com"])).unwrap();
    for (script, deferred) in [
        (Script::AnswerRcpt(b"450 domain not found\r\n"), true),
        (Script::AnswerData(b"451 try again later\r\n"), true),
        (Script::AnswerRcpt(b"421 shutting down\r\n"), false),
        (Script::AnswerRcpt(b"550 no such user\r\n"), false),
        (Script::DropAtRcpt, false),
        (Script::DropAfterData, false),
    ] {
        let (port, _) = start_scripted(script).await;
        let error = deliver(&plain(port), &envelope, b"Subject: x\r\n\r\nx\r\n")
            .await
            .unwrap_err();
        assert_eq!(error.message_deferred(), deferred, "{error:?}");
        assert!(!(deferred && (error.is_permanent() || error.may_have_been_sent())));
    }

    let connection = Connection {
        credentials: Some(Credentials::new("ada".to_owned(), "secret".to_owned())),
        ..plain(start_answering_login(b"454 4.7.0 try again later\r\n").await)
    };
    let error = deliver(&connection, &envelope, b"x").await.unwrap_err();
    assert!(!error.message_deferred(), "{error:?}");
    assert!(!error.is_permanent());
}

#[test]
fn tls_connection_builds_with_the_platform_verifier() {
    let credentials = SmtpCredentials {
        username: "ada".to_owned(),
        password: "secret".to_owned(),
    };
    for security in [Security::StartTls, Security::ImplicitTls] {
        let server = SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security,
        };
        assert!(connection(&server, &server.host, &credentials).is_ok());
    }
}

#[test]
fn refused_addresses_are_permanent() {
    assert!(SmtpError::NoRecipients.is_permanent());
    let invalid = envelope("not an address", &strings(&["bob@example.com"])).unwrap_err();
    assert!(invalid.is_permanent());
}

/// The explicit plain mode sends without TLS to this computer, trying each checked address.
#[tokio::test]
async fn plain_loopback_sends_to_this_computer() {
    let (port, received) = start_server().await;
    let server = SmtpServer {
        host: "localhost".to_owned(),
        port,
        security: Security::InsecurePlainLoopback,
    };
    let credentials = SmtpCredentials {
        username: "ada".to_owned(),
        password: "secret".to_owned(),
    };
    send(
        &server,
        &credentials,
        "ada@example.org",
        &strings(&["bob@example.com"]),
        b"Subject: plain\r\n\r\nhello\r\n",
    )
    .await
    .unwrap();
    assert_eq!(received.lock().unwrap().from, "ada@example.org");
}

/// Hosts that are not (only) this computer never get a connection, and that is final.
#[tokio::test]
async fn plain_mode_refuses_other_hosts() {
    let credentials = SmtpCredentials {
        username: "ada".to_owned(),
        password: "secret".to_owned(),
    };
    for host in ["192.0.2.1", "0.0.0.0", "::ffff:127.0.0.1", "2001:db8::1"] {
        let server = SmtpServer {
            host: host.to_owned(),
            port: 587,
            security: Security::InsecurePlainLoopback,
        };
        let error = send(
            &server,
            &credentials,
            "ada@example.org",
            &strings(&["bob@example.com"]),
            b"x",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error, SmtpError::NotLoopback(_)),
            "{host}: {error}"
        );
        assert!(error.is_permanent());
    }
}

/// The message's time limit grows with its size: one second per 64 KiB on top of a minute.
#[test]
fn the_message_time_limit_scales_with_its_size() {
    assert_eq!(message_timeout(0), Duration::from_mins(1));
    assert_eq!(message_timeout(64 * 1024), Duration::from_secs(61));
    assert_eq!(
        message_timeout(10 * 1024 * 1024),
        Duration::from_secs(60 + 160)
    );
    assert!(send_time_limit(1, 0) > CONNECT_TIMEOUT + message_timeout(0));
    assert!(send_time_limit(usize::MAX, usize::MAX) > send_time_limit(1, 0));
}

/// A loopback lookup that never finishes fails the send with its own time limit, before the
/// caller's limit for the whole send runs out.
#[tokio::test(start_paused = true)]
async fn a_stalled_loopback_lookup_times_out_unsent() {
    let started = tokio::time::Instant::now();
    let lookup = std::future::pending::<
        Result<Vec<std::net::SocketAddr>, hermod_core::loopback::LoopbackError>,
    >();
    let error = within(CONNECT_TIMEOUT, "resolving", lookup)
        .await
        .unwrap_err();
    assert!(
        matches!(error, SmtpError::TimedOut("resolving")),
        "{error:?}"
    );
    assert!(!error.may_have_been_sent());
    assert!(!error.is_permanent());
    assert!(ran_out(started.elapsed(), CONNECT_TIMEOUT));
    assert!(send_time_limit(1, 0) > 2 * CONNECT_TIMEOUT + message_timeout(0));
}

/// Delivers a small message to a server that follows `script`; how long it took. Once the
/// server stopped answering, time is paused, so the time limits run out at once (pausing from
/// the start could run them out while the local connection is still being set up).
async fn deliver_to(script: Script) -> (Result<(), SmtpError>, Duration, Arc<Mutex<Received>>) {
    let (port, received, stalled) = start_stalling(script).await;
    let envelope = envelope("ada@example.org", &strings(&["bob@example.com"])).unwrap();
    let connection = plain(port);
    let started = tokio::time::Instant::now();
    let (result, ()) = tokio::join!(
        deliver(&connection, &envelope, b"Subject: x\r\n\r\nx\r\n"),
        async {
            stalled.notified().await;
            tokio::time::pause();
        }
    );
    (result, started.elapsed(), received)
}

/// Whether `took` is the time limit `limit` (plus the real time before the stall).
fn ran_out(took: Duration, limit: Duration) -> bool {
    took >= limit && took < limit + Duration::from_secs(1)
}

/// A server that never greets (or a connection left half-open) fails the send in time; the
/// mail was not sent and waits for the next try.
#[tokio::test]
async fn a_server_that_never_greets_times_out_unsent() {
    let (result, took, _) = deliver_to(Script::StallAtGreeting).await;
    let error = result.unwrap_err();
    assert!(
        matches!(error, SmtpError::TimedOut("connecting")),
        "{error:?}"
    );
    assert!(!error.may_have_been_sent());
    assert!(!error.is_permanent());
    assert!(ran_out(took, CONNECT_TIMEOUT), "{took:?}");
}

/// A server that stops answering before it asked for the message did not take it.
#[tokio::test]
async fn a_stall_after_rcpt_times_out_unsent() {
    let (result, took, received) = deliver_to(Script::StallAtRcpt).await;
    let error = result.unwrap_err();
    assert!(matches!(error, SmtpError::TimedOut("RCPT TO")), "{error:?}");
    assert!(!error.may_have_been_sent());
    assert!(!error.is_permanent());
    assert!(ran_out(took, COMMAND_TIMEOUT), "{took:?}");
    assert_eq!(received.lock().unwrap().data, b"");
}

/// A server that has the whole message but never answers may have taken it: never sent again
/// unasked.
#[tokio::test]
async fn a_stall_after_the_message_may_have_sent_it() {
    let (result, took, received) = deliver_to(Script::StallAfterData).await;
    let error = result.unwrap_err();
    assert!(matches!(error, SmtpError::Interrupted(_)), "{error:?}");
    assert!(error.may_have_been_sent());
    assert!(ran_out(took, message_timeout(17)), "{took:?}");
    assert_eq!(received.lock().unwrap().data, b"Subject: x\r\n\r\nx\r\n");
}

/// Once the server took the message (250), a QUIT it never answers does not hold the send:
/// the connection is closed after a short while and the mail counts as sent.
#[tokio::test]
async fn a_stall_at_quit_after_the_message_was_taken_is_sent() {
    let (result, took, received) = deliver_to(Script::StallAtQuit).await;
    result.unwrap();
    assert!(ran_out(took, QUIT_TIMEOUT), "{took:?}");
    assert_eq!(received.lock().unwrap().data, b"Subject: x\r\n\r\nx\r\n");
}
