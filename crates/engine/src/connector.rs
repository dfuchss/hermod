//! The engine's way to the network: IMAP sessions and SMTP submission for an account.

use crate::config::AccountConfig;
use crate::error::Error;
use crate::operations::OutgoingMail;
use hermod_core::AccountId;
use hermod_imap::{Credentials, ImapSession, TlsImapSession};
use std::future::Future;
use std::sync::Arc;

/// Opens logged-in IMAP sessions; the engine's only way to the network.
pub trait Connector: Send + Sync + 'static {
    type Session: ImapSession + 'static;

    fn connect(
        &self,
        account: &AccountConfig,
    ) -> impl Future<Output = Result<Self::Session, Error>> + Send;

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
        let passwords = Arc::clone(&self.passwords);
        let account_id = account.id.clone();
        tokio::task::spawn_blocking(move || passwords.password(&account_id))
            .await
            .map_err(|error| Error::Password {
                account: account.id.to_string(),
                reason: error.to_string(),
            })?
    }
}

impl Connector for TlsConnector {
    type Session = TlsImapSession;

    async fn connect(&self, account: &AccountConfig) -> Result<TlsImapSession, Error> {
        let credentials = Credentials {
            username: account.imap.username.clone(),
            password: self.password(account).await?,
        };
        match hermod_imap::connect(&account.imap.address(), &credentials).await {
            Err(error @ hermod_imap::ImapError::Login(_)) => {
                self.passwords.rejected(&account.id, &credentials.password);
                Err(error.into())
            }
            result => Ok(result?),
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
