//! Opening IMAP sessions for an account.

use crate::config::AccountConfig;
use crate::error::Error;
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
}

/// Where [`TlsConnector`] gets passwords: the keyring, or a prompt if there is none. May block.
pub trait PasswordSource: Send + Sync + 'static {
    fn password(&self, account: &AccountId) -> Result<String, Error>;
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

impl Connector for TlsConnector {
    type Session = TlsImapSession;

    async fn connect(&self, account: &AccountConfig) -> Result<TlsImapSession, Error> {
        let passwords = Arc::clone(&self.passwords);
        let account_id = account.id.clone();
        let password = tokio::task::spawn_blocking(move || passwords.password(&account_id))
            .await
            .map_err(|error| Error::Password {
                account: account.id.to_string(),
                reason: error.to_string(),
            })??;
        let credentials = Credentials {
            username: account.imap.username.clone(),
            password,
        };
        Ok(hermod_imap::connect(&account.imap.address(), &credentials).await?)
    }
}
