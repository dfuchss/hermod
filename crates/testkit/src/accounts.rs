//! Hermod's view of the test servers: account settings, a password source that records
//! refusals, an engine on a temporary data directory, and waiting for a condition.

use crate::ca::HOST;
use crate::mail::{self, MailServer};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, Error, ImapServer,
    Incoming, MessageSummary, OpenPgpSettings, PasswordSource, PopServer, Sender, SmtpServer,
    TlsConnector,
};
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// The account id of every test account.
pub fn account_id() -> AccountId {
    AccountId::new("it").expect("account id")
}

/// Gives one password and records which passwords the server refused.
pub struct Passwords {
    password: String,
    rejected: Mutex<Vec<String>>,
}

impl Passwords {
    pub fn new(password: &str) -> Arc<Self> {
        Arc::new(Self {
            password: password.to_owned(),
            rejected: Mutex::new(Vec::new()),
        })
    }

    /// The passwords the engine reported as refused.
    pub fn rejected(&self) -> Vec<String> {
        self.rejected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl PasswordSource for Passwords {
    fn password(&self, _account: &AccountId) -> Result<String, Error> {
        Ok(self.password.clone())
    }

    fn rejected(&self, _account: &AccountId, password: &str) {
        self.rejected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(password.to_owned());
    }
}

fn smtp(server: &MailServer, user: &str) -> SmtpServer {
    SmtpServer {
        host: HOST.to_owned(),
        port: server.submission,
        security: ConnectionSecurity::StartTls,
        username: mail::address(user),
    }
}

fn account(server: &MailServer, user: &str, incoming: Incoming) -> AccountConfig {
    AccountConfig {
        id: account_id(),
        incoming,
        smtp: Some(smtp(server, user)),
        sender: Some(Sender {
            name: None,
            email: mail::address(user),
        }),
        openpgp: OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
    }
}

/// `user`'s IMAP account (TLS from the first byte) with SMTP submission (STARTTLS).
pub fn imap_account(server: &MailServer, user: &str) -> AccountConfig {
    let imap = ImapServer {
        host: HOST.to_owned(),
        port: server.imaps,
        security: ConnectionSecurity::Tls,
        username: mail::address(user),
    };
    account(server, user, Incoming::Imap(imap))
}

/// `user`'s POP3 account (TLS from the first byte); `options` changes what stays on the
/// server (by default everything, forever).
pub fn pop_account(
    server: &MailServer,
    user: &str,
    options: impl FnOnce(&mut PopServer),
) -> AccountConfig {
    let mut pop = PopServer {
        host: HOST.to_owned(),
        port: server.pop3s,
        security: ConnectionSecurity::Tls,
        username: mail::address(user),
        leave_on_server: true,
        delete_after_days: None,
        delete_when_deleted_locally: false,
    };
    options(&mut pop);
    account(server, user, Incoming::Pop3(pop))
}

/// An engine for `account` on `data_dir` that logs in with `passwords`.
pub fn engine(
    data_dir: &Path,
    account: AccountConfig,
    passwords: Arc<Passwords>,
) -> Engine<TlsConnector> {
    engine_with(data_dir, account, passwords, EngineSettings::default())
}

/// [`engine`] with `settings` (an undo window, quicker reconnects).
pub fn engine_with(
    data_dir: &Path,
    account: AccountConfig,
    passwords: Arc<Passwords>,
    settings: EngineSettings,
) -> Engine<TlsConnector> {
    Engine::open(
        data_dir,
        vec![account],
        TlsConnector::new(passwords),
        settings,
    )
    .expect("open engine")
}

/// `account` with its incoming server (IMAP or POP3) reached on `port` instead, e.g. through
/// a [`crate::gate::Gate`] or on a port nothing listens on.
pub fn incoming_on(mut account: AccountConfig, port: u16) -> AccountConfig {
    match &mut account.incoming {
        Incoming::Imap(imap) => imap.port = port,
        Incoming::Pop3(pop) => pop.port = port,
    }
    account
}

/// The messages of `mailbox` (server name), newest first.
pub async fn messages(engine: &Engine<TlsConnector>, mailbox: &str) -> Vec<MessageSummary> {
    engine
        .messages_named(&account_id(), mailbox, 0, 1000)
        .await
        .expect("list messages")
}

/// The subjects of `mailbox` (server name), sorted.
pub async fn subjects(engine: &Engine<TlsConnector>, mailbox: &str) -> Vec<String> {
    let mut subjects: Vec<String> = messages(engine, mailbox)
        .await
        .into_iter()
        .filter_map(|message| message.subject)
        .collect();
    subjects.sort();
    subjects
}

/// The message with `subject` in `mailbox`.
pub async fn message(
    engine: &Engine<TlsConnector>,
    mailbox: &str,
    subject: &str,
) -> MessageSummary {
    messages(engine, mailbox)
        .await
        .into_iter()
        .find(|message| message.subject.as_deref() == Some(subject))
        .unwrap_or_else(|| panic!("{subject:?} in {mailbox}"))
}

/// Checks `condition` until it holds; panics with `what` after `limit`.
pub async fn eventually<F, Fut>(what: &str, limit: Duration, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + limit;
    while !condition().await {
        assert!(
            Instant::now() < deadline,
            "{what} did not happen in {limit:?}"
        );
        sleep(Duration::from_millis(250)).await;
    }
}

/// A small message from Bob to `user` with `subject`.
pub fn mail_to(user: &str, subject: &str) -> String {
    let id: String = subject
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    format!(
        "From: Bob <bob@example.org>\r\nTo: {}\r\nSubject: {subject}\r\n\
         Date: Thu, 10 Dec 2026 10:00:00 +0000\r\nMessage-ID: <{id}.{user}@example.org>\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
         All about {subject}.\r\n",
        mail::address(user)
    )
}

/// A port on 127.0.0.1 nothing listens on (it was free a moment ago): a server that is gone.
pub fn closed_port() -> u16 {
    let listener =
        std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind a free port");
    listener.local_addr().expect("free port").port()
}
