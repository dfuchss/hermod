//! A TCP gate in front of a server port, as if the network came and went: open, it forwards
//! every connection; closed, it cuts the open ones and drops new ones at once. An engine
//! behind it goes offline and comes back without a restart, while the server keeps running
//! (other clients, `doveadm`, may still change the mail meanwhile).

use std::net::Ipv4Addr;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// A gate on 127.0.0.1 (reached as `localhost`, which the test certificate names).
pub struct Gate {
    port: u16,
    open: Arc<watch::Sender<bool>>,
    task: JoinHandle<()>,
}

impl Gate {
    /// An open gate to `target` (a host port on 127.0.0.1).
    pub async fn new(target: u16) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the gate");
        let port = listener.local_addr().expect("gate address").port();
        let open = Arc::new(watch::channel(true).0);
        let task = tokio::spawn(accept(listener, target, Arc::clone(&open)));
        Self { port, open, task }
    }

    /// The port to connect to instead of the server's.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Cuts every forwarded connection and drops new ones until [`Self::open`].
    pub fn close(&self) {
        self.open.send_replace(false);
    }

    /// Forwards new connections again.
    pub fn open(&self) {
        self.open.send_replace(true);
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.close();
        self.task.abort();
    }
}

async fn accept(listener: TcpListener, target: u16, open: Arc<watch::Sender<bool>>) {
    loop {
        let Ok((client, _)) = listener.accept().await else {
            continue;
        };
        if !*open.borrow() {
            continue;
        }
        tokio::spawn(forward(client, target, open.subscribe()));
    }
}

/// Copies both ways until either side closes or the gate does.
async fn forward(mut client: TcpStream, target: u16, mut open: watch::Receiver<bool>) {
    let Ok(mut server) = TcpStream::connect((Ipv4Addr::LOCALHOST, target)).await else {
        return;
    };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
        _ = open.wait_for(|open| !*open) => {}
    }
}
