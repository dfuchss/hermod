//! Read-only checks against a real IMAP server. Needs the `it` feature and these variables:
//! `HERMOD_IT_IMAP_HOST`, `HERMOD_IT_IMAP_USER`, `HERMOD_IT_IMAP_PASSWORD`, optional
//! `HERMOD_IT_IMAP_PORT` (993) and `HERMOD_IT_IMAP_STARTTLS=1` (port 143 then).
//!
//! `cargo test -p hermod-imap --features it -- --ignored`
#![cfg(feature = "it")]

use hermod_imap::{
    Credentials, ImapSession, Security, ServerAddress, TlsImapSession, UidSet, connect,
};
use std::env;

fn required(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

async fn connect_from_env() -> TlsImapSession {
    let starttls = env::var("HERMOD_IT_IMAP_STARTTLS").is_ok_and(|value| value == "1");
    let default_port = if starttls { 143 } else { 993 };
    let server = ServerAddress {
        host: required("HERMOD_IT_IMAP_HOST"),
        port: env::var("HERMOD_IT_IMAP_PORT")
            .map_or(default_port, |port| port.parse().expect("numeric port")),
        security: if starttls {
            Security::StartTls
        } else {
            Security::ImplicitTls
        },
    };
    let credentials = Credentials {
        username: required("HERMOD_IT_IMAP_USER"),
        password: required("HERMOD_IT_IMAP_PASSWORD"),
    };
    connect(&server, &credentials)
        .await
        .expect("connect and log in")
}

#[tokio::test]
#[ignore = "needs a real IMAP server (see module docs)"]
async fn lists_examines_and_fetches_inbox() {
    let mut session = connect_from_env().await;
    println!("change detection: {:?}", session.change_detection());

    let mailboxes = session.list_mailboxes().await.unwrap();
    assert!(
        mailboxes
            .iter()
            .any(|mailbox| mailbox.name.eq_ignore_ascii_case("INBOX"))
    );

    let status = session.examine("INBOX", None).await.unwrap();
    assert!(status.uid_validity.is_some());

    let flag_fetch = session.fetch_flags(&UidSet::all(), None).await.unwrap();
    assert_eq!(flag_fetch.messages.len(), status.message_count as usize);

    let first_uids: Vec<_> = flag_fetch
        .messages
        .iter()
        .take(3)
        .map(|message| message.uid)
        .collect();
    for batch in UidSet::batches(&first_uids, 2) {
        let messages = session.fetch_raw(&batch, usize::MAX).await.unwrap();
        assert!(messages.iter().all(|message| !message.bytes.is_empty()));
    }

    session.logout().await.unwrap();
}
