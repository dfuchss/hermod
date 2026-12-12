//! The last resort: common server names under the domain, probed in parallel. A probe only
//! connects, completes the TLS handshake (certificate checked) and reads the greeting (SMTP:
//! also EHLO, and STARTTLS on port 587); it never logs in. What answers is a guess the user
//! has to check. Besides the domain's own names, its first mail exchangers are probed: a
//! hosted domain's `mail.<domain>` often presents only the hoster's certificate (rightly
//! refused), while the exchanger's own name has a valid one. Such a host lies outside the
//! domain and is flagged for the user (see `trust`), since MX records can be forged.

use super::net::{Failure, Network};
use futures_util::future::join_all;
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

/// The most mail exchangers probed, in order of preference.
pub(crate) const MAX_EXCHANGERS: usize = 2;

/// The host names to probe, best first, each once: `prefixes` under `domain`, then the first
/// [`MAX_EXCHANGERS`] of the domain's mail `exchangers`.
fn hosts(prefixes: &[&str], domain: &str, exchangers: &[String]) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    let named = prefixes.iter().map(|prefix| format!("{prefix}.{domain}"));
    for host in named.chain(exchangers.iter().take(MAX_EXCHANGERS).cloned()) {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

/// The incoming candidates, best first.
fn incoming(domain: &str, exchangers: &[String]) -> Vec<Answered> {
    hosts(&["imap", "mail"], domain, exchangers)
        .into_iter()
        .map(|host| Answered {
            protocol: MailProtocol::Imap,
            host,
            port: 993,
            starttls: false,
        })
        .collect()
}

/// The submission candidates, best first: each host with implicit TLS, then with STARTTLS.
fn outgoing(domain: &str, exchangers: &[String]) -> Vec<Answered> {
    hosts(&["smtp"], domain, exchangers)
        .into_iter()
        .flat_map(|host| {
            [(465, false), (587, true)].map(|(port, starttls)| Answered {
                protocol: MailProtocol::Smtp,
                host: host.clone(),
                port,
                starttls,
            })
        })
        .collect()
}

/// Probes every candidate at once within the probe limit: the common names under `domain`,
/// then its first mail `exchangers` (a hosted domain's own names often carry the hoster's
/// certificate, its mail exchanger one of its own). The best incoming and outgoing server
/// that answered.
pub(crate) async fn guess(
    network: &Network,
    domain: &str,
    exchangers: &[String],
) -> (Option<Answered>, Option<Answered>) {
    let limit = network.limits.probe;
    let within = |candidate: Answered| async move {
        match tokio::time::timeout(limit, probe(network, &candidate)).await {
            Ok(Ok(())) => Some(candidate),
            _ => None,
        }
    };
    let all = |candidates: Vec<Answered>| {
        join_all(
            candidates
                .into_iter()
                .map(|candidate| Box::pin(within(candidate))),
        )
    };
    let (incoming, outgoing) = tokio::join!(
        all(incoming(domain, exchangers)),
        all(outgoing(domain, exchangers))
    );
    let best = |answered: Vec<Option<Answered>>| answered.into_iter().flatten().next();
    (best(incoming), best(outgoing))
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

    #[test]
    fn candidates_add_the_first_mail_exchangers_once_each() {
        let exchangers = [
            "mail.example.com".to_owned(),
            "mx1.hosting.example".to_owned(),
            "mx2.hosting.example".to_owned(),
        ];
        let hosts_of = |candidates: Vec<Answered>| -> Vec<(String, u16)> {
            candidates
                .into_iter()
                .map(|candidate| (candidate.host, candidate.port))
                .collect()
        };
        let pair = |host: &str, port| (host.to_owned(), port);
        assert_eq!(
            hosts_of(incoming("example.com", &exchangers)),
            [
                pair("imap.example.com", 993),
                pair("mail.example.com", 993),
                pair("mx1.hosting.example", 993)
            ]
        );
        assert_eq!(
            hosts_of(outgoing("example.com", &exchangers)),
            [
                pair("smtp.example.com", 465),
                pair("smtp.example.com", 587),
                pair("mail.example.com", 465),
                pair("mail.example.com", 587),
                pair("mx1.hosting.example", 465),
                pair("mx1.hosting.example", 587)
            ]
        );
    }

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
