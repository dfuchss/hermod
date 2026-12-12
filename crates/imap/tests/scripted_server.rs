//! Runs `AsyncImapSession` against a scripted server over an in-memory pipe.

use hermod_imap::{
    AsyncImapSession, ChangeDetection, Credentials, FlagAction, FlagFetch, Greeting, IdleOutcome,
    ImapSession, KnownMailboxState, MessageFlags, ModSeq, RawMessage, Uid, UidSet, UidValidity,
};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};

/// Each step: the exact line the client must send, and the server's answer.
const QRESYNC_SCRIPT: &[(&str, &str)] = &[
    (
        "A0001 CAPABILITY",
        "* CAPABILITY IMAP4rev1 AUTH=PLAIN\r\nA0001 OK done\r\n",
    ),
    ("A0002 AUTHENTICATE PLAIN", "+ \r\n"),
    // base64("\0me\0secret")
    ("AG1lAHNlY3JldA==", "A0002 OK logged in\r\n"),
    (
        "A0003 CAPABILITY",
        "* CAPABILITY IMAP4rev1 IDLE CONDSTORE QRESYNC ENABLE\r\nA0003 OK done\r\n",
    ),
    (
        "A0004 ENABLE QRESYNC",
        "* ENABLED QRESYNC\r\nA0004 OK enabled\r\n",
    ),
    (
        r#"A0005 EXAMINE "INBOX" (QRESYNC (67890007 90060115194045000))"#,
        "* 3 EXISTS\r\n\
         * OK [UIDVALIDITY 67890007] UIDs valid\r\n\
         * OK [UIDNEXT 600] Predicted next UID\r\n\
         * OK [HIGHESTMODSEQ 90060115205545359] Highest\r\n\
         * VANISHED (EARLIER) 41,43:116\r\n\
         * 2 FETCH (UID 50 FLAGS (\\Seen) MODSEQ (90060115205545359))\r\n\
         A0005 OK [READ-ONLY] EXAMINE completed\r\n",
    ),
    (
        "A0006 UID FETCH 1:* (UID FLAGS MODSEQ) (CHANGEDSINCE 90060115205545359 VANISHED)",
        "* VANISHED (EARLIER) 300\r\n\
         * 1 FETCH (UID 7 FLAGS (\\Flagged) MODSEQ (90060115205545400))\r\n\
         A0006 OK Fetch completed\r\n",
    ),
    (
        "A0007 UID FETCH 7 (UID INTERNALDATE BODY.PEEK[])",
        "* 1 FETCH (UID 7 BODY[] {11}\r\nSubject: x\n)\r\nA0007 OK Fetch completed\r\n",
    ),
    ("A0008 LOGOUT", "* BYE bye\r\nA0008 OK logged out\r\n"),
];

