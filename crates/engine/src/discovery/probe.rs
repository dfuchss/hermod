//! The last resort: common server names under the domain, probed in parallel. A probe only
//! connects, completes the TLS handshake (certificate checked) and reads the greeting (SMTP:
//! also EHLO, and STARTTLS on port 587); it never logs in. What answers is a guess the user
//! has to check.

use super::net::{Failure, Network};
use hermod_protocol::MailProtocol;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use url::Host;

/// The longest reply line read.
const MAX_LINE: usize = 1024;
/// The most lines of one SMTP reply.
const MAX_LINES: usize = 64;
/// EHLO with an address literal: names nothing about this computer.
const EHLO: &[u8] = b"EHLO [127.0.0.1]\r\n";

/// A server that answered a probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answered {
    pub protocol: MailProtocol,
    pub host: String,
    pub port: u16,
    pub starttls: bool,
}

/// The incoming candidates, best first.
fn incoming(domain: &str) -> [Answered; 2] {
    let imap = |host: String| Answered {
        protocol: MailProtocol::Imap,
        host,
        port: 993,
        starttls: false,
    };
    [
        imap(format!("imap.{domain}")),
        imap(format!("mail.{domain}")),
    ]
}

/// The submission candidates, best first.
fn outgoing(domain: &str) -> [Answered; 2] {
    let smtp = |port, starttls| Answered {
        protocol: MailProtocol::Smtp,
        host: format!("smtp.{domain}"),
        port,
        starttls,
    };
    [smtp(465, false), smtp(587, true)]
}

/// Probes every candidate at once within the probe limit; the best incoming and outgoing
/// server that answered.
pub(crate) async fn guess(network: &Network, domain: &str) -> (Option<Answered>, Option<Answered>) {
    let [first, second] = incoming(domain);
    let [tls, starttls] = outgoing(domain);
    let limit = network.limits.probe;
    let within = |candidate: Answered| async move {
        match tokio::time::timeout(limit, probe(network, &candidate)).await {
            Ok(Ok(())) => Some(candidate),
            _ => None,
        }
    };
    let (first, second, tls, starttls) = tokio::join!(
        Box::pin(within(first)),
        Box::pin(within(second)),
        Box::pin(within(tls)),
        Box::pin(within(starttls))
    );
    (first.or(second), tls.or(starttls))
}

async fn probe(network: &Network, candidate: &Answered) -> Result<(), Failure> {
    let host = Host::Domain(candidate.host.as_str());
    let tcp = network.connect(&host, candidate.port).await?;
    match (candidate.protocol, candidate.starttls) {
        (MailProtocol::Smtp, true) => {
            let mut plain = BufReader::new(tcp);
            starttls(&mut plain).await?;
            let stream = network.tls(&candidate.host, plain.into_inner()).await?;
            ehlo(&mut BufReader::new(stream)).await
        }
        (MailProtocol::Smtp, false) => {
            let mut secured = BufReader::new(network.tls(&candidate.host, tcp).await?);
            expect_smtp(&mut secured, "220").await?;
            ehlo(&mut secured).await
        }
        (MailProtocol::Imap | MailProtocol::Pop3, _) => {
            let mut secured = BufReader::new(network.tls(&candidate.host, tcp).await?);
            let greeting = read_line(&mut secured).await?;
            if greeting.starts_with("* OK") || greeting.starts_with("+OK") {
                Ok(())
            } else {
                Err(Failure::Network("not a mail server greeting".to_owned()))
            }
        }
    }
}

/// On a plain SMTP connection: the greeting, EHLO and STARTTLS, which must be offered and
/// accepted.
async fn starttls<S: AsyncRead + AsyncWrite + Unpin>(
    plain: &mut BufReader<S>,
) -> Result<(), Failure> {
    expect_smtp(plain, "220").await?;
    plain.write_all(EHLO).await.map_err(|error| io(&error))?;
    let features = expect_smtp(plain, "250").await?;
    let offered = features.iter().any(|line| {
        line.get(4..)
            .is_some_and(|word| word.trim().eq_ignore_ascii_case("STARTTLS"))
    });
    if !offered {
        return Err(Failure::Tls("no STARTTLS offered".to_owned()));
    }
    plain
        .write_all(b"STARTTLS\r\n")
        .await
        .map_err(|error| io(&error))?;
    expect_smtp(plain, "220").await?;
    Ok(())
}

/// EHLO on a secured SMTP connection, then QUIT.
async fn ehlo<S: AsyncRead + AsyncWrite + Unpin>(
    secured: &mut BufReader<S>,
) -> Result<(), Failure> {
    secured.write_all(EHLO).await.map_err(|error| io(&error))?;
    expect_smtp(secured, "250").await?;
    let _ = secured.write_all(b"QUIT\r\n").await;
    Ok(())
}

fn io(error: &std::io::Error) -> Failure {
    Failure::Network(error.to_string())
}

/// One line (CRLF or LF), at most [`MAX_LINE`] bytes.
async fn read_line<S: AsyncRead + Unpin>(stream: &mut BufReader<S>) -> Result<String, Failure> {
    let mut line = Vec::new();
    let mut limited = (&mut *stream).take(MAX_LINE as u64);
    limited
        .read_until(b'\n', &mut line)
        .await
        .map_err(|error| io(&error))?;
    if !line.ends_with(b"\n") {
        return Err(Failure::Network("no complete reply line".to_owned()));
    }
    Ok(String::from_utf8_lossy(&line).trim_end().to_owned())
}

/// An SMTP reply with `code` (all its lines), or a failure.
async fn expect_smtp<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut BufReader<S>,
    code: &str,
) -> Result<Vec<String>, Failure> {
    let mut lines = Vec::new();
    for _ in 0..MAX_LINES {
        let line = read_line(stream).await?;
        if !line.starts_with(code) {
            return Err(Failure::Network(format!(
                "unexpected SMTP reply {line:.40}"
            )));
        }
        let last = line.as_bytes().get(3) != Some(&b'-');
        lines.push(line);
        if last {
            return Ok(lines);
        }
    }
    Err(Failure::Network("an endless SMTP reply".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn smtp_replies_are_read_to_their_last_line() {
        let (client, mut server) = tokio::io::duplex(1024);
        server
            .write_all(b"250-smtp.example.com\r\n250-PIPELINING\r\n250 STARTTLS\r\n")
            .await
            .unwrap();
        let mut reader = BufReader::new(client);
        let lines = expect_smtp(&mut reader, "250").await.unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2], "250 STARTTLS");
    }

    #[tokio::test]
    async fn a_wrong_code_or_an_overlong_line_fails() {
        let (client, mut server) = tokio::io::duplex(4096);
        server.write_all(b"554 go away\r\n").await.unwrap();
        let mut reader = BufReader::new(client);
        assert!(expect_smtp(&mut reader, "220").await.is_err());

        let (client, mut server) = tokio::io::duplex(4096);
        server.write_all(&[b'2'; 2000]).await.unwrap();
        let mut reader = BufReader::new(client);
        assert!(read_line(&mut reader).await.is_err());
    }
}
