use super::*;

fn read_all(file: &[u8], limit: usize) -> Vec<MboxMessage> {
    let mut reader = MboxReader::new(file, limit);
    let mut messages = Vec::new();
    while let Some(message) = reader.next_message().unwrap() {
        messages.push(message);
    }
    assert_eq!(reader.position(), file.len() as u64);
    messages
}

const LIMIT: usize = 1024 * 1024;

#[test]
fn messages_are_split_at_separator_lines_and_get_crlf() {
    let file = b"From ann@example.org Sat Jan  3 01:05:34 1996\n\
Subject: one\n\nfirst body\n\n\
From bob@example.org Sun Jan  4 10:00:00 1996\n\
Subject: two\n\nsecond body\n";
    let messages = read_all(file, LIMIT);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].index, 1);
    assert_eq!(messages[0].internal_date, Some(820_631_134));
    assert_eq!(messages[0].bytes, b"Subject: one\r\n\r\nfirst body\r\n");
    assert_eq!(messages[1].index, 2);
    assert_eq!(messages[1].bytes, b"Subject: two\r\n\r\nsecond body\r\n");
    assert!(!messages[1].too_large);
}

#[test]
fn quoted_from_lines_lose_one_quote() {
    let file = b"From a@b Sat Jan  3 01:05:34 1996\n\
Subject: q\n\n>From the start\n>>From deeper\n> From not quoted\nFrom here on\n";
    let messages = read_all(file, LIMIT);
    assert_eq!(messages.len(), 1, "a From line without a date is text");
    assert_eq!(
        messages[0].bytes,
        b"Subject: q\r\n\r\nFrom the start\r\n>From deeper\r\n> From not quoted\r\nFrom here on\r\n"
    );
}

#[test]
fn crlf_files_read_like_lf_files() {
    let file = b"From a@b Sat Jan  3 01:05:34 1996\r\nSubject: c\r\n\r\nbody\r\n\r\n\
From a@b Sat Jan  3 01:05:35 1996\r\nSubject: d\r\n\r\nbody\r\n";
    let messages = read_all(file, LIMIT);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].bytes, b"Subject: c\r\n\r\nbody\r\n");
    assert_eq!(messages[1].internal_date, Some(820_631_135));
}

#[test]
fn separator_dates_may_have_zones_and_no_sender() {
    let gmail = b"From 1234@xxx Sat Jan 03 02:05:34 +0100 1996\nSubject: g\n\nx\n";
    assert_eq!(read_all(gmail, LIMIT)[0].internal_date, Some(820_631_134));
    let bare = b"From  Sat Jan  3 01:05:34 1996\nSubject: b\n\nx\n";
    assert_eq!(read_all(bare, LIMIT)[0].internal_date, Some(820_631_134));
    let after = b"From x Sat Jan  3 01:05:34 1996 -0100\nSubject: z\n\nx\n";
    assert_eq!(read_all(after, LIMIT)[0].internal_date, Some(820_634_734));
}

#[test]
fn an_out_of_range_date_still_separates() {
    let file = b"From x Sat Jan 32 01:05:34 1996\nSubject: a\n\nx\n";
    let messages = read_all(file, LIMIT);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].internal_date, None);
}

#[test]
fn a_file_without_a_separator_is_refused() {
    let mut reader = MboxReader::new(&b"Subject: not an mbox\n\nbody\n"[..], LIMIT);
    let error = reader.next_message().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let mut reader = MboxReader::new(&b"From nobody without a date\n"[..], LIMIT);
    assert!(reader.next_message().is_err());
}

#[test]
fn empty_and_blank_files_have_no_messages() {
    assert_eq!(read_all(b"", LIMIT), []);
    assert_eq!(read_all(b"\n\r\n  \n", LIMIT), []);
}

#[test]
fn a_message_over_the_limit_is_skipped_and_the_next_one_read() {
    let mut file = b"From a@b Sat Jan  3 01:05:34 1996\nSubject: big\n\n".to_vec();
    for _ in 0..2000 {
        file.extend_from_slice(&[b'x'; 99]);
        file.push(b'\n');
    }
    file.extend_from_slice(b"\nFrom a@b Sat Jan  3 01:05:35 1996\nSubject: small\n\nok\n");
    let messages = read_all(&file, 100_000);
    assert_eq!(messages.len(), 2);
    assert!(messages[0].too_large);
    assert_eq!(messages[0].bytes, b"");
    assert!(messages[0].size > 100_000);
    assert!(!messages[1].too_large);
    assert_eq!(messages[1].bytes, b"Subject: small\r\n\r\nok\r\n");
}

