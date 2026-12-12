use super::fake::Fake;
use crate::{Credentials, PopError, PopSession, Security};
use std::error::Error;
use std::time::Duration;

type TestResult = Result<(), Box<dyn Error>>;

const PATIENCE: Duration = Duration::from_secs(5);

fn credentials(password: &str) -> Credentials {
    Credentials {
        username: "alice".to_owned(),
        password: password.to_owned(),
    }
}

async fn connect(fake: Fake) -> Result<PopSession, PopError> {
    let port = fake.listen().await;
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    PopSession::new(tcp, PATIENCE).await
}

async fn logged_in(fake: Fake) -> Result<PopSession, PopError> {
    let mut session = connect(fake).await?;
    session.login(&credentials("secret")).await?;
    Ok(session)
}

fn mailbox(messages: &[&[u8]]) -> Fake {
    Fake {
        messages: messages.iter().map(|message| message.to_vec()).collect(),
        ..Fake::default()
    }
}

#[tokio::test]
async fn login_succeeds_and_reads_greeting() -> TestResult {
    let mut session = connect(Fake::default()).await?;
    assert_eq!(session.greeting(), "fake POP3 ready");
    session.login(&credentials("secret")).await?;
    Ok(())
}

#[tokio::test]
async fn refused_password_is_an_authentication_failure() -> TestResult {
    let mut session = connect(Fake::default()).await?;
    let error = session
        .login(&credentials("wrong"))
        .await
        .expect_err("refused");
    assert!(matches!(error, PopError::AuthenticationFailed(_)));
    assert!(error.is_authentication_failure() && !error.is_transient());
    Ok(())
}

#[tokio::test]
async fn plain_err_on_pass_without_code_is_an_authentication_failure() -> TestResult {
    let fake = Fake {
        refusal: "-ERR bad credentials",
        ..Fake::default()
    };
    let error = connect(fake)
        .await?
        .login(&credentials("x"))
        .await
        .expect_err("refused");
    assert!(error.is_authentication_failure());
    Ok(())
}