/// A server without CONDSTORE: LOGIN, plain EXAMINE, full flag fetch, one IDLE round.
const PLAIN_SCRIPT: &[(&str, &str)] = &[
    (
        "A0001 CAPABILITY",
        "* CAPABILITY IMAP4rev1 IDLE\r\nA0001 OK done\r\n",
    ),
    (r#"A0002 LOGIN "me" "secret""#, "A0002 OK logged in\r\n"),
    (
        "A0003 CAPABILITY",
        "* CAPABILITY IMAP4rev1 IDLE\r\nA0003 OK done\r\n",
    ),
    (
        r#"A0004 EXAMINE "INBOX""#,
        "* 1 EXISTS\r\n* OK [UIDVALIDITY 5] UIDs valid\r\nA0004 OK [READ-ONLY] done\r\n",
    ),
    (
        "A0005 UID FETCH 1:* (UID FLAGS)",
        "* 1 FETCH (UID 3 FLAGS (\\Seen))\r\nA0005 OK done\r\n",
    ),
    ("A0006 IDLE", "+ idling\r\n* 2 EXISTS\r\n"),
    ("DONE", "A0006 OK idle done\r\n"),
];

/// Changes on a CONDSTORE server with MOVE and UIDPLUS: SELECT, a conditional STORE that
/// conflicts and one that succeeds, MOVE, COPY, UID EXPUNGE and an APPEND whose literal the
/// server reads line by line.
const WRITE_SCRIPT: &[(&str, &str)] = &[
    (
        "A0001 CAPABILITY",
        "* CAPABILITY IMAP4rev1 AUTH=PLAIN\r\nA0001 OK done\r\n",
    ),
    ("A0002 AUTHENTICATE PLAIN", "+ \r\n"),
    ("AG1lAHNlY3JldA==", "A0002 OK logged in\r\n"),
    (
        "A0003 CAPABILITY",
        "* CAPABILITY IMAP4rev1 CONDSTORE MOVE UIDPLUS\r\nA0003 OK done\r\n",
    ),
    (
        r#"A0004 SELECT "INBOX""#,
        "* 2 EXISTS\r\n* OK [UIDVALIDITY 9] UIDs valid\r\nA0004 OK [READ-WRITE] done\r\n",
    ),
    (
        r"A0005 UID STORE 4 (UNCHANGEDSINCE 100) +FLAGS (\Seen)",
        "A0005 OK [MODIFIED 4] Conditional STORE failed\r\n",
    ),
    (
        r"A0006 UID STORE 4 (UNCHANGEDSINCE 130) -FLAGS (\Flagged)",
        "* 1 FETCH (UID 4 MODSEQ (131) FLAGS (\\Seen))\r\nA0006 OK Store completed\r\n",
    ),
    (
        r#"A0007 UID MOVE 4 "Trash""#,
        "* OK [COPYUID 77 4 12] Moved\r\n* 1 EXPUNGE\r\nA0007 OK Move completed\r\n",
    ),
    (
        r#"A0008 UID COPY 5 "Archive""#,
        "A0008 OK [COPYUID 78 5 3] Copy completed\r\n",
    ),
    (
        "A0009 UID EXPUNGE 5",
        "* 1 EXPUNGE\r\nA0009 OK Expunged\r\n",
    ),
    (
        r#"A0010 APPEND "Sent" (\Seen) {20}"#,
        "+ Ready for literal\r\n",
    ),
    ("Subject: hi", ""),
    ("", ""),
    // The CRLF after the literal ends this line.
    (".body", "A0010 OK [APPENDUID 79 41] APPEND completed\r\n"),
];

/// Login without extensions.
const LOGIN_ONLY: &[(&str, &str)] = &[
    (
        "A0001 CAPABILITY",
        "* CAPABILITY IMAP4rev1\r\nA0001 OK done\r\n",
    ),
    (r#"A0002 LOGIN "me" "secret""#, "A0002 OK logged in\r\n"),
    (
        "A0003 CAPABILITY",
        "* CAPABILITY IMAP4rev1\r\nA0003 OK done\r\n",
    ),
];

fn credentials() -> Credentials {
    Credentials {
        username: "me".to_owned(),
        password: "secret".to_owned(),
    }
}

async fn run_scripted_server(
    stream: DuplexStream,
    script: &'static [(&'static str, &'static str)],
) {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = BufReader::new(reader).lines();
    writer
        .write_all(b"* OK scripted server ready\r\n")
        .await
        .expect("write greeting");
    for (expected_line, answer) in script {
        let line = lines
            .next_line()
            .await
            .expect("read command")
            .expect("client closed early");
        assert_eq!(&line, expected_line);
        writer
            .write_all(answer.as_bytes())
            .await
            .expect("write answer");
    }
}

#[tokio::test]
async fn qresync_examine_fetch_and_logout() {
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(run_scripted_server(server_stream, QRESYNC_SCRIPT));
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .unwrap();
    assert_eq!(session.change_detection(), ChangeDetection::QuickResync);

    let known_state = KnownMailboxState {
        uid_validity: UidValidity(67_890_007),
        highest_modseq: ModSeq(90_060_115_194_045_000),
    };
    let status = session.examine("INBOX", Some(known_state)).await.unwrap();
    assert_eq!(status.uid_validity, Some(UidValidity(67_890_007)));
    assert_eq!(status.uid_next, Some(Uid(600)));
    assert_eq!(status.message_count, 3);
    assert_eq!(status.vanished, [Uid(41)..=Uid(41), Uid(43)..=Uid(116)]);
    assert_eq!(status.changed.len(), 1);
    let highest_modseq = status.highest_modseq.unwrap();

    let flag_fetch = session
        .fetch_flags(&UidSet::all(), Some(highest_modseq))
        .await
        .unwrap();
    assert_eq!(
        flag_fetch,
        FlagFetch {
            messages: vec![MessageFlags {
                uid: Uid(7),
                flags: ["\\Flagged"].into_iter().collect(),
                modseq: Some(ModSeq(90_060_115_205_545_400)),
            }],
            vanished: vec![Uid(300)..=Uid(300)],
        }
    );

    let uids = UidSet::from_uids(&[Uid(7)]).unwrap();
    let messages = session.fetch_raw(&uids, usize::MAX).await.unwrap();
    assert_eq!(
        messages,
        [RawMessage {
            uid: Uid(7),
            internal_date: None,
            bytes: b"Subject: x\n".to_vec(),
        }]
    );

    session.logout().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn plain_server_examine_fetch_and_idle() {
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(run_scripted_server(server_stream, PLAIN_SCRIPT));
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .unwrap();
    assert_eq!(session.change_detection(), ChangeDetection::UidAndFlagDiff);

    let status = session.examine("INBOX", None).await.unwrap();
    assert_eq!(status.uid_validity, Some(UidValidity(5)));
    assert_eq!(status.highest_modseq, None);

    // CHANGEDSINCE is dropped without CONDSTORE, so all flags come back.
    let flag_fetch = session
        .fetch_flags(&UidSet::all(), Some(ModSeq(1)))
        .await
        .unwrap();
    assert_eq!(flag_fetch.messages[0].uid, Uid(3));

    let outcome = session.idle(Duration::from_secs(5)).await.unwrap();
    assert_eq!(outcome, IdleOutcome::Changed);
    server.await.unwrap();
}

#[tokio::test]
async fn store_move_copy_expunge_and_append() {
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(run_scripted_server(server_stream, WRITE_SCRIPT));
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .unwrap();
    assert!(session.capabilities().supports_move());
    assert!(session.capabilities().supports_uidplus());

    let status = session.select("INBOX").await.unwrap();
    assert_eq!(status.uid_validity, Some(UidValidity(9)));
    let seen = ["\\Seen".to_owned()];
    let four = UidSet::from_uids(&[Uid(4)]).unwrap();
    let five = UidSet::from_uids(&[Uid(5)]).unwrap();
    let conflict = session
        .store_flags(&four, FlagAction::Add, &seen, Some(ModSeq(100)))
        .await
        .unwrap();
    assert_eq!(conflict.modified, [Uid(4)]);
    let flagged = ["\\Flagged".to_owned()];
    let stored = session
        .store_flags(&four, FlagAction::Remove, &flagged, Some(ModSeq(130)))
        .await
        .unwrap();
    assert_eq!(stored.modified, []);
    assert_eq!(stored.updated[0].modseq, Some(ModSeq(131)));

    assert_eq!(
        session.move_messages(&four, "Trash").await.unwrap(),
        [(Uid(4), Uid(12))]
    );
    assert_eq!(
        session.copy_messages(&five, "Archive").await.unwrap(),
        [(Uid(5), Uid(3))]
    );
    session.expunge_messages(&five).await.unwrap();
    let message = b"Subject: hi\r\n\r\n.body";
    assert_eq!(message.len(), 20);
    let appended = session.append("Sent", &seen, message).await.unwrap();
    assert_eq!(appended, Some(Uid(41)));
    server.await.unwrap();
}

/// A server that answers slowly but steadily (a large message on a slow line) is waited for,
/// however long the whole answer takes, as long as its data keeps a sane pace: here 8 MiB
/// every 4 minutes, either way.
#[tokio::test(start_paused = true)]
async fn slow_but_steady_answers_do_not_time_out() {
    const PART: usize = 8 * 1024 * 1024;
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (mut reader, mut writer) = logged_in(server_stream).await;
        // A 24 MiB message in three parts, minutes apart.
        assert_eq!(
            read_line(&mut reader).await,
            "A0004 UID FETCH 7 (UID INTERNALDATE BODY.PEEK[])"
        );
        writer
            .write_all(format!("* 1 FETCH (UID 7 BODY[] {{{}}}\r\n", 3 * PART).as_bytes())
            .await
            .expect("answer");
        for part in *b"abc" {
            tokio::time::sleep(Duration::from_mins(4)).await;
            writer.write_all(&vec![part; PART]).await.expect("answer");
        }
        writer
            .write_all(b")\r\nA0004 OK done\r\n")
            .await
            .expect("answer");
        // A 24 MiB literal, taken 8 MiB every 4 minutes.
        assert_eq!(
            read_line(&mut reader).await,
            format!(r#"A0005 APPEND "Sent" (\Seen) {{{}}}"#, 3 * PART)
        );
        writer.write_all(b"+ go\r\n").await.expect("answer");
        let mut literal = vec![0; 3 * PART + 2];
        for chunk in literal.chunks_mut(PART) {
            tokio::time::sleep(Duration::from_mins(4)).await;
            reader.read_exact(chunk).await.expect("literal");
        }
        writer
            .write_all(b"A0005 OK APPEND completed\r\n")
            .await
            .expect("answer");
    });
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .expect("login");
    let started = tokio::time::Instant::now();

    let fetched = session
        .fetch_raw(&UidSet::from_uids(&[Uid(7)]).expect("uids"), usize::MAX)
        .await
        .expect("slow fetch");
    assert_eq!(fetched[0].bytes.len(), 3 * PART);
    assert_eq!(fetched[0].bytes[2 * PART], b'c');
    session
        .append("Sent", &["\\Seen".to_owned()], &vec![b'x'; 3 * PART])
        .await
        .expect("slow append");

    assert!(started.elapsed() > Duration::from_mins(20));
    server.await.expect("server");
}

/// A server that sends a byte every few minutes, never silent long enough for the silence
/// timeout, still fails the command once it falls behind the pace a command must keep; the
/// session is dropped.
#[tokio::test(start_paused = true)]
async fn a_trickling_server_times_out() {
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (mut reader, mut writer) = logged_in(server_stream).await;
        read_line(&mut reader).await;
        writer
            .write_all(b"* 1 FETCH (UID 7 BODY[] {1000000}\r\n")
            .await
            .expect("answer");
        loop {
            tokio::time::sleep(Duration::from_mins(4)).await;
            if writer.write_all(b"x").await.is_err() {
                return;
            }
        }
    });
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .expect("login");
    let started = tokio::time::Instant::now();

    let seven = UidSet::from_uids(&[Uid(7)]).expect("uids");
    let fetch = session.fetch_raw(&seven, usize::MAX);
    let result = tokio::time::timeout(Duration::from_hours(5), fetch)
        .await
        .expect("the fetch ends");

    assert!(
        matches!(result, Err(hermod_imap::ImapError::ResponseTimeout(_))),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_mins(10));
    assert!(matches!(
        session.noop().await,
        Err(hermod_imap::ImapError::ConnectionClosed)
    ));
    server.abort();
}

