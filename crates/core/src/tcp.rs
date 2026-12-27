//! TCP connections for the mail crates with Happy Eyeballs (RFC 8305): a host with IPv6 and
//! IPv4 addresses on a network where one of the two leads nowhere is reached over the other
//! after a moment, instead of after the system's connect timeout.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::{TcpStream, ToSocketAddrs, lookup_host};
use tokio::task::JoinSet;
use tokio::time::timeout;

/// How long an attempt runs alone before the next address is tried next to it (the
/// "Connection Attempt Delay" RFC 8305 recommends).
const ATTEMPT_DELAY: Duration = Duration::from_millis(250);

/// Connects to the first address of `address` (e.g. `(host, port)`) that answers. It has no
/// time limit of its own: the caller sets one.
pub async fn connect(address: impl ToSocketAddrs) -> io::Result<TcpStream> {
    let addresses = lookup_host(address).await?.collect();
    race(interleave(addresses), TcpStream::connect).await
}

/// `addresses` with the two address families taking turns, starting with the family the
/// resolver put first; within a family the resolver's order stays.
fn interleave(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let starts_with_ipv6 = addresses.first().is_some_and(SocketAddr::is_ipv6);
    let (preferred, other): (Vec<_>, Vec<_>) = addresses
        .into_iter()
        .partition(|address| address.is_ipv6() == starts_with_ipv6);
    let mut other = other.into_iter();
    let mut interleaved = Vec::new();
    for address in preferred {
        interleaved.push(address);
        interleaved.extend(other.next());
    }
    interleaved.extend(other);
    interleaved
}

/// Runs `attempt` for each address in turn, the next one once an attempt failed or after
/// [`ATTEMPT_DELAY`], and returns the first success; the other attempts are dropped. If all
/// fail, the error is the last one, but a refused connection wins over the others: it says
/// that the host was reached.
async fn race<T, A>(addresses: Vec<SocketAddr>, attempt: impl Fn(SocketAddr) -> A) -> io::Result<T>
where
    T: Send + 'static,
    A: Future<Output = io::Result<T>> + Send + 'static,
{
    let mut waiting = addresses.into_iter();
    let mut running = JoinSet::new();
    let mut failure = io::Error::new(
        io::ErrorKind::NotFound,
        "failed to lookup address: the host has no address",
    );
    loop {
        if let Some(address) = waiting.next() {
            running.spawn(attempt(address));
        }
        let finished = if waiting.as_slice().is_empty() {
            running.join_next().await
        } else if let Ok(finished) = timeout(ATTEMPT_DELAY, running.join_next()).await {
            finished
        } else {
            continue;
        };
        let error = match finished {
            Some(Ok(Ok(connected))) => return Ok(connected),
            Some(Ok(Err(error))) => error,
            Some(Err(stopped)) => io::Error::other(stopped),
            None => return Err(failure),
        };
        if failure.kind() != io::ErrorKind::ConnectionRefused {
            failure = error;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::net::TcpListener;

    fn addresses(ips: &[&str]) -> Vec<SocketAddr> {
        ips.iter()
            .map(|ip| SocketAddr::new(ip.parse().unwrap(), 993))
            .collect()
    }

    async fn listener() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        (listener, address)
    }

    /// An address nobody listens at.
    async fn refusing_address() -> SocketAddr {
        listener().await.1
    }

    #[test]
    fn address_families_take_turns() {
        assert_eq!(
            interleave(addresses(&["::1", "::2", "::3", "10.0.0.1", "10.0.0.2"])),
            addresses(&["::1", "10.0.0.1", "::2", "10.0.0.2", "::3"])
        );
        assert_eq!(
            interleave(addresses(&["10.0.0.1", "::1", "::2", "::3"])),
            addresses(&["10.0.0.1", "::1", "::2", "::3"])
        );
        assert_eq!(
            interleave(addresses(&["10.0.0.2", "10.0.0.1"])),
            addresses(&["10.0.0.2", "10.0.0.1"])
        );
        assert_eq!(interleave(Vec::new()), []);
    }

    #[tokio::test]
    async fn a_refused_address_falls_through_to_the_next() {
        let refusing = refusing_address().await;
        let (_listener, open) = listener().await;

        let connected = connect([refusing, open].as_slice()).await.unwrap();

        assert_eq!(connected.peer_addr().unwrap(), open);
    }

    /// A black hole (a broken IPv6 route) only costs the delay.
    #[tokio::test]
    async fn a_hanging_attempt_does_not_block_the_next() {
        let hole = addresses(&["2001:db8::1"])[0];
        let (_listener, open) = listener().await;
        let attempt = move |address: SocketAddr| async move {
            if address == hole {
                std::future::pending::<()>().await;
            }
            TcpStream::connect(address).await
        };

        let connected = timeout(Duration::from_secs(10), race(vec![hole, open], attempt))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(connected.peer_addr().unwrap(), open);
    }

    #[tokio::test]
    async fn the_first_address_wins_if_it_answers() {
        let all = addresses(&["::1", "10.0.0.1"]);
        let connected = race(all.clone(), |address| async move { Ok(address) }).await;
        assert_eq!(connected.unwrap(), all[0]);
    }

    /// Forty failures would take ten seconds if each waited for the delay.
    #[tokio::test]
    async fn a_failure_starts_the_next_attempt_at_once() {
        let started = Instant::now();
        let all = vec![addresses(&["10.0.0.1"])[0]; 40];
        let outcome: io::Result<()> = race(all, |_| async {
            Err(io::Error::from(io::ErrorKind::HostUnreachable))
        })
        .await;
        assert_eq!(outcome.unwrap_err().kind(), io::ErrorKind::HostUnreachable);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn all_addresses_failing_is_an_error() {
        let all = [refusing_address().await, refusing_address().await];
        let error = connect(all.as_slice()).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
    }

    #[tokio::test]
    async fn a_refusal_is_reported_over_an_unreachable_address() {
        let all = addresses(&["10.0.0.1", "::1"]);
        let outcome: io::Result<()> = race(all, |address| async move {
            Err(io::Error::from(if address.is_ipv4() {
                io::ErrorKind::ConnectionRefused
            } else {
                io::ErrorKind::HostUnreachable
            }))
        })
        .await;
        assert_eq!(
            outcome.unwrap_err().kind(),
            io::ErrorKind::ConnectionRefused
        );
    }

    #[tokio::test]
    async fn no_address_is_an_error() {
        let none: [SocketAddr; 0] = [];
        let error = connect(none.as_slice()).await.unwrap_err();
        assert!(error.to_string().contains("no address"), "{error}");
    }
}
