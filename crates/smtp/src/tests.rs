use super::*;
use smtp_proto::Request;
use smtp_proto::request::receiver::{DataReceiver, RequestReceiver};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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

/// What the test server does once it has the whole message, or at RCPT.
#[derive(Clone, Copy)]
enum Script {
    /// Takes it (250).
    Accept,
    /// Answers the end of the message with this reply.
    AnswerData(&'static [u8]),
    /// Closes the connection before answering the end of the message.
    DropAfterData,
    /// Closes the connection instead of answering RCPT.
    DropAtRcpt,
}

/// Starts a plaintext SMTP server on a free local port that records one mail; smtp-proto
/// parses the commands and removes the dot-stuffing, so only the replies are scripted.
async fn start_server() -> (u16, Arc<Mutex<Received>>) {
    start_scripted(Script::Accept).await
}

async fn start_scripted(script: Script) -> (u16, Arc<Mutex<Received>>) {
    let received = Arc::new(Mutex::new(Received::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let record = Arc::clone(&received);
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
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
                let reply: &[u8] = if let Some(receiver) = data.as_mut() {
                    if !receiver.ingest(&mut bytes, &mut record.lock().unwrap().data) {
                        continue;
                    }
                    data = None;
                    match script {
                        Script::DropAfterData => return,
                        Script::AnswerData(reply) => reply,
                        Script::Accept | Script::DropAtRcpt => b"250 queued\r\n",
                    }
                } else {
                    match requests.ingest(&mut bytes) {
                        Ok(Request::Ehlo { .. }) => b"250-localhost\r\n250 AUTH PLAIN\r\n",
                        Ok(Request::Auth { .. }) => b"235 accepted\r\n",
                        Ok(Request::Mail { from }) => {
                            record.lock().unwrap().from = from.address.into_owned();
                            b"250 ok\r\n"
                        }
                        Ok(Request::Rcpt { .. }) if matches!(script, Script::DropAtRcpt) => {
                            return;
                        }
                        Ok(Request::Rcpt { to }) => {
                            record.lock().unwrap().to.push(to.address.into_owned());
                            b"250 ok\r\n"
                        }
                        Ok(Request::Data) => {
                            data = Some(DataReceiver::new());
                            b"354 go ahead\r\n"
                        }
                        Ok(Request::Quit) => b"221 bye\r\n",
                        Ok(_) => b"502 not implemented\r\n",
                        Err(smtp_proto::Error::NeedsMoreData { .. }) => continue,
                        Err(_) => b"500 syntax error\r\n",
                    }
                };
                stream.write_all(reply).await.unwrap();
            }
        }
    });
    (port, received)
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

/// A refused login (535) asks for the password again and keeps the mail, unlike other 5xx.
#[tokio::test]
async fn refused_login_is_not_a_permanent_failure() {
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
                b"535 5.7.8 Authentication credentials invalid\r\n"
            } else {
                b"221 bye\r\n"
            };
            writer.write_all(answer).await.unwrap();
        }
    });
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
