//! `contacts …`: contacts accounts (`CardDAV`), their sync, and searching them.

use crate::{CliError, Console, output};
use clap::{Args, Subcommand};
use hermod_engine::{
    AccountId, CardDavServer, Config, Connector, ContactsAccountConfig, ContactsServer, Engine,
    Paths, secrets,
};
use std::io::Write;

#[derive(Debug, Subcommand)]
pub enum ContactsCommand {
    /// Add a CardDAV account (e.g. Nextcloud with an app password); asks for the password and
    /// stores it in the OS keyring
    Add(NewContactsAccount),
    /// List the contacts accounts with their synced address books
    List,
    /// Sync the address books once
    Sync {
        /// Only this contacts account
        #[arg(long)]
        account: Option<String>,
    },
    /// Search the synced contacts by name or address (word prefixes)
    Search {
        query: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Recipient suggestions as the compose window shows them: contacts, then addresses from
    /// stored mail
    Suggest {
        query: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
}

/// The arguments of `contacts add`.
#[derive(Debug, Args)]
pub struct NewContactsAccount {
    /// Short name of the account, e.g. cloud
    id: String,
    /// The server's `https://` URL (e.g. `https://cloud.example.org`) or its DAV root
    #[arg(long)]
    url: String,
    #[arg(long)]
    username: String,
}

/// `contacts add`: writes the account to the accounts file and its password to the keyring.
pub(crate) fn add(
    paths: &Paths,
    mut config: Config,
    new: NewContactsAccount,
    console: &mut Console<'_>,
) -> Result<(), CliError> {
    let id = AccountId::new(new.id).map_err(|error| CliError::Usage(error.to_string()))?;
    let prompt = format!(
        "Password (app password) for {} at {}: ",
        new.username, new.url
    );
    config.add_contacts_account(ContactsAccountConfig {
        id: id.clone(),
        server: ContactsServer::CardDav(CardDavServer {
            url: new.url,
            username: new.username,
        }),
    })?;
    let password = (console.prompt_password)(&prompt)?;
    match secrets::save_password(&id, &password) {
        Ok(()) => writeln!(console.out, "Password stored in the OS keyring.")?,
        Err(error) => writeln!(
            console.out,
            "Could not store the password in the OS keyring ({error}); \
             it will be asked for in every session."
        )?,
    }
    config.save(&paths.config_file)?;
    writeln!(console.out, "Added contacts account {id}.")?;
    Ok(())
}

/// The contacts commands that need the engine.
pub(crate) async fn run<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    command: ContactsCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        ContactsCommand::Add(_) => Ok(()),
        ContactsCommand::List => {
            let accounts = engine.contacts_accounts().await?;
            output::contacts_accounts(out, &accounts)
        }
        ContactsCommand::Sync { account } => {
            let accounts = contacts_accounts(config, account)?;
            sync(engine, &accounts, out).await
        }
        ContactsCommand::Search { query, limit } => {
            let found = engine.search_contacts(&query, limit).await?;
            output::suggestions(out, &found)
        }
        ContactsCommand::Suggest { query, limit } => {
            let found = engine.recipient_suggestions(&query, limit).await?;
            output::suggestions(out, &found)
        }
    }
}

async fn sync<C: Connector>(
    engine: &Engine<C>,
    accounts: &[AccountId],
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let mut events = engine.subscribe();
    for account in accounts {
        let result = engine.sync_contacts(account).await;
        while let Ok(event) = events.try_recv() {
            output::event(out, &event)?;
        }
        result?;
    }
    engine.shutdown().await;
    Ok(())
}

/// The requested contacts account, or every configured one.
pub(crate) fn contacts_accounts(
    config: &Config,
    requested: Option<String>,
) -> Result<Vec<AccountId>, CliError> {
    if let Some(id) = requested {
        let id = AccountId::new(id).map_err(|error| CliError::Usage(error.to_string()))?;
        return config
            .contacts_account(&id)
            .map(|account| vec![account.id.clone()])
            .ok_or_else(|| {
                CliError::Usage(format!("no contacts account {id}; see `contacts list`"))
            });
    }
    if config.contacts.is_empty() {
        return Err(CliError::Usage(
            "no contacts accounts configured; add one with `contacts add`".to_owned(),
        ));
    }
    Ok(config
        .contacts
        .iter()
        .map(|account| account.id.clone())
        .collect())
}
