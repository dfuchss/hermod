//! Mbox files: a streaming reader (mboxrd, which also reads mboxo) and an mboxrd writer.
//!
//! Own code, not `mail_parser::mailbox::mbox`: that iterator keeps each message whole in
//! memory with no limit (one hostile 10 GiB "message" would take it all), and it reads neither
//! flags nor a separator line whose date has a zone. This reader holds at most the size limit
//! of one message plus one line chunk, and skips the bytes of a message beyond the limit while
//! still finding the next one.
//!
//! Reading:
//! - A message starts at a separator line: `From ` at the start of a line followed by a date
//!   (asctime, optionally with a weekday and a numeric zone before or after the year, as Gmail
//!   writes it). A `From ` line without such a date is a line of the message (mboxo files do
//!   not escape them).
//! - Lines quoted as `>From `, `>>From `, ... lose one `>` (mboxrd).
//! - Line ends may be LF or CRLF; messages come out with CRLF, as IMAP wants them.
//! - The blank line a writer puts before the next separator is dropped.

use mail_parser::DateTime;
use std::io::{self, BufRead, Write};

/// How much of a line is looked at in one piece; a longer line goes on in the next piece.
const CHUNK: usize = 64 * 1024;

/// A separator line longer than this is a line of the message.
const MAX_SEPARATOR: usize = 1000;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// One message of an mbox file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MboxMessage {
    /// Its place in the file, from 1.
    pub index: usize,
    /// The date of its separator line (Unix seconds), if it had a valid one.
    pub internal_date: Option<i64>,
    /// The message with CRLF line ends; empty if it is [`MboxMessage::too_large`].
    pub bytes: Vec<u8>,
    /// Its size in the file (LF or CRLF as there, after unescaping).
    pub size: u64,
    /// Larger than the reader's limit: its bytes were skipped.
    pub too_large: bool,
}

/// Reads the messages of an mbox file one at a time.
pub struct MboxReader<R> {
    reader: R,
    limit: usize,
    /// The separator that starts the next message, once it was read.
    next_separator: Option<Separator>,
    index: usize,
    /// The next piece read starts a line.
    at_line_start: bool,
    /// Bytes read from the file so far.
    position: u64,
    finished: bool,
}

/// A separator line: the date it gives (None if it is out of range).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Separator(Option<i64>);

/// A piece of a line: all of it, or [`CHUNK`] bytes of a longer one.
struct Piece {
    bytes: Vec<u8>,
    starts_line: bool,
}

impl<R: BufRead> MboxReader<R> {
    /// Reads `reader`, keeping messages up to `limit` bytes (larger ones are reported as
    /// [`MboxMessage::too_large`] without their bytes).
    pub fn new(reader: R, limit: usize) -> Self {
        Self {
            reader,
            limit,
            next_separator: None,
            index: 0,
            at_line_start: true,
            position: 0,
            finished: false,
        }
    }

    /// How many bytes of the file were read so far (for progress).
    pub fn position(&self) -> u64 {
        self.position
    }

    /// The next message; None at the end. A file that does not start with a separator line
    /// (after blank lines) is not an mbox file: [`io::ErrorKind::InvalidData`].
    pub fn next_message(&mut self) -> io::Result<Option<MboxMessage>> {
        if self.finished {
            return Ok(None);
        }
        let next = match self.next_separator.take() {
            Some(separator) => Some(separator),
            None => self.first_separator()?,
        };
        let Some(Separator(date)) = next else {
            self.finished = true;
            return Ok(None);
        };
        self.index += 1;
        let mut message = Collected::new(self.limit);
        while let Some(piece) = self.piece()? {
            if piece.starts_line
                && let Some(next) = separator(&piece.bytes)
            {
                self.next_separator = Some(next);
                return Ok(Some(message.finish(self.index, date)));
            }
            message.push(&piece);
        }
        self.finished = true;
        Ok(Some(message.finish(self.index, date)))
    }

    /// Skips blank lines up to the first separator: its date (None: an empty file).
    fn first_separator(&mut self) -> io::Result<Option<Separator>> {
        while let Some(piece) = self.piece()? {
            if piece.bytes.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            if let Some(separator) = piece.starts_line.then(|| separator(&piece.bytes)).flatten() {
                return Ok(Some(separator));
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "this is not an mbox file: it does not start with a \"From \" line",
            ));
        }
        Ok(None)
    }

    /// The next line, or the next [`CHUNK`] of a longer one; None at the end of the file.
    fn piece(&mut self) -> io::Result<Option<Piece>> {
        let mut bytes = Vec::new();
        loop {
            let buffer = match self.reader.fill_buf() {
                Ok(buffer) => buffer,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            if buffer.is_empty() {
                break;
            }
            let room = CHUNK - bytes.len();
            let (taken, line_ends) = match buffer.iter().take(room).position(|&b| b == b'\n') {
                Some(end) => (end + 1, true),
                None => (buffer.len().min(room), false),
            };
            bytes.extend_from_slice(&buffer[..taken]);
            self.reader.consume(taken);
            self.position += taken as u64;
            if line_ends || bytes.len() == CHUNK {
                break;
            }
        }
        if bytes.is_empty() {
            return Ok(None);
        }
        let starts_line = self.at_line_start;
        self.at_line_start = bytes.ends_with(b"\n");
        Ok(Some(Piece { bytes, starts_line }))
    }
}

