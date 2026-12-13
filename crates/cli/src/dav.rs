//! `dav …`: DAV accounts (e.g. Nextcloud: CardDAV contacts and CalDAV calendars with one
//! login) and their sync.

use crate::{CliError, Console, output};
use clap::{Args, Subcommand};
use hermod_engine::{
    AccountId, Config, Connector, DavAccountConfig, DavAccountSummary, DavCollection,
    DavCollectionKind, Engine, secrets,
};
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
    /// List every address book and calendar the servers listed, synced or not, with its URL
    Collections {
        /// Only this DAV account
        #[arg(long)]
        account: Option<String>,
    },
    /// Sync an address book or calendar again (from scratch)
    Enable(CollectionArgs),
    /// Stop syncing an address book or calendar and delete what Hermod keeps of it; refused
    /// while changes to it have not reached the server
    Disable(CollectionArgs),
    /// Make a synced, writable address book or calendar the one new contacts or events go to
    Default {
        #[command(flatten)]
        target: CollectionArgs,
        /// Instead: no default of its kind any more
        #[arg(long)]
        clear: bool,
    },
}

/// Which address book or calendar.
#[derive(Debug, Args)]
pub struct CollectionArgs {
    /// Its URL as `dav collections` lists it, or its name
    collection: String,
    /// The DAV account (needed if there are several)
    #[arg(long)]
    account: Option<String>,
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
        DavCommand::Collections { account } => {
            let accounts = dav_accounts(config, account)?;
            let summaries = engine.dav_accounts().await?;
            let shown: Vec<DavAccountSummary> = summaries
                .into_iter()
                .filter(|summary| accounts.iter().any(|id| id.as_str() == summary.id))
                .collect();
            output::dav_collections(out, &shown)
        }
        DavCommand::Enable(target) => switch(engine, config, target, true, out).await,
        DavCommand::Disable(target) => switch(engine, config, target, false, out).await,
        DavCommand::Default { target, clear } => {
            let (account, collection) = find_collection(engine, config, target).await?;
            let href = (!clear).then_some(collection.href.as_str());
            engine
                .set_default_collection(&account, collection.kind, href)
                .await?;
            let kind = output::kind_name(collection.kind);
            if clear {
                writeln!(out, "No default {kind} any more.")?;
            } else {
                writeln!(
                    out,
                    "New {}s go to {}.",
                    if collection.kind == DavCollectionKind::Calendar {
                        "event"
                    } else {
                        "contact"
                    },
                    output::one_line(&collection.name)
                )?;
            }
            Ok(())
        }
    }
}

/// `dav enable` and `dav disable`.
async fn switch<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    target: CollectionArgs,
    on: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let (account, collection) = find_collection(engine, config, target).await?;
    engine
        .set_collection_sync(&account, collection.kind, &collection.href, on)
        .await?;
    if on {
        // Synced now rather than in the background, which ends with the command.
        engine.sync_dav(&account).await?;
        writeln!(out, "Syncing {} again.", output::one_line(&collection.name))?;
    } else {
        writeln!(
            out,
            "{} is no longer synced; its local copy is deleted.",
            output::one_line(&collection.name)
        )?;
    }
    engine.shutdown().await;
    Ok(())
}

/// The account and the collection `target` names: by URL, else by name (unique).
async fn find_collection<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    target: CollectionArgs,
) -> Result<(AccountId, DavCollection), CliError> {
    let accounts = dav_accounts(config, target.account.clone())?;
    if accounts.len() > 1 {
        return Err(CliError::Usage(
            "several DAV accounts: choose one with --account".to_owned(),
        ));
    }
    let account = accounts
        .into_iter()
        .next()
        .ok_or_else(|| CliError::Usage("no DAV account".to_owned()))?;
    let collections = engine
        .dav_accounts()
        .await?
        .into_iter()
        .find(|summary| summary.id == account.as_str())
        .map_or_else(Vec::new, |summary| summary.collections);
    let wanted = target.collection.trim();
    let by_url: Vec<&DavCollection> = collections
        .iter()
        .filter(|collection| collection.href == wanted)
        .collect();
    let found = if by_url.is_empty() {
        collections
            .iter()
            .filter(|collection| collection.name.eq_ignore_ascii_case(wanted))
            .collect()
    } else {
        by_url
    };
    match found.as_slice() {
        [one] => Ok((account, (*one).clone())),
        [] => Err(CliError::Usage(format!(
            "{account} has no address book or calendar {wanted}; see `dav collections` \
             (run `dav sync` first to list them)"
        ))),
        _ => Err(CliError::Usage(format!(
            "several address books or calendars are called {wanted}; give its URL from \
             `dav collections`"
        ))),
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
