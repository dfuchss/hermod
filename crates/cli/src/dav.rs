//! `dav …`: DAV accounts (e.g. Nextcloud: CardDAV contacts and CalDAV calendars with one
//! login) and their sync.

use crate::{CliError, Console, output};
use clap::{Args, Subcommand};
use hermod_engine::{AccountId, Config, Connector, DavAccountConfig, Engine, secrets};
use std::io::Write;

#[derive(Debug, Subcommand)]
pub enum DavCommand {
    /// Add a DAV account (e.g. Nextcloud with an app password) for contacts and calendars;
    /// asks for the password and stores it in the OS keyring
    Add(NewDavAccount),
    /// List the DAV accounts with their synced address books and calendars
    List,
    /// Sync the address books and calendars once
    Sync {
        /// Only this DAV account
        #[arg(long)]
        account: Option<String>,
    },
}

/// The arguments of `dav add`.
#[derive(Debug, Args)]
pub struct NewDavAccount {
    /// Short name of the account, e.g. cloud
    id: String,
    /// The server's `https://` URL (e.g. `https://cloud.example.org`) or its DAV root
    #[arg(long)]
    url: String,
    #[arg(long)]
    username: String,
    /// Do not sync the address books
    #[arg(long)]
    no_contacts: bool,
    /// Do not sync the calendars
    #[arg(long)]
    no_calendars: bool,
}

/// `dav add`: adds the account through the engine (which saves the accounts file) and its
/// password to the keyring.
pub(crate) async fn add<C: Connector>(
    engine: &Engine<C>,
    new: NewDavAccount,
    console: &mut Console<'_>,
) -> Result<(), CliError> {
    let id = AccountId::new(new.id).map_err(|error| CliError::Usage(error.to_string()))?;
    let prompt = format!(
        "Password (app password) for {} at {}: ",
        new.username, new.url
    );
    let account = DavAccountConfig {
        id: id.clone(),
        url: new.url,
        username: new.username,
        contacts: !new.no_contacts,
        calendars: !new.no_calendars,
        insecure_plain_loopback: false,
        collections: hermod_engine::DavCollections::default(),
    };
    // A taken id is refused before the password is asked for (and checked again when added).
    engine.config().add_dav_account(account.clone())?;
    let password = (console.prompt_password)(&prompt)?;
    engine.add_dav_account(account).await?;
    match secrets::save_password(&id, &password) {
        Ok(()) => writeln!(console.out, "Password stored in the OS keyring.")?,
        Err(error) => writeln!(
            console.out,
            "Could not store the password in the OS keyring ({error}); \
             it will be asked for in every session."
        )?,
    }
    writeln!(console.out, "Added DAV account {id}.")?;
    Ok(())
}

/// The DAV commands that need the engine.
pub(crate) async fn run<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    command: DavCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        DavCommand::Add(_) => Ok(()),
        DavCommand::List => {
            let accounts = engine.dav_accounts().await?;
            output::dav_accounts(out, &accounts)
        }
        DavCommand::Sync { account } => {
            let accounts = dav_accounts(config, account)?;
            sync(engine, &accounts, out).await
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
        let result = engine.sync_dav(account).await;
        while let Ok(event) = events.try_recv() {
            output::event(out, &event)?;
        }
        result?;
    }
    engine.shutdown().await;
    Ok(())
}

/// The requested DAV account, or every configured one.
pub(crate) fn dav_accounts(
    config: &Config,
    requested: Option<String>,
) -> Result<Vec<AccountId>, CliError> {
    if let Some(id) = requested {
        let id = AccountId::new(id).map_err(|error| CliError::Usage(error.to_string()))?;
        return config
            .dav_account(&id)
            .map(|account| vec![account.id.clone()])
            .ok_or_else(|| CliError::Usage(format!("no DAV account {id}; see `dav list`")));
    }
    if config.dav.is_empty() {
        return Err(CliError::Usage(
            "no DAV accounts configured; add one with `dav add`".to_owned(),
        ));
    }
    Ok(config
        .dav
        .iter()
        .map(|account| account.id.clone())
        .collect())
}