#[test]
fn a_huge_line_without_line_ends_is_read_in_pieces() {
    let mut file = b"From a@b Sat Jan  3 01:05:34 1996\nSubject: long\n\n".to_vec();
    // A "From " inside a long line is no separator.
    let mut long = vec![b'y'; CHUNK * 3 + 17];
    long[CHUNK..CHUNK + 5].copy_from_slice(b"From ");
    file.extend_from_slice(&long);
    file.extend_from_slice(b"\nFrom a@b Sat Jan  3 01:05:35 1996\nSubject: next\n\nx\n");
    let messages = read_all(&file, LIMIT);
    assert_eq!(messages.len(), 2);
    let body = &messages[0].bytes[b"Subject: long\r\n\r\n".len()..];
    assert_eq!(&body[..long.len()], &long[..]);
    assert_eq!(messages[1].bytes, b"Subject: next\r\n\r\nx\r\n");
}

#[test]
fn a_crlf_split_between_two_pieces_stays_one_line_end() {
    let mut file = b"From a@b Sat Jan  3 01:05:34 1996\r\nSubject: long\r\n\r\n".to_vec();
    let long = vec![b'z'; CHUNK - 1];
    file.extend_from_slice(&long);
    file.extend_from_slice(b"\r\nend\r\n");
    let messages = read_all(&file, LIMIT);
    let mut expected = b"Subject: long\r\n\r\n".to_vec();
    expected.extend_from_slice(&long);
    expected.extend_from_slice(b"\r\nend\r\n");
    assert_eq!(messages[0].bytes, expected);
}

#[test]
fn binary_attachments_pass_through_unchanged() {
    let binary: Vec<u8> = (0..=255u8).filter(|&byte| byte != b'\n').collect();
    let mut file = b"From a@b Sat Jan  3 01:05:34 1996\nContent-Type: application/octet-stream\n\
Content-Transfer-Encoding: binary\n\n"
        .to_vec();
    file.extend_from_slice(&binary);
    file.extend_from_slice(b"\n");
    let messages = read_all(&file, LIMIT);
    assert_eq!(messages.len(), 1);
    assert!(
        messages[0]
            .bytes
            .windows(binary.len())
            .any(|window| window == &binary[..])
    );
}

#[test]
fn malformed_messages_are_still_handed_out() {
    let file = b"From a@b Sat Jan  3 01:05:34 1996\n\xff\xfe garbage without header\n\n\
From a@b Sat Jan  3 01:05:35 1996\n\
From b@c Sat Jan  3 01:05:36 1996\nSubject: last\n";
    let messages = read_all(file, LIMIT);
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].bytes, b"\xff\xfe garbage without header\r\n");
    assert_eq!(messages[1].bytes, b"");
    assert_eq!(messages[2].bytes, b"Subject: last\r\n");
}

#[test]
fn a_last_line_without_line_end_is_kept() {
    let messages = read_all(
        b"From a@b Sat Jan  3 01:05:34 1996\nSubject: x\n\nend",
        LIMIT,
    );
    assert_eq!(messages[0].bytes, b"Subject: x\r\n\r\nend");
}

#[test]
fn flags_come_from_status_fields() {
    let flags = mbox_flags(b"Status: RO\r\nX-Status: AF\r\nSubject: s\r\n\r\nStatus: U\r\n");
    assert_eq!(flags.flags, ["\\Seen", "\\Answered", "\\Flagged"]);
    assert!(!flags.deleted);
    let unread = mbox_flags(b"Status: O\nSubject: s\n\nX-Status: F\n");
    assert!(unread.flags.is_empty(), "fields of the body do not count");
    let mozilla = mbox_flags(b"X-Mozilla-Status: 1005\r\n\r\n");
    assert_eq!(mozilla.flags, ["\\Seen", "\\Flagged", "$Forwarded"]);
    assert!(mbox_flags(b"X-Mozilla-Status: 0009\r\n\r\n").deleted);
    assert!(mbox_flags(b"X-Status: D\r\n\r\n").deleted);
}

