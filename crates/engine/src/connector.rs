//! The engine's way to the network: IMAP and POP3 sessions and SMTP submission for an account,
//! and the contacts backend of a contacts account.

use crate::config::{AccountConfig, DavAccountConfig, ImapServer, Incoming, PopServer};
use crate::error::Error;
use crate::operations::OutgoingMail;
use hermod_core::AccountId;
use hermod_core::calendar::{
    CalendarBackend, InvitationAnswer, RemoteCalendar, Responded, Scheduling,
};
use hermod_core::collections::{
    BackendError, ChangeSet, CollectionBackend, ItemVersion, RemoteItem,
};
use hermod_core::contacts::{ContactsBackend, RemoteAddressBook};
use hermod_dav::{
    CalDavBackend, CardDavBackend, Credentials as DavCredentials, DavBackend, Kind, Transport,
};
use hermod_imap::{Credentials, ImapSession, TlsImapSession};
use hermod_pop::{PopError, PopSession};
use hermod_protocol::{LoginFailure, LoginServer};
use std::future::Future;
use std::sync::Arc;

/// What the engine needs of a logged-in POP3 session (RFC 1939 numbers messages from 1 in
/// the order of the maildrop when the session started).
pub trait PopMaildrop: Send {
    /// `UIDL`: message number and unique id of every message.
    fn uidl(&mut self) -> impl Future<Output = Result<Vec<(u32, String)>, PopError>> + Send;

    /// `LIST`: message number and size in octets of every message.
    fn list(&mut self) -> impl Future<Output = Result<Vec<(u32, u64)>, PopError>> + Send;

    /// `RETR`: the raw message.
    fn retr(&mut self, message: u32) -> impl Future<Output = Result<Vec<u8>, PopError>> + Send;

    /// `RETR` streamed into `sink` piece by piece, at most `limit` bytes; returns the bytes
    /// `sink` got. An error of `sink` stops it.
    fn retr_into(
        &mut self,
        message: u32,
        limit: u64,
        sink: &mut hermod_pop::Sink<'_>,
    ) -> impl Future<Output = Result<u64, PopError>> + Send;

    /// `TOP n 0`: the header of a message.
    fn top_header(
        &mut self,
        message: u32,
    ) -> impl Future<Output = Result<Vec<u8>, PopError>> + Send;

    /// `DELE`: marks a message for deletion; only [`PopMaildrop::quit`] deletes it.
    fn dele(&mut self, message: u32) -> impl Future<Output = Result<(), PopError>> + Send;

    /// `QUIT`: ends the session and commits the deletions. A session dropped without it
    /// deletes nothing.
    fn quit(self) -> impl Future<Output = Result<(), PopError>> + Send;
}

impl PopMaildrop for PopSession {
    async fn uidl(&mut self) -> Result<Vec<(u32, String)>, PopError> {
        PopSession::uidl(self).await
    }

    async fn list(&mut self) -> Result<Vec<(u32, u64)>, PopError> {
        PopSession::list(self).await
    }

    async fn retr(&mut self, message: u32) -> Result<Vec<u8>, PopError> {
        PopSession::retr(self, message).await
    }

    async fn retr_into(
        &mut self,
        message: u32,
        limit: u64,
        sink: &mut hermod_pop::Sink<'_>,
    ) -> Result<u64, PopError> {
        PopSession::retr_into(self, message, limit, sink).await
    }

    async fn top_header(&mut self, message: u32) -> Result<Vec<u8>, PopError> {
        PopSession::top_header(self, message).await
    }

    async fn dele(&mut self, message: u32) -> Result<(), PopError> {
        PopSession::dele(self, message).await
    }

    async fn quit(self) -> Result<(), PopError> {
        PopSession::quit(self).await
    }
}