/// A message being read.
struct Collected {
    bytes: Vec<u8>,
    size: u64,
    limit: usize,
    too_large: bool,
}

impl Collected {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            size: 0,
            limit,
            too_large: false,
        }
    }

    fn push(&mut self, piece: &Piece) {
        let line = if piece.starts_line {
            unescaped(&piece.bytes)
        } else {
            &piece.bytes
        };
        self.size += line.len() as u64;
        if self.too_large {
            return;
        }
        // CRLF can make a message a little larger than in the file: counted as it is stored.
        if self.bytes.len() + line.len() + 1 > self.limit {
            self.too_large = true;
            self.bytes = Vec::new();
            return;
        }
        match line.strip_suffix(b"\n") {
            Some(text) => {
                let text = text.strip_suffix(b"\r").unwrap_or(text);
                // The CR of a CRLF may have ended the piece before.
                if text.is_empty() && !piece.starts_line && self.bytes.ends_with(b"\r") {
                    self.bytes.pop();
                }
                self.bytes.extend_from_slice(text);
                self.bytes.extend_from_slice(b"\r\n");
            }
            None => self.bytes.extend_from_slice(line),
        }
    }

    fn finish(mut self, index: usize, internal_date: Option<i64>) -> MboxMessage {
        // The blank line before the next separator belongs to the file, not the message.
        if self.bytes.ends_with(b"\r\n\r\n") {
            self.bytes.truncate(self.bytes.len() - 2);
        }
        MboxMessage {
            index,
            internal_date,
            bytes: self.bytes,
            size: self.size,
            too_large: self.too_large,
        }
    }
}

/// The line with one `>` less if it is a quoted `From ` line (`>From `, `>>From `, ...).
fn unescaped(line: &[u8]) -> &[u8] {
    let quotes = line.iter().take_while(|&&byte| byte == b'>').count();
    if quotes > 0 && line[quotes..].starts_with(b"From ") {
        &line[1..]
    } else {
        line
    }
}

/// The separator if `line` is one (`From <sender> <date>`).
fn separator(line: &[u8]) -> Option<Separator> {
    if line.len() > MAX_SEPARATOR {
        return None;
    }
    let rest = line.strip_prefix(b"From ")?;
    let text = std::str::from_utf8(rest).ok()?;
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let start = (0..tokens.len()).find(|&at| is_date_start(&tokens[at..]))?;
    parse_date(&tokens[start..])
}

/// Whether `tokens` start with a month, a day and a time.
fn is_date_start(tokens: &[&str]) -> bool {
    matches!(tokens, [month, day, time, ..]
        if month_number(month).is_some() && day.parse::<u8>().is_ok() && time.contains(':'))
}

fn month_number(name: &str) -> Option<u8> {
    let found = MONTHS
        .iter()
        .position(|month| month.eq_ignore_ascii_case(name))?;
    u8::try_from(found + 1).ok()
}

/// The separator of the date `Mon DD HH:MM[:SS] [zone] YYYY [zone]`: one without a date if
/// it has a year but is out of range, None if it has no year (then it is no separator).
fn parse_date(tokens: &[&str]) -> Option<Separator> {
    let [month, day, time, rest @ ..] = tokens else {
        return None;
    };
    let year: u16 = rest
        .iter()
        .find(|token| token.len() == 4 && token.bytes().all(|b| b.is_ascii_digit()))?
        .parse()
        .ok()?;
    let mut clock = time.split(':').map(str::parse::<u8>);
    let mut date = DateTime {
        year,
        month: month_number(month).unwrap_or(0),
        day: day.parse().unwrap_or(0),
        hour: clock.next().and_then(Result::ok).unwrap_or(u8::MAX),
        minute: clock.next().and_then(Result::ok).unwrap_or(u8::MAX),
        second: clock.next().and_then(Result::ok).unwrap_or(0),
        tz_before_gmt: false,
        tz_hour: 0,
        tz_minute: 0,
    };
    if let Some(zone) = rest.iter().find_map(|token| zone_offset(token)) {
        (date.tz_before_gmt, date.tz_hour, date.tz_minute) = zone;
    }
    Some(Separator(date.is_valid().then(|| date.to_timestamp())))
}