/// An answer larger than any message Hermod downloads is cut off before it fills memory; the
/// session is dropped.
#[tokio::test]
async fn an_answer_too_large_is_cut_off() {
    const SIZE: usize = 100 * 1024 * 1024;
    let (client_stream, server_stream) = tokio::io::duplex(1024 * 1024);
    let server = tokio::spawn(async move {
        let (mut reader, mut writer) = logged_in(server_stream).await;
        read_line(&mut reader).await;
        let header = format!("* 1 FETCH (UID 7 BODY[] {{{SIZE}}}\r\n");
        let chunk = vec![b'x'; 1024 * 1024];
        let answer = std::iter::once(header.as_bytes())
            .chain(std::iter::repeat_n(chunk.as_slice(), SIZE / chunk.len()))
            .chain(std::iter::once(&b")\r\nA0004 OK done\r\n"[..]));
        // The client hangs up when it has had enough.
        for part in answer {
            if writer.write_all(part).await.is_err() {
                return;
            }
        }
    });
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .expect("login");

    let result = session
        .fetch_raw(&UidSet::from_uids(&[Uid(7)]).expect("uids"), usize::MAX)
        .await;

    assert!(
        matches!(result, Err(hermod_imap::ImapError::AnswerTooLarge(_))),
        "{:?}",
        result.map(|messages| messages.len())
    );
    assert!(matches!(
        session.noop().await,
        Err(hermod_imap::ImapError::ConnectionClosed)
    ));
    drop(session);
    server.await.expect("server");
}