/// Opens logged-in IMAP and POP3 sessions and contacts backends; the engine's only way to the
/// network.
pub trait Connector: Send + Sync + 'static {
    type Session: ImapSession + 'static;
    type Pop: PopMaildrop + 'static;
    type Contacts: ContactsBackend + 'static;
    type Calendars: CalendarBackend + 'static;

    fn connect(
        &self,
        account: &AccountConfig,
    ) -> impl Future<Output = Result<Self::Session, Error>> + Send;

    /// A logged-in session on the account's POP3 server.
    fn connect_pop(
        &self,
        account: &AccountConfig,
    ) -> impl Future<Output = Result<Self::Pop, Error>> + Send;

    /// Logs in to `server` of the account with `password` (typed, not stored anywhere yet)
    /// and out again; no password source is asked or told. A server the account does not
    /// have counts as fine.
    fn check_login(
        &self,
        account: &AccountConfig,
        server: LoginServer,
        password: &str,
    ) -> impl Future<Output = Result<(), LoginFailure>> + Send;

    /// Submits `mail` through the account's SMTP server, its bytes unchanged.
    fn send_mail(
        &self,
        account: &AccountConfig,
        mail: &OutgoingMail,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    /// The contacts backend of the DAV account; it talks to the server on first use.
    fn connect_contacts(
        &self,
        account: &DavAccountConfig,
    ) -> impl Future<Output = Result<Self::Contacts, Error>> + Send;

    /// The calendar backend of the DAV account; it talks to the server on first use.
    fn connect_calendars(
        &self,
        account: &DavAccountConfig,
    ) -> impl Future<Output = Result<Self::Calendars, Error>> + Send;
}

/// Where [`TlsConnector`] gets passwords: the keyring, or a prompt if there is none. May block.
pub trait PasswordSource: Send + Sync + 'static {
    fn password(&self, account: &AccountId) -> Result<String, Error>;

    /// The server refused `password`, which [`Self::password`] gave: it must not be tried again
    /// (repeated failed logins can lock the account) until the user provides a new one. A
    /// source that has another password by now (typed while the login was under way) keeps it.
    fn rejected(&self, account: &AccountId, password: &str);
}

/// Connects to real servers over TLS (with the IMAP crate's connect timeout).
pub struct TlsConnector {
    passwords: Arc<dyn PasswordSource>,
}

impl TlsConnector {
    pub fn new(passwords: Arc<dyn PasswordSource>) -> Self {
        Self { passwords }
    }
}

impl TlsConnector {
    /// The account's password; the source may block (keyring, prompt).
    async fn password(&self, account: &AccountConfig) -> Result<String, Error> {
        password_of(&self.passwords, account).await
    }
}

/// How much longer than the SMTP client's own limit a send may take before the engine gives up.
const SEND_MARGIN: std::time::Duration = std::time::Duration::from_secs(30);

/// Runs the SMTP `send` of `mail` within the SMTP client's limit for the whole send
/// ([`hermod_smtp::send_time_limit`]) and a margin, so a send never holds the account's actor.
/// The client limits every step itself; this is a second line. Which step ran out is not known
/// here, so the mail may have been sent ([`Error::SendInterrupted`]). The password lookup,
/// which may wait for the user, is not part of `send`.
pub(crate) async fn within_send_limit(
    mail: &OutgoingMail,
    send: impl Future<Output = Result<(), Error>>,
) -> Result<(), Error> {
    let limit = hermod_smtp::send_time_limit(mail.recipients.len(), mail.raw.len())
        .saturating_add(SEND_MARGIN);
    tokio::time::timeout(limit, send).await.unwrap_or_else(|_| {
        Err(Error::SendInterrupted(
            "the SMTP server did not finish the send in time, so the message may have been sent \
             already"
                .to_owned(),
        ))
    })
}

/// The account's password from `passwords`, which may block (keyring, prompt).
pub(crate) async fn password_of(
    passwords: &Arc<dyn PasswordSource>,
    account: &AccountConfig,
) -> Result<String, Error> {
    password_for(passwords, &account.id).await
}

