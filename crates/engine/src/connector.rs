//! The engine's way to the network: IMAP and POP3 sessions and SMTP submission for an account.

use crate::config::{AccountConfig, Incoming};
use crate::error::Error;
use crate::operations::OutgoingMail;
use hermod_core::AccountId;
use hermod_imap::{Credentials, ImapSession, TlsImapSession};
use hermod_pop::{PopError, PopSession};
use std::future::Future;
use std::sync::Arc;

/// What the engine needs of a logged-in POP3 session (RFC 1939 numbers messages from 1 in
/// the order of the maildrop when the session started).
pub trait PopMaildrop: Send {
    /// `UIDL`: message number and unique id of every message.
    fn uidl(&mut self) -> impl Future<Output = Result<Vec<(u32, String)>, PopError>> + Send;

    /// `RETR`: the raw message.
    fn retr(&mut self, message: u32) -> impl Future<Output = Result<Vec<u8>, PopError>> + Send;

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

    async fn retr(&mut self, message: u32) -> Result<Vec<u8>, PopError> {
        PopSession::retr(self, message).await
    }

    async fn dele(&mut self, message: u32) -> Result<(), PopError> {
        PopSession::dele(self, message).await
    }

    async fn quit(self) -> Result<(), PopError> {
        PopSession::quit(self).await
    }
}

/// Opens logged-in IMAP and POP3 sessions; the engine's only way to the network.
pub trait Connector: Send + Sync + 'static {
    type Session: ImapSession + 'static;
    type Pop: PopMaildrop + 'static;

    fn connect(
        &self,
        account: &AccountConfig,
    ) -> impl Future<Output = Result<Self::Session, Error>> + Send;

    /// A logged-in session on the account's POP3 server.
    fn connect_pop(
        &self,
        account: &AccountConfig,
    ) -> impl Future<Output = Result<Self::Pop, Error>> + Send;

    /// Submits `mail` through the account's SMTP server, its bytes unchanged.
    fn send_mail(
        &self,
        account: &AccountConfig,
        mail: &OutgoingMail,
    ) -> impl Future<Output = Result<(), Error>> + Send;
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

/// The account's password from `passwords`, which may block (keyring, prompt).
pub(crate) async fn password_of(
    passwords: &Arc<dyn PasswordSource>,
    account: &AccountConfig,
) -> Result<String, Error> {
    let passwords = Arc::clone(passwords);
    let account_id = account.id.clone();
    tokio::task::spawn_blocking(move || passwords.password(&account_id))
        .await
        .map_err(|error| Error::Password {
            account: account.id.to_string(),
            reason: error.to_string(),
        })?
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

impl Connector for TlsConnector {
    type Session = TlsImapSession;
    type Pop = PopSession;

    async fn connect(&self, account: &AccountConfig) -> Result<TlsImapSession, Error> {
        let Incoming::Imap(imap) = &account.incoming else {
            return Err(Error::NotImapAccount(account.id.to_string()));
        };
        let credentials = Credentials {
            username: imap.username.clone(),
            password: self.password(account).await?,
        };
        match hermod_imap::connect(&imap.address(), &credentials).await {
            Err(error @ hermod_imap::ImapError::Login(_)) => {
                self.passwords.rejected(&account.id, &credentials.password);
                Err(error.into())
            }
            result => Ok(result?),
        }
    }

    async fn connect_pop(&self, account: &AccountConfig) -> Result<PopSession, Error> {
        let server = account
            .pop3()
            .ok_or_else(|| Error::NotPopAccount(account.id.to_string()))?;
        let credentials = hermod_pop::Credentials {
            username: server.username.clone(),
            password: self.password(account).await?,
        };
        let login = async {
            let mut session = PopSession::connect(
                &server.host,
                server.port,
                server.security(),
                hermod_pop::DEFAULT_INACTIVITY_TIMEOUT,
            )
            .await?;
            session.login(&credentials).await?;
            Ok(session)
        };
        judge_pop_login(
            self.passwords.as_ref(),
            account,
            &credentials.password,
            login.await,
        )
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
        hermod_smtp::send(
            &smtp.address(),
            &credentials,
            &mail.envelope_from,
            &mail.recipients,
            mail.raw.as_bytes(),
        )
        .await
        .map_err(|error| {
            // The mail waits (a transient failure) until a new password is typed.
            if error.refused_credentials() {
                self.passwords.rejected(&account.id, &credentials.password);
            }
            Error::Smtp {
                reason: error.to_string(),
                permanent: error.is_permanent(),
            }
        })
    }
}
