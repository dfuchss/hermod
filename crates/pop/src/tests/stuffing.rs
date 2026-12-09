use super::fake::dot_stuff;
use crate::PopSession;
use proptest::prelude::*;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// Feeds `greeting + stuffed` to a session and reads the body back with `RETR`.
async fn decode(message: &[u8]) -> Vec<u8> {
    let (client, mut server) = tokio::io::duplex(64 * 1024);
    let mut wire = b"+OK hi\r\n+OK\r\n".to_vec();
    wire.extend_from_slice(&dot_stuff(message));
    tokio::spawn(async move {
        server.write_all(&wire).await.expect("write");
        std::future::pending::<()>().await;
    });
    let mut session = PopSession::new(client, Duration::from_secs(5))
        .await
        .expect("greeting");
    session.retr(1).await.expect("retr")
}

fn round_trip(message: &[u8]) -> Vec<u8> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime")
        .block_on(decode(message))
}

proptest! {
    #[test]
    fn dot_stuffing_round_trips_arbitrary_bytes(message in proptest::collection::vec(any::<u8>(), 0..512)) {
        let mut expected = message.clone();
        if !expected.is_empty() && !expected.ends_with(b"\n") {
            expected.extend_from_slice(b"\r\n");
        }
        prop_assert_eq!(round_trip(&message), expected);
    }

    #[test]
    fn dot_heavy_lines_round_trip(lines in proptest::collection::vec("[.a\r]{0,4}", 0..20)) {
        let message: Vec<u8> = lines.iter().flat_map(|line| format!("{line}\r\n").into_bytes()).collect();
        prop_assert_eq!(round_trip(&message), message);
    }
}