/// The password of the (mail or DAV) account `account` from `passwords`, which may block.
pub(crate) async fn password_for(
    passwords: &Arc<dyn PasswordSource>,
    account: &AccountId,
) -> Result<String, Error> {
    let source = Arc::clone(passwords);
    let account_id = account.clone();
    tokio::task::spawn_blocking(move || source.password(&account_id))
        .await
        .map_err(|error| Error::Password {
            account: account.to_string(),
            reason: error.to_string(),
        })?
}

/// A `CardDAV` or `CalDAV` backend for the account at its URL, logging in with `password`;
/// `transport` allows plain HTTP to this machine for tests.
pub(crate) fn dav_backend<K: Kind>(
    account: &DavAccountConfig,
    password: String,
    transport: Transport,
) -> Result<DavBackend<K>, Error> {
    let credentials = DavCredentials {
        username: account.username.clone(),
        password,
    };
    Ok(DavBackend::new(&account.url, &credentials, transport)?.trusting_redirects(trusts_redirect))
}

/// Whether discovery may follow a redirect from the host the user entered to `to`: another
/// host of the same registrable domain (icloud.com to p12-caldav.icloud.com) is followed;
/// any other one is for the user to confirm.
fn trusts_redirect(from: &str, to: &str) -> bool {
    crate::discovery::trust::within(to, from)
}

/// A contacts or calendar backend that reports a refused password to the password source (so
/// it is not tried again until the user provides a new one), like a refused IMAP or POP3 login.
pub struct CheckedLogin<Backend> {
    backend: Backend,
    passwords: Arc<dyn PasswordSource>,
    account: AccountId,
    password: String,
}

impl<Backend> CheckedLogin<Backend> {
    pub(crate) fn new(
        backend: Backend,
        passwords: Arc<dyn PasswordSource>,
        account: AccountId,
        password: String,
    ) -> Self {
        Self {
            backend,
            passwords,
            account,
            password,
        }
    }

    fn judge<Value>(&self, result: Result<Value, BackendError>) -> Result<Value, BackendError> {
        if matches!(result, Err(BackendError::Unauthorized)) {
            self.passwords.rejected(&self.account, &self.password);
        }
        result
    }
}

impl<Backend: ContactsBackend> ContactsBackend for CheckedLogin<Backend> {
    async fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, BackendError> {
        let result = self.backend.address_books().await;
        self.judge(result)
    }
}

impl<Backend: CalendarBackend> CalendarBackend for CheckedLogin<Backend> {
    async fn calendars(&mut self) -> Result<Vec<RemoteCalendar>, BackendError> {
        let result = self.backend.calendars().await;
        self.judge(result)
    }

    async fn respond(&mut self, answer: &InvitationAnswer<'_>) -> Result<Responded, BackendError> {
        let result = self.backend.respond(answer).await;
        self.judge(result)
    }

    fn scheduling(&self) -> Option<Scheduling> {
        self.backend.scheduling()
    }
}

impl<Backend: CollectionBackend> CollectionBackend for CheckedLogin<Backend> {
    async fn changes(
        &mut self,
        collection: &str,
        token: Option<&str>,
    ) -> Result<ChangeSet, BackendError> {
        let result = self.backend.changes(collection, token).await;
        self.judge(result)
    }

    async fn fetch(
        &mut self,
        collection: &str,
        ids: &[String],
    ) -> Result<Vec<RemoteItem>, BackendError> {
        let result = self.backend.fetch(collection, ids).await;
        self.judge(result)
    }

    async fn create(
        &mut self,
        collection: &str,
        name: &str,
        data: &str,
    ) -> Result<RemoteItem, BackendError> {
        let result = self.backend.create(collection, name, data).await;
        self.judge(result)
    }

    fn created_id(&self, collection: &str, name: &str) -> Option<String> {
        self.backend.created_id(collection, name)
    }

    async fn update(
        &mut self,
        collection: &str,
        item: &ItemVersion,
        data: &str,
    ) -> Result<RemoteItem, BackendError> {
        let result = self.backend.update(collection, item, data).await;
        self.judge(result)
    }