#[test]
fn written_messages_read_back_byte_for_byte() {
    let first =
        b"Subject: one\r\nFrom: a@b\r\n\r\nFrom the start\r\n>From quoted\r\nend\r\n".to_vec();
    let second = b"Subject: two\r\n\r\n-----BEGIN PGP MESSAGE-----\r\nabc\r\n".to_vec();
    let mut file = Vec::new();
    let seen = ["\\Seen".to_owned(), "\\Flagged".to_owned()];
    write_mbox_message(&mut file, "a@b", 820_631_134, &seen, &first).unwrap();
    write_mbox_message(&mut file, "", 820_631_135, &[], &second).unwrap();
    let text = String::from_utf8(file.clone()).unwrap();
    assert!(text.starts_with("From a@b Wed Jan  3 01:05:34 1996\nStatus: RO\nX-Status: F\n"));
    assert!(
        text.contains("\n>From the start\n>>From quoted\n"),
        "{text}"
    );
    assert!(text.contains("From MAILER-DAEMON Wed Jan  3 01:05:35 1996\nStatus: O\n"));
    let messages = read_all(&file, LIMIT);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].internal_date, Some(820_631_134));
    let mut expected = b"Status: RO\r\nX-Status: F\r\n".to_vec();
    expected.extend_from_slice(&first);
    assert_eq!(messages[0].bytes, expected);
    assert_eq!(
        mbox_flags(&messages[0].bytes).flags,
        ["\\Seen", "\\Flagged"]
    );
    assert!(messages[1].bytes.ends_with(&second));
}

#[test]
fn written_messages_replace_their_old_status() {
    let message = b"Status: O
X-Status: D
Subject: old

Status: body
"
    .to_vec();
    let mut file = Vec::new();
    write_mbox_message(&mut file, "a@b", 0, &["\\Seen".to_owned()], &message).unwrap();
    let text = String::from_utf8(file).unwrap();
    assert_eq!(
        text,
        "From a@b Thu Jan  1 00:00:00 1970\nStatus: RO\nSubject: old\n\nStatus: body\n\n"
    );
}

#[test]
fn asctime_pads_the_day() {
    assert_eq!(asctime(0), "Thu Jan  1 00:00:00 1970");
    assert_eq!(asctime(1_765_000_000), "Sat Dec  6 05:46:40 2025");
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    /// Bytes rich in what the reader looks for: separators, quotes, line ends.
    fn mbox_bytes() -> impl Strategy<Value = Vec<u8>> {
        let piece = prop_oneof![
            Just(b"From a@b Sat Jan  3 01:05:34 1996\n".to_vec()),
            Just(b"From ".to_vec()),
            Just(b">".to_vec()),
            Just(b"\n".to_vec()),
            Just(b"\r\n".to_vec()),
            Just(b"\r".to_vec()),
            Just(b"Subject: s\n".to_vec()),
            proptest::collection::vec(any::<u8>(), 0..40),
        ];
        proptest::collection::vec(piece, 0..60).prop_map(|pieces| pieces.concat())
    }

    /// A body line: any bytes but line ends.
    fn line() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            proptest::collection::vec(any::<u8>(), 0..30),
            "(>{0,3})From [ -~]{0,20}".prop_map(String::into_bytes),
        ]
        .prop_map(|line| {
            line.into_iter()
                .filter(|b| *b != b'\n' && *b != b'\r')
                .collect()
        })
    }

    proptest! {
        #[test]
        fn any_file_reads_without_panic_and_within_the_limit(file in mbox_bytes()) {
            let mut reader = MboxReader::new(&file[..], 64);
            let mut count = 0;
            while let Ok(Some(message)) = reader.next_message() {
                prop_assert!(message.bytes.len() <= 64);
                count += 1;
                prop_assert!(count <= file.len() + 1);
            }
        }

        #[test]
        fn written_messages_read_back(
            bodies in proptest::collection::vec(proptest::collection::vec(line(), 0..8), 1..5),
            dates in proptest::collection::vec(0i64..4_000_000_000, 5),
        ) {
            let messages: Vec<Vec<u8>> = bodies
                .iter()
                .map(|lines| {
                    let mut message = b"Subject: p\r\n\r\n".to_vec();
                    for line in lines {
                        message.extend_from_slice(line);
                        message.extend_from_slice(b"\r\n");
                    }
                    message
                })
                .collect();
            let mut file = Vec::new();
            for (message, date) in messages.iter().zip(&dates) {
                write_mbox_message(&mut file, "a@b", *date, &[], message).unwrap();
            }
            let read = read_all(&file, LIMIT);
            prop_assert_eq!(read.len(), messages.len());
            for ((back, message), date) in read.iter().zip(&messages).zip(&dates) {
                let mut expected = b"Status: O\r\n".to_vec();
                expected.extend_from_slice(message);
                prop_assert_eq!(&back.bytes, &expected);
                prop_assert_eq!(back.internal_date, Some(*date));
            }
        }
    }
}