/// A LIST naming more mailboxes than anyone has fails instead of filling memory.
#[tokio::test]
async fn too_many_mailboxes_fail_the_listing() {
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (mut reader, mut writer) = logged_in(server_stream).await;
        assert_eq!(read_line(&mut reader).await, r#"A0004 LIST "" *"#);
        for number in 0..=10_000 {
            let line = format!("* LIST () \"/\" \"box{number}\"\r\n");
            if writer.write_all(line.as_bytes()).await.is_err() {
                return;
            }
        }
        let _ = writer.write_all(b"A0004 OK done\r\n").await;
    });
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .expect("login");

    let result = session.list_mailboxes().await;

    assert!(
        matches!(result, Err(hermod_imap::ImapError::TooManyMailboxes(_))),
        "{:?}",
        result.map(|mailboxes| mailboxes.len())
    );
    drop(session);
    server.await.expect("server");
}

/// A partial fetch gives the piece the server sent with its origin, an empty one past the end,
/// and None when the server sends nothing for the UID (the message is gone).
#[tokio::test]
async fn a_partial_fetch_gives_one_piece() {
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (mut reader, mut writer) = logged_in(server_stream).await;
        let answers = [
            (
                "A0004 UID FETCH 7 (UID BODY.PEEK[]<0.5>)",
                "* 1 FETCH (UID 7 BODY[]<0> {5}\r\nHello)\r\nA0004 OK done\r\n",
            ),
            (
                "A0005 UID FETCH 7 (UID BODY.PEEK[]<5.5>)",
                "* 1 FETCH (UID 7 BODY[]<5> \"\")\r\nA0005 OK done\r\n",
            ),
            (
                "A0006 UID FETCH 8 (UID BODY.PEEK[]<0.5>)",
                "A0006 OK done\r\n",
            ),
        ];
        for (expected, answer) in answers {
            assert_eq!(read_line(&mut reader).await, expected);
            writer.write_all(answer.as_bytes()).await.expect("answer");
        }
    });
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .expect("login");

    let first = session.fetch_partial(Uid(7), 0, 5).await.expect("first");
    assert_eq!(first.as_deref(), Some(&b"Hello"[..]));
    let past_the_end = session.fetch_partial(Uid(7), 5, 5).await.expect("end");
    assert_eq!(past_the_end.as_deref(), Some(&b""[..]));
    assert_eq!(
        session.fetch_partial(Uid(8), 0, 5).await.expect("gone"),
        None
    );
    drop(session);
    server.await.expect("server");
}