    async fn delete(&mut self, collection: &str, item: &ItemVersion) -> Result<(), BackendError> {
        let result = self.backend.delete(collection, item).await;
        self.judge(result)
    }
}

/// A DAV backend of the account with its password from `passwords`, reporting a refused one.
pub(crate) async fn checked_dav_backend<K: Kind>(
    passwords: &Arc<dyn PasswordSource>,
    account: &DavAccountConfig,
    transport: Transport,
) -> Result<CheckedLogin<DavBackend<K>>, Error> {
    let password = password_for(passwords, &account.id).await?;
    let backend = dav_backend(account, password.clone(), transport)?;
    Ok(CheckedLogin::new(
        backend,
        Arc::clone(passwords),
        account.id.clone(),
        password,
    ))
}

/// The outcome of a POP3 login with `password`: a refused password is reported to
/// `passwords`, so it is not tried again until a new one is typed. A busy mailbox
/// (`[IN-USE]`) or a temporary failure leaves the password alone; the next poll retries.
pub(crate) fn judge_pop_login<Session>(
    passwords: &dyn PasswordSource,
    account: &AccountConfig,
    password: &str,
    login: Result<Session, PopError>,
) -> Result<Session, Error> {
    match login {
        Err(error) if error.is_authentication_failure() => {
            passwords.rejected(&account.id, password);
            Err(error.into())
        }
        result => Ok(result?),
    }
}

/// How long ending the session of a login that worked may take; it counts as working anyway.
const LOGOUT_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// A logged-in session on the IMAP server.
async fn log_in_imap(
    server: &ImapServer,
    password: String,
) -> Result<TlsImapSession, hermod_imap::ImapError> {
    let credentials = Credentials {
        username: server.username.clone(),
        password,
    };
    hermod_imap::connect(&server.address(), &credentials).await
}

/// A logged-in session on the POP3 server.
async fn log_in_pop(server: &PopServer, password: String) -> Result<PopSession, PopError> {
    let credentials = hermod_pop::Credentials {
        username: server.username.clone(),
        password,
    };
    let mut session = PopSession::connect(
        &server.host,
        server.port,
        server.security(),
        hermod_pop::DEFAULT_INACTIVITY_TIMEOUT,
    )
    .await?;
    session.login(&credentials).await?;
    Ok(session)
}

/// Logs in to the incoming server and out again: a POP3 server keeps the maildrop locked
/// until it hears QUIT, which the first download would run into.
async fn try_incoming(incoming: &Incoming, password: String) -> Result<(), Error> {
    match incoming {
        Incoming::Imap(server) => {
            let session = log_in_imap(server, password).await?;
            let _ = tokio::time::timeout(LOGOUT_LIMIT, session.logout()).await;
        }
        Incoming::Pop3(server) => {
            let session = log_in_pop(server, password).await?;
            let _ = tokio::time::timeout(LOGOUT_LIMIT, session.quit()).await;
        }
    }
    Ok(())
}

/// The failed login to the incoming server.
pub(crate) fn incoming_failure(error: &Error) -> LoginFailure {
    LoginFailure {
        server: LoginServer::Incoming,
        refused: error.is_authentication_failure(),
        reason: error.to_string(),
    }
}

/// HTTPS only, unless the accounts file explicitly allows plain HTTP to this computer.
fn dav_transport(account: &DavAccountConfig) -> Transport {
    if account.insecure_plain_loopback {
        Transport::PlainLoopback
    } else {
        Transport::Tls
    }
}

impl Connector for TlsConnector {
    type Session = TlsImapSession;
    type Pop = PopSession;
    type Contacts = CheckedLogin<CardDavBackend>;
    type Calendars = CheckedLogin<CalDavBackend>;

    async fn connect_contacts(&self, account: &DavAccountConfig) -> Result<Self::Contacts, Error> {
        checked_dav_backend(&self.passwords, account, dav_transport(account)).await
    }

    async fn connect_calendars(
        &self,
        account: &DavAccountConfig,
    ) -> Result<Self::Calendars, Error> {
        checked_dav_backend(&self.passwords, account, dav_transport(account)).await
    }

