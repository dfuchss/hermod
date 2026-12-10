//! `hermod-dev check <accounts.toml>`: opens Hermod's engine on the accounts file that
//! `scripts/dev-app.sh` wrote (with a temporary data directory) and syncs every account once,
//! as the app would: proof that the file reaches the servers, without starting the app.
//! Passwords come from `HERMOD_DEV_PASSWORD_<ID>` (id upper-cased, `-` as `_`).

use crate::Result;
use crate::say;
use hermod_engine::{
    AccountId, Config, Engine, EngineSettings, Error, PasswordSource, TlsConnector,
};
use std::path::Path;
use std::sync::Arc;

struct EnvironmentPasswords;

impl PasswordSource for EnvironmentPasswords {
    fn password(&self, account: &AccountId) -> Result<String, Error> {
        let name = format!(
            "HERMOD_DEV_PASSWORD_{}",
            account.to_string().to_ascii_uppercase().replace('-', "_")
        );
        std::env::var(&name).map_err(|_| Error::Password {
            account: account.to_string(),
            reason: format!("{name} is not set"),
        })
    }

    fn rejected(&self, _account: &AccountId, _password: &str) {}
}

pub(crate) async fn run(accounts_file: &Path) -> Result<()> {
    let config = Config::load(accounts_file)?;
    let data = tempfile::tempdir()?;
    let connector = TlsConnector::new(Arc::new(EnvironmentPasswords));
    let engine = Engine::open(
        data.path(),
        config.accounts.clone(),
        connector,
        EngineSettings::default(),
    )?
    .with_dav_accounts(config.dav.clone())?;
    let mut failed = Vec::new();
    for account in &config.accounts {
        match engine.sync(&account.id).await {
            Ok(()) => {
                let mailboxes = engine.mailboxes(&account.id).await?;
                let messages: u64 = mailboxes.iter().map(|mailbox| mailbox.message_count).sum();
                say(&format!(
                    "{}: {} mailboxes, {messages} messages",
                    account.id,
                    mailboxes.len()
                ));
            }
            Err(error) => {
                say(&format!("{}: {error}", account.id));
                failed.push(account.id.to_string());
            }
        }
    }
    for account in &config.dav {
        if let Err(error) = engine.sync_dav(&account.id).await {
            say(&format!("{}: {error}", account.id));
            failed.push(account.id.to_string());
        }
    }
    for calendar in engine.calendars().await? {
        say(&format!(
            "{}: calendar {} ({} events)",
            calendar.account, calendar.name, calendar.event_count
        ));
    }
    engine.shutdown().await;
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("failed: {}", failed.join(", ")).into())
    }
}
