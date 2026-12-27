//! Trying the logins of an account before it is added, so a wrong server or password shows
//! while the form is still open. Neither the account nor the password is stored for it.

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use hermod_protocol::{LoginFailure, LoginServer};
use std::time::Duration;

/// How long the login to one server may take in all: a little more than connecting to an IMAP
/// server ([`hermod_imap::CONNECT_TIMEOUT`]), for the logout after it. The POP3 and SMTP
/// clients limit single steps only.
const LOGIN_LIMIT: Duration = Duration::from_secs(40);

impl<C: Connector> Engine<C> {
    /// Logs in with `password` to the incoming server of `account` (which need not be added),
    /// then to its SMTP server if it has one, and out again; nothing is sent or stored. The
    /// first failure ends it: a refused password is not tried on the next server too.
    pub async fn check_login(
        &self,
        account: &AccountConfig,
        password: &str,
    ) -> Result<(), LoginFailure> {
        for server in [LoginServer::Incoming, LoginServer::Sending] {
            let login = self.connector.check_login(account, server, password);
            within_login_limit(server, login).await?;
        }
        Ok(())
    }
}

/// Runs the `login` to `server` within [`LOGIN_LIMIT`].
async fn within_login_limit(
    server: LoginServer,
    login: impl Future<Output = Result<(), LoginFailure>>,
) -> Result<(), LoginFailure> {
    tokio::time::timeout(LOGIN_LIMIT, login)
        .await
        .unwrap_or_else(|_| {
            Err(LoginFailure {
                server,
                refused: false,
                reason: format!("the login timed out after {LOGIN_LIMIT:?}"),
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_server_that_never_answers_fails_the_check() {
        let failure = within_login_limit(LoginServer::Sending, std::future::pending())
            .await
            .unwrap_err();
        assert_eq!(failure.server, LoginServer::Sending);
        assert!(!failure.refused);
        assert!(failure.reason.contains("timed out"), "{}", failure.reason);
    }
}