    async fn connect(&self, account: &AccountConfig) -> Result<TlsImapSession, Error> {
        let Incoming::Imap(imap) = &account.incoming else {
            return Err(Error::NotImapAccount(account.id.to_string()));
        };
        let password = self.password(account).await?;
        match log_in_imap(imap, password.clone()).await {
            Err(error @ hermod_imap::ImapError::Login(_)) => {
                self.passwords.rejected(&account.id, &password);
                Err(error.into())
            }
            result => Ok(result?),
        }
    }

    async fn connect_pop(&self, account: &AccountConfig) -> Result<PopSession, Error> {
        let server = account
            .pop3()
            .ok_or_else(|| Error::NotPopAccount(account.id.to_string()))?;
        let password = self.password(account).await?;
        let login = log_in_pop(server, password.clone()).await;
        judge_pop_login(self.passwords.as_ref(), account, &password, login)
    }

    async fn check_login(
        &self,
        account: &AccountConfig,
        server: LoginServer,
        password: &str,
    ) -> Result<(), LoginFailure> {
        match (server, &account.smtp) {
            (LoginServer::Incoming, _) => try_incoming(&account.incoming, password.to_owned())
                .await
                .map_err(|error| incoming_failure(&error)),
            (LoginServer::Sending, None) => Ok(()),
            (LoginServer::Sending, Some(smtp)) => {
                let credentials = hermod_smtp::SmtpCredentials {
                    username: smtp.username.clone(),
                    password: password.to_owned(),
                };
                // Boxed: the SMTP session is large.
                Box::pin(hermod_smtp::check_login(&smtp.address(), &credentials))
                    .await
                    .map_err(|error| LoginFailure {
                        server,
                        refused: error.refused_credentials(),
                        reason: error.to_string(),
                    })
            }
        }
    }

    async fn send_mail(&self, account: &AccountConfig, mail: &OutgoingMail) -> Result<(), Error> {
        let smtp = account
            .smtp
            .as_ref()
            .ok_or_else(|| Error::NotSendingAccount(account.id.to_string()))?;
        let credentials = hermod_smtp::SmtpCredentials {
            username: smtp.username.clone(),
            password: self.password(account).await?,
        };
        let server = smtp.address();
        // Boxed: the SMTP session is large.
        let send = Box::pin(hermod_smtp::send(
            &server,
            &credentials,
            &mail.envelope_from,
            &mail.recipients,
            mail.raw.as_bytes(),
        ));
        within_send_limit(mail, async {
            send.await.map_err(|error| {
                // The mail waits (a transient failure) until a new password is typed.
                if error.refused_credentials() {
                    self.passwords.rejected(&account.id, &credentials.password);
                }
                if error.may_have_been_sent() {
                    return Error::SendInterrupted(error.to_string());
                }
                if error.message_deferred() {
                    return Error::MailDeferred(error.to_string());
                }
                Error::Smtp {
                    reason: error.to_string(),
                    permanent: error.is_permanent(),
                }
            })
        })
        .await
    }
}

#[cfg(test)]
mod dav_redirect_tests {
    use super::trusts_redirect;

    #[test]
    fn redirects_within_the_registrable_domain_are_followed() {
        assert!(trusts_redirect("icloud.com", "p12-caldav.icloud.com"));
        assert!(trusts_redirect("fastmail.com", "carddav.fastmail.com"));
        assert!(trusts_redirect("cloud.example.org", "dav.example.org"));
        assert!(trusts_redirect("cloud.example.co.uk", "dav.example.co.uk"));
    }

    #[test]
    fn other_hosts_are_left_to_the_user() {
        assert!(!trusts_redirect("cloud.example.org", "dav.other.example"));
        assert!(!trusts_redirect("example.org", "example.org.evil.net"));
        assert!(!trusts_redirect("example.org", "notexample.org"));
        // A public suffix is no domain.
        assert!(!trusts_redirect("co.uk", "evil.co.uk"));
    }
}
