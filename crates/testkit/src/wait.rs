//! Waiting until a server in a container answers on its forwarded host port: the container's
//! log may say "ready" before the port forwarding of the Docker VM (e.g. colima) is in place.

use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;

const PATIENCE: Duration = Duration::from_mins(2);
const ATTEMPT: Duration = Duration::from_secs(5);

async fn retry<F, Fut>(what: &str, mut attempt: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let deadline = Instant::now() + PATIENCE;
    loop {
        let error = match timeout(ATTEMPT, attempt()).await {
            Ok(Ok(())) => return,
            Ok(Err(error)) => error,
            Err(_) => "timed out".to_owned(),
        };
        assert!(Instant::now() < deadline, "{what} never answered: {error}");
        sleep(Duration::from_millis(300)).await;
    }
}

/// Waits until a TLS server (trusting the test CA) sends its greeting on `host:port`.
pub(crate) async fn tls_greeting(host: &str, port: u16) {
    let config = Arc::new(hermod_core::test_roots::client_config().expect("TLS configuration"));
    retry(&format!("TLS port {port}"), || {
        let config = Arc::clone(&config);
        async move {
            let tcp = TcpStream::connect((host, port))
                .await
                .map_err(|error| error.to_string())?;
            let name = ServerName::try_from(host.to_owned()).map_err(|error| error.to_string())?;
            let mut tls = TlsConnector::from(config)
                .connect(name, tcp)
                .await
                .map_err(|error| error.to_string())?;
            let mut greeting = [0; 64];
            match tls.read(&mut greeting).await {
                Ok(read) if read > 0 => Ok(()),
                Ok(_) => Err("closed".to_owned()),
                Err(error) => Err(error.to_string()),
            }
        }
    })
    .await;
}

/// Waits until `GET path` on `127.0.0.1:port` gets an HTTP status from 200 to 399.
pub(crate) async fn http_ok(port: u16, path: &str) {
    retry(&format!("HTTP port {port}"), || async move {
        let mut tcp = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|error| error.to_string())?;
        let request = format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n");
        tcp.write_all(request.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        let mut answer = Vec::new();
        tcp.read_to_end(&mut answer)
            .await
            .map_err(|error| error.to_string())?;
        let status_line = String::from_utf8_lossy(&answer)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned();
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        if (200..400).contains(&status) {
            Ok(())
        } else {
            Err(format!("answered {status_line:?}"))
        }
    })
    .await;
}
