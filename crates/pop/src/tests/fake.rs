//! An in-process POP3 server for the tests. It runs over any stream, so most tests use a
//! real loopback `TcpListener` and the timing tests use an in-memory pipe under tokio's
//! virtual time.

use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// Byte-stuffs a message the way a server sends it, and appends the `.` terminator line. A
/// message without a final line break gets one first.
pub(super) fn dot_stuff(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len() + 8);
    let mut at_line_start = true;
    for &byte in message {
        if at_line_start && byte == b'.' {
            out.push(b'.');
        }
        out.push(byte);
        at_line_start = byte == b'\n';
    }
    if !at_line_start {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

#[derive(Clone)]
pub(super) struct Fake {
    pub(super) password: &'static str,
    /// The line sent for a wrong password.
    pub(super) refusal: &'static str,
    pub(super) messages: Vec<Vec<u8>>,
    /// Send `RETR` bodies in chunks of this size, sleeping between them.
    pub(super) slow_retr: Option<(usize, Duration)>,
    /// Go silent on this command (the connection stays open).
    pub(super) stall_on: Option<&'static str>,
    /// Close the connection on this command.
    pub(super) drop_on: Option<&'static str>,
    /// Message numbers deleted by a session that ended with `QUIT`.
    pub(super) committed: Arc<Mutex<Vec<u32>>>,
}

/// What one connection has done so far.
#[derive(Default)]
struct Login {
    user_seen: bool,
    deleted: Vec<u32>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            password: "secret",
            refusal: "-ERR [AUTH] invalid password",
            messages: Vec::new(),
            slow_retr: None,
            stall_on: None,
            drop_on: None,
            committed: Arc::default(),
        }
    }
}

impl Fake {
    /// Serves one connection on a loopback port and returns the port.
    pub(super) async fn listen(self) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            self.serve(stream).await;
        });
        port
    }

    /// Serves one connection until it ends.
    pub(super) async fn serve(self, stream: impl AsyncRead + AsyncWrite + Unpin) {
        let _ = self.run(stream).await;
    }

    async fn run(&self, stream: impl AsyncRead + AsyncWrite + Unpin) -> std::io::Result<()> {
        let mut stream = BufReader::new(stream);
        stream.write_all(b"+OK fake POP3 ready\r\n").await?;
        let mut state = Login::default();
        let mut line = String::new();
        loop {
            line.clear();
            if stream.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            let mut words = line.split_whitespace();
            let command = words.next().unwrap_or("").to_ascii_uppercase();
            let argument = words.next().unwrap_or("");
            if self.drop_on == Some(command.as_str()) {
                return Ok(());
            }
            if self.stall_on == Some(command.as_str()) {
                std::future::pending::<()>().await;
            }
            let ended = self
                .answer(&mut stream, &command, argument, &mut state)
                .await?;
            if ended {
                return Ok(());
            }
        }
    }

    /// Answers one command; true after `QUIT`.
    async fn answer<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: &mut BufReader<S>,
        command: &str,
        argument: &str,
        state: &mut Login,
    ) -> std::io::Result<bool> {
        let number: usize = argument.parse().unwrap_or(0);
        let message = self.messages.get(number.wrapping_sub(1));
        let reply: Vec<u8> = match command {
            "USER" => {
                state.user_seen = true;
                b"+OK\r\n".to_vec()
            }
            "PASS" if state.user_seen && argument == self.password => b"+OK logged in\r\n".to_vec(),
            "PASS" => format!("{}\r\n", self.refusal).into_bytes(),
            "CAPA" => b"+OK\r\nUSER\r\nUIDL\r\nTOP\r\n.\r\n".to_vec(),
            "STLS" => b"-ERR no TLS here\r\n".to_vec(),
            "STAT" => format!("+OK {} 1234\r\n", self.messages.len()).into_bytes(),
            // More after the size, which RFC 1939 allows.
            "LIST" => self.listing(|index, body| format!("{index} {} extra", body.len())),
            "UIDL" => self.listing(|index, _| format!("{index} uid-{index}")),
            "RETR" | "TOP" if message.is_some() => {
                return self
                    .send_message(stream, message.map_or(&[][..], Vec::as_slice))
                    .await;
            }
            "DELE" if message.is_some() => {
                state.deleted.push(u32::try_from(number).unwrap_or(0));
                b"+OK marked\r\n".to_vec()
            }
            "QUIT" => {
                self.committed
                    .lock()
                    .expect("lock")
                    .extend(state.deleted.iter());
                stream.write_all(b"+OK bye\r\n").await?;
                return Ok(true);
            }
            _ => b"-ERR no such message\r\n".to_vec(),
        };
        stream.write_all(&reply).await?;
        Ok(false)
    }

    fn listing(&self, entry: impl Fn(usize, &[u8]) -> String) -> Vec<u8> {
        let mut out = b"+OK\r\n".to_vec();
        for (index, body) in self.messages.iter().enumerate() {
            out.extend_from_slice(entry(index + 1, body).as_bytes());
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b".\r\n");
        out
    }

    async fn send_message<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: &mut BufReader<S>,
        message: &[u8],
    ) -> std::io::Result<bool> {
        stream.write_all(b"+OK message follows\r\n").await?;
        let stuffed = dot_stuff(message);
        match self.slow_retr {
            Some((chunk, pause)) => {
                for piece in stuffed.chunks(chunk) {
                    stream.write_all(piece).await?;
                    stream.flush().await?;
                    tokio::time::sleep(pause).await;
                }
            }
            None => stream.write_all(&stuffed).await?,
        }
        Ok(false)
    }
}
