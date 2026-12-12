//! Undoing the byte stuffing of a multi-line response as it arrives (RFC 1939, 3): a line
//! starting with `.` loses that dot, and the line `.` alone ends the response. Used to stream
//! a message to its destination piece by piece instead of holding it whole.

use std::io;

/// Where a multi-line response stands between two pieces of it.
#[derive(Debug)]
pub(crate) struct Unstuffer {
    /// The next byte starts a line.
    line_start: bool,
    /// The start of a line that began with `.`, until it is known whether it ends the response
    /// (at most `.\r\n`).
    held: Vec<u8>,
}

impl Unstuffer {
    pub(crate) fn new() -> Self {
        Self {
            line_start: true,
            held: Vec::with_capacity(3),
        }
    }

    /// Passes the content in `data` (the next bytes of the response) to `out`, each line with
    /// its line end; returns how many bytes of `data` the response took once its final line
    /// is among them (the rest is not the response's), None if it goes on.
    pub(crate) fn feed(
        &mut self,
        data: &[u8],
        out: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<Option<usize>> {
        let mut rest = data;
        while let Some((&first, tail)) = rest.split_first() {
            if self.line_start || !self.held.is_empty() {
                if self.held.is_empty() && first != b'.' {
                    self.line_start = false;
                    continue;
                }
                self.held.push(first);
                rest = tail;
                if matches!(self.held.as_slice(), b".\r\n" | b".\n") {
                    return Ok(Some(data.len() - rest.len()));
                }
                if first == b'\n' || self.held.len() == 3 {
                    // A stuffed line: its first dot goes.
                    out(&self.held[1..])?;
                    self.held.clear();
                    self.line_start = first == b'\n';
                }
            } else {
                let end = rest
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(rest.len(), |index| index + 1);
                out(&rest[..end])?;
                self.line_start = rest[end - 1] == b'\n';
                rest = &rest[end..];
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `pieces` one after the other; returns the content and where the response ended
    /// (piece index, bytes of it taken).
    fn unstuff(pieces: &[&[u8]]) -> (Vec<u8>, Option<(usize, usize)>) {
        let mut unstuffer = Unstuffer::new();
        let mut content = Vec::new();
        for (index, piece) in pieces.iter().enumerate() {
            let taken = unstuffer
                .feed(piece, &mut |bytes: &[u8]| {
                    content.extend_from_slice(bytes);
                    Ok(())
                })
                .unwrap();
            if let Some(taken) = taken {
                return (content, Some((index, taken)));
            }
        }
        (content, None)
    }

    #[test]
    fn stuffed_lines_lose_their_dot_and_the_final_line_ends_it() {
        let response: &[u8] = b"Subject: x\r\n\r\n..hidden\r\n.x\r\nend\n.\r\nnext";
        let (content, end) = unstuff(&[response]);
        assert_eq!(content, b"Subject: x\r\n\r\n.hidden\r\nx\r\nend\n" as &[u8]);
        assert_eq!(end, Some((0, response.len() - 4)));
    }

    #[test]
    fn pieces_may_split_anywhere() {
        let response: &[u8] = b"a\r\n..b\r\n\r\nc\r\n.\r\n";
        let whole = unstuff(&[response]).0;
        for split in 1..response.len() {
            let (first, second) = response.split_at(split);
            let (content, end) = unstuff(&[first, second]);
            assert_eq!(content, whole, "split at {split}");
            assert!(end.is_some(), "split at {split}");
        }
        // Byte by byte.
        let bytes: Vec<&[u8]> = response.chunks(1).collect();
        assert_eq!(unstuff(&bytes).0, whole);
        assert_eq!(whole, b"a\r\n.b\r\n\r\nc\r\n" as &[u8]);
    }

    #[test]
    fn a_response_without_its_final_line_goes_on() {
        assert_eq!(unstuff(&[b"abc\r\n.."]), (b"abc\r\n".to_vec(), None));
    }

    #[test]
    fn the_destination_may_stop_it() {
        let mut unstuffer = Unstuffer::new();
        let refused = unstuffer.feed(b"abc\r\n", &mut |_: &[u8]| {
            Err(io::Error::other("cancelled"))
        });
        assert!(refused.is_err());
    }
}