#[tokio::test]
async fn in_use_and_temporary_are_transient_not_authentication_failures() -> TestResult {
    for (refusal, in_use) in [
        ("-ERR [IN-USE] mailbox locked", true),
        ("-ERR [SYS/TEMP] try later", false),
        ("-ERR [LOGIN-DELAY] too soon", false),
    ] {
        let fake = Fake {
            refusal,
            ..Fake::default()
        };
        let error = connect(fake)
            .await?
            .login(&credentials("x"))
            .await
            .expect_err("refused");
        assert!(
            error.is_transient() && !error.is_authentication_failure(),
            "{refusal}"
        );
        assert_eq!(
            matches!(error, PopError::MailboxInUse(_)),
            in_use,
            "{refusal}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn listings_stat_and_capabilities() -> TestResult {
    let mut session = logged_in(mailbox(&[b"a\r\n", b"bb\r\n"])).await?;
    let stat = session.stat().await?;
    assert_eq!((stat.messages, stat.octets), (2, 1234));
    assert_eq!(
        session.uidl().await?,
        [(1, "uid-1".to_owned()), (2, "uid-2".to_owned())]
    );
    assert_eq!(session.list().await?, [(1, 3), (2, 4)]);
    let capabilities = session.capa().await?;
    assert!(capabilities.has("uidl") && capabilities.has("TOP") && !capabilities.has("STLS"));
    Ok(())
}

#[tokio::test]
async fn retr_is_dot_unstuffed_and_exact() -> TestResult {
    let messages: [&[u8]; 5] = [
        b"Subject: x\r\n\r\n.leading dot\r\n..two dots\r\n.\r\nafter the lone dot\r\n",
        b"\r\n\r\n\r\n",
        b"no final line break",
        b"bare\nlf\r\nand bare cr\rinside\r\n",
        b"..\r\n.\r\n.",
    ];
    let mut session = logged_in(mailbox(&messages)).await?;
    for (index, message) in (1u32..).zip(messages) {
        let mut expected = message.to_vec();
        if !expected.ends_with(b"\n") {
            expected.extend_from_slice(b"\r\n");
        }
        assert_eq!(session.retr(index).await?, expected, "message {index}");
    }
    assert_eq!(session.top(1, 0).await?.len(), messages[0].len());
    Ok(())
}

/// Streamed, a message arrives as `RETR` gives it whole, in pieces; over the limit or stopped
/// by its destination the session is unusable.
#[tokio::test]
async fn a_streamed_retr_is_the_message_piece_by_piece() -> TestResult {
    let long = vec![b'y'; 100_000];
    let messages: [&[u8]; 3] = [
        b"Subject: x\r\n\r\n.leading dot\r\n..two dots\r\n.\r\nafter the lone dot\r\n",
        b"..\r\n.\r\n.",
        &long,
    ];
    let mut session = logged_in(mailbox(&messages)).await?;
    for (index, message) in (1u32..).zip(messages) {
        let whole = session.retr(index).await?;
        let mut streamed = Vec::new();
        let mut pieces = 0;
        let mut sink = |bytes: &[u8]| {
            pieces += 1;
            streamed.extend_from_slice(bytes);
            Ok(())
        };
        let written = session.retr_into(index, 1 << 20, &mut sink).await?;
        assert_eq!(streamed, whole, "message {index}");
        assert_eq!(written, whole.len() as u64);
        assert!(pieces >= 1 && message.len() <= whole.len());
    }
    assert!(session.top_header(1).await?.starts_with(b"Subject: x\r\n"));

    let mut ignore = |_: &[u8]| Ok(());
    let error = session.retr_into(3, 50_000, &mut ignore).await;
    assert!(
        matches!(error, Err(PopError::ResponseTooLarge)),
        "{error:?}"
    );
    assert!(matches!(
        session.retr(1).await,
        Err(PopError::ConnectionClosed)
    ));

    let mut session = logged_in(mailbox(&messages)).await?;
    let mut stop = |_: &[u8]| Err(std::io::Error::other("cancelled"));
    assert!(matches!(
        session.retr_into(3, 1 << 20, &mut stop).await,
        Err(PopError::Io(_))
    ));
    assert!(matches!(
        session.retr(1).await,
        Err(PopError::ConnectionClosed)
    ));
    Ok(())
}

#[tokio::test]
async fn refused_command_is_typed_and_keeps_the_session_usable() -> TestResult {
    let mut session = logged_in(mailbox(&[b"a\r\n"])).await?;
    let error = session.retr(9).await.expect_err("no such message");
    assert!(matches!(
        error,
        PopError::Refused {
            command: "RETR",
            ..
        }
    ));
    assert_eq!(session.retr(1).await?, b"a\r\n");
    Ok(())
}

#[tokio::test]
async fn dele_is_committed_by_quit_only() -> TestResult {
    let fake = mailbox(&[b"a\r\n", b"b\r\n"]);
    let committed = fake.committed.clone();
    let mut session = logged_in(fake).await?;
    session.dele(2).await?;
    assert!(committed.lock().expect("lock").is_empty());
    session.quit().await?;
    assert_eq!(*committed.lock().expect("lock"), [2]);
    Ok(())
}

#[tokio::test]
async fn dropped_connection_is_reported_and_poisons_the_session() -> TestResult {
    let fake = Fake {
        drop_on: Some("STAT"),
        ..Fake::default()
    };
    let mut session = logged_in(fake).await?;
    let error = session.stat().await.expect_err("dropped");
    assert!(matches!(error, PopError::ConnectionClosed) && error.is_transient());
    assert!(matches!(
        session.uidl().await,
        Err(PopError::ConnectionClosed)
    ));
    Ok(())
}

#[tokio::test]
async fn starttls_refused_by_the_server_is_an_error() -> TestResult {
    let session = connect(Fake::default()).await?;
    let error = session.start_tls("localhost").await.expect_err("no STLS");
    assert!(matches!(
        error,
        PopError::Refused {
            command: "STLS",
            ..
        }
    ));
    Ok(())
}

#[tokio::test]
async fn line_breaks_in_credentials_are_rejected() -> TestResult {
    let mut session = connect(Fake::default()).await?;
    let error = session
        .login(&credentials("x\r\nDELE 1"))
        .await
        .expect_err("injection");
    assert!(matches!(error, PopError::InvalidInput(_)));
    Ok(())
}

#[test]
fn debug_output_hides_the_password() {
    let shown = format!("{:?}", credentials("hunter2"));
    assert!(shown.contains("alice") && !shown.contains("hunter2"));
    assert_eq!(Security::Tls, Security::Tls);
}

/// The timing tests run on an in-memory pipe under tokio's virtual time, so they are exact
/// and instant.
mod timing {
    use super::*;

    async fn over_pipe(fake: Fake, inactivity: Duration) -> Result<PopSession, PopError> {
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(fake.serve(server));
        let mut session = PopSession::new(client, inactivity).await?;
        session.login(&credentials("secret")).await?;
        Ok(session)
    }

    #[tokio::test(start_paused = true)]
    async fn a_large_slow_retr_does_not_trip_the_inactivity_timeout() -> TestResult {
        let message: Vec<u8> = (0..200_000u32)
            .flat_map(|n| format!(".line {n}\r\n").into_bytes())
            .collect();
        let fake = Fake {
            messages: vec![message.clone()],
            // 100 pieces, 8 s apart: 800 s in total against a 10 s inactivity timeout.
            slow_retr: Some((message.len() / 100 + 1, Duration::from_secs(8))),
            ..Fake::default()
        };
        let mut session = over_pipe(fake, Duration::from_secs(10)).await?;
        assert_eq!(session.retr(1).await?, message);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_trickle_that_restarts_the_timer_forever_is_cut_off() -> TestResult {
        let fake = Fake {
            messages: vec![vec![b'x'; 200]],
            // One byte every 8 s never leaves 10 s of silence, yet is far too slow.
            slow_retr: Some((1, Duration::from_secs(8))),
            ..Fake::default()
        };
        let mut session = over_pipe(fake, Duration::from_secs(10)).await?;
        let error = session.retr(1).await.expect_err("trickle");
        assert!(matches!(error, PopError::Timeout(_)));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_server_times_out() -> TestResult {
        let fake = Fake {
            stall_on: Some("STAT"),
            ..Fake::default()
        };
        let mut session = over_pipe(fake, Duration::from_secs(30)).await?;
        let error = session.stat().await.expect_err("stalled");
        assert!(matches!(error, PopError::Timeout(limit) if limit == Duration::from_secs(30)));
        assert!(error.is_transient());
        assert!(matches!(
            session.stat().await,
            Err(PopError::ConnectionClosed)
        ));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_never_greets_times_out() {
        let (client, _silent) = tokio::io::duplex(64);
        let error = PopSession::new(client, Duration::from_secs(30))
            .await
            .expect_err("silent");
        assert!(matches!(error, PopError::Timeout(_)));
    }
}

mod cancellation {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_command_poisons_the_session() -> TestResult {
        let (client, server) = tokio::io::duplex(4096);
        let fake = Fake {
            messages: vec![vec![b'x'; 10_000]],
            slow_retr: Some((1_000, Duration::from_secs(8))),
            ..Fake::default()
        };
        tokio::spawn(fake.serve(server));
        let mut session = PopSession::new(client, Duration::from_secs(60)).await?;
        session.login(&credentials("secret")).await?;
        let cancelled = tokio::time::timeout(Duration::from_secs(10), session.retr(1)).await;
        assert!(cancelled.is_err(), "the caller gave up mid-message");
        assert!(matches!(
            session.dele(1).await,
            Err(PopError::ConnectionClosed)
        ));
        Ok(())
    }
}

/// A session whose server sent the greeting followed by `replies`, then goes silent.
async fn scripted(replies: &[u8]) -> PopSession {
    use tokio::io::AsyncWriteExt;
    let (client, mut server) = tokio::io::duplex(64 * 1024);
    let wire = [b"+OK hi\r\n", replies].concat();
    tokio::spawn(async move {
        let _ = server.write_all(&wire).await;
        std::future::pending::<()>().await;
    });
    PopSession::new(client, PATIENCE).await.expect("greeting")
}

#[tokio::test]
async fn listing_size_limits_apply_before_the_login() {
    let mut capa = b"+OK\r\n".to_vec();
    capa.extend(std::iter::repeat_n(*b"CAPABILITY\r\n", 100_000).flatten());
    let error = scripted(&capa).await.capa().await.expect_err("too large");
    assert!(matches!(error, PopError::ResponseTooLarge));
}

#[test]
fn certificate_failures_are_tls_errors_not_transient_io() {
    use tokio_rustls::rustls::{CertificateError, Error};
    let wrapped = std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        Error::InvalidCertificate(CertificateError::UnknownIssuer),
    );
    let error = crate::tls::handshake_error(wrapped);
    assert!(matches!(error, PopError::Tls(_)) && !error.is_transient());
    let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
    assert!(crate::tls::handshake_error(reset).is_transient());
}

#[tokio::test]
async fn codeless_lock_and_retry_phrases_on_pass_are_not_refused_passwords() {
    for (text, in_use) in [
        ("-ERR Unable to lock maildrop", true),
        ("-ERR mailbox is in use", true),
        ("-ERR Temporary system problem, try again", false),
    ] {
        let mut session = scripted(format!("+OK\r\n{text}\r\n").as_bytes()).await;
        let error = session.login(&credentials("x")).await.expect_err("refused");
        assert!(
            error.is_transient() && !error.is_authentication_failure(),
            "{text}"
        );
        assert_eq!(matches!(error, PopError::MailboxInUse(_)), in_use, "{text}");
    }
}

#[tokio::test]
async fn server_text_echoing_the_password_is_not_copied_into_errors() {
    for reply in [
        "-ERR bad password hunter2",
        "-ERR [SYS/PERM] hunter2",
        "hunter2 garbage",
    ] {
        let mut session = scripted(format!("+OK\r\n{reply}\r\n").as_bytes()).await;
        let error = session
            .login(&credentials("hunter2"))
            .await
            .expect_err("refused");
        assert!(!format!("{error} {error:?}").contains("hunter2"), "{reply}");
    }
}

#[tokio::test]
async fn start_tls_is_refused_after_login_or_on_an_encrypted_stream() -> TestResult {
    let session = logged_in(Fake::default()).await?;
    assert!(matches!(
        session.start_tls("localhost").await,
        Err(PopError::InvalidInput(_))
    ));
    let mut secured = connect(Fake::default()).await?;
    secured.secured = true;
    assert!(matches!(
        secured.start_tls("localhost").await,
        Err(PopError::InvalidInput(_))
    ));
    Ok(())
}

#[tokio::test]
async fn stat_accepts_trailing_text() -> TestResult {
    let mut session = scripted(b"+OK 2 320 octets\r\n").await;
    let stat = session.stat().await?;
    assert_eq!((stat.messages, stat.octets), (2, 320));
    Ok(())
}

#[tokio::test]
async fn malformed_uidl_listings_are_rejected() {
    let long = "a".repeat(71);
    let cases: Vec<Vec<u8>> = vec![
        b"1 \r\n".to_vec(),
        b"1 a b\r\n".to_vec(),
        b"1 a\x01b\r\n".to_vec(),
        b"1 a\xFFb\r\n2 a\xFEb\r\n".to_vec(),
        b"1 same\r\n2 same\r\n".to_vec(),
        b"1 one\r\n1 two\r\n".to_vec(),
        b"x one\r\n".to_vec(),
        format!("1 {long}\r\n").into_bytes(),
    ];
    for body in cases {
        let wire = [b"+OK\r\n".as_slice(), &body, b".\r\n"].concat();
        let error = scripted(&wire).await.uidl().await.expect_err("rejected");
        assert!(matches!(error, PopError::UnexpectedResponse(_)), "{body:?}");
    }
    let ok = scripted(b"+OK\r\n1 abc\r\n2 d~!\r\n.\r\n")
        .await
        .uidl()
        .await;
    assert_eq!(
        ok.expect("valid"),
        [(1, "abc".to_owned()), (2, "d~!".to_owned())]
    );
}

/// The explicit plain mode reaches a server on this computer (trying `localhost`'s addresses
/// in turn) and logs in without TLS.
#[tokio::test]
async fn plain_loopback_logs_in_on_this_computer() -> TestResult {
    let port = Fake::default().listen().await;
    let mut session =
        PopSession::connect("localhost", port, Security::InsecurePlainLoopback, PATIENCE).await?;
    session.login(&credentials("secret")).await?;
    Ok(())
}

/// Other hosts never get a connection in plain mode, and that is final.
#[tokio::test]
async fn plain_mode_refuses_other_hosts() {
    for host in ["192.0.2.1", "0.0.0.0", "::", "::ffff:127.0.0.1", "fe80::1"] {
        let error = PopSession::connect(host, 110, Security::InsecurePlainLoopback, PATIENCE)
            .await
            .unwrap_err();
        assert!(matches!(error, PopError::NotLoopback(_)), "{host}: {error}");
        assert!(!error.is_transient());
    }
}