/// A server answering a partial fetch with far more than the piece asked for is cut off near
/// the piece's size, not at the limit for whole messages; the session is dropped.
#[tokio::test]
async fn a_partial_fetch_answered_with_too_much_is_cut_off() {
    const SIZE: usize = 8 * 1024 * 1024;
    const PIECE: u32 = 1024 * 1024;
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (mut reader, mut writer) = logged_in(server_stream).await;
        read_line(&mut reader).await;
        let header = format!("* 1 FETCH (UID 7 BODY[]<0> {{{SIZE}}}\r\n");
        let chunk = vec![b'x'; 64 * 1024];
        let answer = std::iter::once(header.as_bytes())
            .chain(std::iter::repeat_n(chunk.as_slice(), SIZE / chunk.len()))
            .chain(std::iter::once(&b")\r\nA0004 OK done\r\n"[..]));
        let mut sent = 0_usize;
        for part in answer {
            if writer.write_all(part).await.is_err() {
                return sent;
            }
            sent += part.len();
        }
        sent
    });
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .expect("login");

    let result = session.fetch_partial(Uid(7), 0, PIECE).await;

    assert!(
        matches!(result, Err(hermod_imap::ImapError::AnswerTooLarge(limit)) if limit < 2 * u64::from(PIECE)),
        "{:?}",
        result.map(|piece| piece.map(|piece| piece.len()))
    );
    assert!(matches!(
        session.noop().await,
        Err(hermod_imap::ImapError::ConnectionClosed)
    ));
    drop(session);
    let sent = server.await.expect("server");
    assert!(sent < SIZE, "the client read {sent} bytes");
}

