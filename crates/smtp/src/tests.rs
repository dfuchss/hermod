use super::*;
use mailin_embedded::{Handler, Response, Server, SslConfig, response};
use std::net::{IpAddr, TcpListener};
use std::sync::{Arc, Mutex};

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

#[derive(Clone)]
struct RecordingHandler(Arc<Mutex<Received>>);

impl Handler for RecordingHandler {
    fn mail(&mut self, _ip: IpAddr, _domain: &str, from: &str) -> Response {
        self.0.lock().unwrap().from = from.to_owned();
        response::OK
    }

    fn rcpt(&mut self, to: &str) -> Response {
        self.0.lock().unwrap().to.push(to.to_owned());
        response::OK
    }

    fn data(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.0.lock().unwrap().data.extend_from_slice(buf);
        Ok(())
    }
}

/// Starts a plaintext SMTP server on a free local port; it runs until the test process ends.
fn start_server() -> (u16, Arc<Mutex<Received>>) {
    let received = Arc::new(Mutex::new(Received::default()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut server = Server::new(RecordingHandler(Arc::clone(&received)));
    server
        .with_name("localhost")
        .with_ssl(SslConfig::None)
        .unwrap()
        .with_tcp_listener(listener);
    std::thread::spawn(move || {
        let _ = server.serve();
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
        use tokio::io::AsyncWriteExt;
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
    let transport = transport(&server, &credentials).unwrap();
    let envelope = envelope("ada@example.org", &strings(&["bob@example.com"])).unwrap();

    let error = deliver(&transport, &envelope, b"Subject: x\r\n\r\nx\r\n")
        .await
        .unwrap_err();

    assert!(error.tls_failed(), "{error:?}");
    assert!(error.is_permanent());
    assert!(!SmtpError::NoRecipients.tls_failed());
}

/// A refused login (535) asks for the password again and keeps the mail, unlike other 5xx.
#[tokio::test]
async fn refused_login_is_not_a_permanent_failure() {
    // mailin offers AUTH only over TLS, so this server is scripted.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
    let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")
        .port(port)
        .credentials(Credentials::new("ada".to_owned(), "wrong".to_owned()))
        .authentication(vec![Mechanism::Plain])
        .timeout(Some(COMMAND_TIMEOUT))
        .build();
    let envelope = envelope("ada@example.org", &strings(&["bob@example.com"])).unwrap();

    let error = deliver(&transport, &envelope, b"Subject: x\r\n\r\nx\r\n")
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
    let (port, received) = start_server();
    let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")
        .port(port)
        .timeout(Some(COMMAND_TIMEOUT))
        .build();
    let raw = b"From: <ada@example.org>\r\nTo: <bob@example.com>\r\nSubject: Hi\r\n\r\n\
        .leading dot\r\n..two dots\r\nend\r\n";
    let envelope = envelope(
        "ada@example.org",
        &strings(&["bob@example.com", "dave@example.net"]),
    )
    .unwrap();

    deliver(&transport, &envelope, raw).await.unwrap();

    let received = received.lock().unwrap();
    assert_eq!(received.from, "ada@example.org");
    assert_eq!(received.to, ["bob@example.com", "dave@example.net"]);
    assert_eq!(
        String::from_utf8_lossy(&received.data),
        String::from_utf8_lossy(raw)
    );
}

#[test]
fn tls_transport_builds_with_the_platform_verifier() {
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
        assert!(transport(&server, &credentials).is_ok());
    }
}

#[test]
fn refused_addresses_are_permanent() {
    assert!(SmtpError::NoRecipients.is_permanent());
    let invalid = envelope("not an address", &strings(&["bob@example.com"])).unwrap_err();
    assert!(invalid.is_permanent());
}