/// `+0100` or `-0500`: (west of UTC, hours, minutes).
fn zone_offset(token: &str) -> Option<(bool, u8, u8)> {
    let (west, digits) = match token.as_bytes().first()? {
        b'+' => (false, &token[1..]),
        b'-' => (true, &token[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((west, digits[..2].parse().ok()?, digits[2..].parse().ok()?))
}

/// The IMAP flags an mbox writer left in the header (`Status`, `X-Status`,
/// `X-Mozilla-Status`), and whether it marked the message deleted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MboxFlags {
    pub flags: Vec<String>,
    /// Deleted but not yet removed from the file (`X-Status: D`, Thunderbird's expunged bit).
    pub deleted: bool,
}

/// Reads the flags from the header of `message` (the first field of each name counts).
pub fn mbox_flags(message: &[u8]) -> MboxFlags {
    let header = header_block(message);
    let mut result = MboxFlags::default();
    let mut add = |flag: &str| {
        if !result.flags.iter().any(|known| known == flag) {
            result.flags.push(flag.to_owned());
        }
    };
    if let Some(status) = header_field(header, "Status")
        && status.contains('R')
    {
        add("\\Seen");
    }
    let x_status = header_field(header, "X-Status").unwrap_or_default();
    for (letter, flag) in [('A', "\\Answered"), ('F', "\\Flagged"), ('T', "\\Draft")] {
        if x_status.contains(letter) {
            add(flag);
        }
    }
    let mozilla = header_field(header, "X-Mozilla-Status")
        .and_then(|value| u32::from_str_radix(value.trim(), 16).ok())
        .unwrap_or(0);
    for (bit, flag) in [
        (0x1, "\\Seen"),
        (0x2, "\\Answered"),
        (0x4, "\\Flagged"),
        (0x1000, "$Forwarded"),
    ] {
        if mozilla & bit != 0 {
            add(flag);
        }
    }
    result.deleted = x_status.contains('D') || mozilla & 0x8 != 0;
    result
}

/// The header of a message: up to its first empty line.
fn header_block(message: &[u8]) -> &[u8] {
    let end = message
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .or_else(|| message.windows(2).position(|window| window == b"\n\n"))
        .unwrap_or(message.len());
    &message[..end]
}

/// The value of the first field `name` (unfolded lines are enough for these short fields).
fn header_field<'a>(header: &'a [u8], name: &str) -> Option<&'a str> {
    header.split(|&byte| byte == b'\n').find_map(|line| {
        let line = std::str::from_utf8(line).ok()?;
        let (field, value) = line.split_once(':')?;
        field
            .trim_end()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim())
    })
}

/// Writes one message to an mboxrd file: the separator line (`From <sender> <date>`), the
/// flags as `Status` and `X-Status` fields, then the message with LF line ends and every
/// `From ` line (also a quoted one) quoted once more, and a blank line. The bytes are not
/// otherwise changed: encrypted mail stays encrypted.
pub fn write_mbox_message(
    out: &mut impl Write,
    sender: &str,
    internal_date: i64,
    flags: &[String],
    message: &[u8],
) -> io::Result<()> {
    writeln!(
        out,
        "From {} {}",
        separator_sender(sender),
        asctime(internal_date)
    )?;
    let has = |flag: &str| flags.iter().any(|known| known.eq_ignore_ascii_case(flag));
    let status = if has("\\Seen") { "RO" } else { "O" };
    writeln!(out, "Status: {status}")?;
    let x_status: String = [('A', "\\Answered"), ('F', "\\Flagged"), ('T', "\\Draft")]
        .iter()
        .filter(|(_, flag)| has(flag))
        .map(|(letter, _)| *letter)
        .collect();
    if !x_status.is_empty() {
        writeln!(out, "X-Status: {x_status}")?;
    }
    let mut header = true;
    for line in message.split_inclusive(|&byte| byte == b'\n') {
        let text = line.strip_suffix(b"\n").unwrap_or(line);
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        header = header && !text.is_empty();
        // The flags written above replace the message's own.
        if header && is_status_field(text) {
            continue;
        }
        let quotes = text.iter().take_while(|&&byte| byte == b'>').count();
        if text[quotes..].starts_with(b"From ") {
            out.write_all(b">")?;
        }
        out.write_all(text)?;
        out.write_all(b"\n")?;
    }
    out.write_all(b"\n")
}

/// Whether a header line is one of the mbox flag fields (Status, X-Status, X-Mozilla-Status).
fn is_status_field(line: &[u8]) -> bool {
    [
        "status:",
        "x-status:",
        "x-mozilla-status:",
        "x-mozilla-status2:",
    ]
    .iter()
    .any(|name| {
        line.len() >= name.len() && line[..name.len()].eq_ignore_ascii_case(name.as_bytes())
    })
}

/// The sender of a separator line: one word, `MAILER-DAEMON` if there is none.
fn separator_sender(sender: &str) -> String {
    let word: String = sender.chars().filter(char::is_ascii_graphic).collect();
    if word.is_empty() {
        "MAILER-DAEMON".to_owned()
    } else {
        word
    }
}

/// `Sat Jan  3 01:05:34 1996` (UTC), the date of a separator line.
pub fn asctime(timestamp: i64) -> String {
    let date = DateTime::from_timestamp(timestamp);
    format!(
        "{} {} {:>2} {:02}:{:02}:{:02} {}",
        WEEKDAYS[usize::from(date.day_of_week() % 7)],
        MONTHS[usize::from(date.month.clamp(1, 12) - 1)],
        date.day,
        date.hour,
        date.minute,
        date.second,
        date.year
    )
}

#[cfg(test)]
mod tests;