/// Greets and logs the client in ([`LOGIN_ONLY`]); the halves of the connection for the
/// test's own answers.
async fn logged_in(
    stream: DuplexStream,
) -> (
    BufReader<tokio::io::ReadHalf<DuplexStream>>,
    tokio::io::WriteHalf<DuplexStream>,
) {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::with_capacity(64, reader);
    writer.write_all(b"* OK ready\r\n").await.expect("greeting");
    for (expected_line, answer) in LOGIN_ONLY {
        assert_eq!(read_line(&mut reader).await, *expected_line);
        writer.write_all(answer.as_bytes()).await.expect("answer");
    }
    (reader, writer)
}

async fn read_line(reader: &mut (impl tokio::io::AsyncBufRead + Unpin)) -> String {
    let mut line = String::new();
    reader.read_line(&mut line).await.expect("read command");
    line.trim_end_matches("\r\n").to_owned()
}

/// Logs in, then never answers (a half-open connection): the next command times out after
/// `RESPONSE_TIMEOUT` (virtual time here) and the session is dropped.
#[tokio::test(start_paused = true)]
async fn silent_server_times_out_and_drops_the_session() {
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        run_scripted_server_and_hang(server_stream, LOGIN_ONLY).await;
    });
    let mut session = AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending)
        .await
        .expect("login");

    let started = tokio::time::Instant::now();
    let result = session.examine("INBOX", None).await;

    assert!(
        matches!(result, Err(hermod_imap::ImapError::ResponseTimeout(_))),
        "{result:?}"
    );
    assert!(started.elapsed() >= Duration::from_mins(5));
    assert!(matches!(
        session.examine("INBOX", None).await,
        Err(hermod_imap::ImapError::ConnectionClosed)
    ));
    server.abort();
}

/// Only a NO without a code like `[UNAVAILABLE]` counts as refused credentials (which stop
/// retrying until a new password is typed); a busy server or a dropped connection does not.
#[tokio::test]
async fn only_a_plain_no_refuses_the_credentials() {
    const CAPABILITY: (&str, &str) = (
        "A0001 CAPABILITY",
        "* CAPABILITY IMAP4rev1\r\nA0001 OK done\r\n",
    );
    const LOGIN: &str = r#"A0002 LOGIN "me" "secret""#;
    const REFUSED: &[(&str, &str)] = &[
        CAPABILITY,
        (
            LOGIN,
            "A0002 NO [AUTHENTICATIONFAILED] Invalid credentials\r\n",
        ),
    ];
    const REFUSED_WITHOUT_CODE: &[(&str, &str)] =
        &[CAPABILITY, (LOGIN, "A0002 NO wrong password\r\n")];
    const UNAVAILABLE: &[(&str, &str)] = &[
        CAPABILITY,
        (LOGIN, "A0002 NO [UNAVAILABLE] Try again later\r\n"),
    ];
    const IN_USE: &[(&str, &str)] = &[CAPABILITY, (LOGIN, "A0002 NO [INUSE] Mailbox in use\r\n")];
    const DISCONNECTED: &[(&str, &str)] = &[CAPABILITY];
    for (script, refused) in [
        (REFUSED, true),
        (REFUSED_WITHOUT_CODE, true),
        (UNAVAILABLE, false),
        (IN_USE, false),
        (DISCONNECTED, false),
    ] {
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(run_scripted_server(server_stream, script));
        let result =
            AsyncImapSession::login(client_stream, &credentials(), Greeting::Pending).await;
        let Err(error) = result else {
            panic!("login must fail");
        };
        assert_eq!(
            matches!(error, hermod_imap::ImapError::Login(_)),
            refused,
            "{error:?}"
        );
        server.await.expect("server");
    }
}

/// Like [`run_scripted_server`], then reads and ignores whatever comes, keeping the
/// connection open without ever answering.
async fn run_scripted_server_and_hang(
    stream: DuplexStream,
    script: &'static [(&'static str, &'static str)],
) {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = BufReader::new(reader).lines();
    writer
        .write_all(b"* OK scripted server ready\r\n")
        .await
        .expect("write greeting");
    for (expected_line, answer) in script {
        let line = lines.next_line().await.expect("read command");
        assert_eq!(line.as_deref(), Some(*expected_line));
        writer
            .write_all(answer.as_bytes())
            .await
            .expect("write answer");
    }
    while let Ok(Some(_)) = lines.next_line().await {}
    std::future::pending::<()>().await;
}
