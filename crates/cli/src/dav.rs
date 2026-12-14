//! `dav …`: DAV accounts (e.g. Nextcloud: CardDAV contacts and CalDAV calendars with one
//! login) and their sync.

use crate::{CliError, Console, output};
use clap::{Args, Subcommand, ValueEnum};
use hermod_engine::{
    AccountId, Config, Connector, DavAccountConfig, DavAccountSummary, DavCollection,
    DavCollectionKind, Engine, collection_key, secrets,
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
    /// (across all DAV accounts)
    Default {
        /// Its URL as `dav collections` lists it, or its name
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        collection: Option<String>,
        /// The DAV account (if several have it)
        #[arg(long, conflicts_with = "clear")]
        account: Option<String>,
        /// An address book or a calendar (if both are called so; needed with --clear)
        #[arg(long, value_enum, required_if_eq("clear", "true"))]
        kind: Option<CollectionKindArg>,
        /// Instead: no default of that kind on any DAV account
        #[arg(long)]
        clear: bool,
    },
}

/// Which address book or calendar: the only one of all DAV accounts (or of `--account`) with
/// that URL, else with that name.
#[derive(Debug, Args)]
pub struct CollectionArgs {
    /// Its URL as `dav collections` lists it, or its name
    collection: String,
    /// The DAV account (if several have it)
    #[arg(long)]
    account: Option<String>,
    /// An address book or a calendar (if both are called so)
    #[arg(long, value_enum)]
    kind: Option<CollectionKindArg>,
}

/// `--kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CollectionKindArg {
    AddressBook,
    Calendar,
}

impl From<CollectionKindArg> for DavCollectionKind {
    fn from(kind: CollectionKindArg) -> Self {
        match kind {
            CollectionKindArg::AddressBook => Self::AddressBook,
            CollectionKindArg::Calendar => Self::Calendar,
        }
    }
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
        url: hermod_engine::normalized_url(&new.url),
        username: new.username,
        contacts: !new.no_contacts,
        calendars: !new.no_calendars,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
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
        DavCommand::Default {
            collection: Some(collection),
            account,
            kind,
            clear: false,
        } => {
            let target = CollectionArgs {
                collection,
                account,
                kind,
            };
            choose_default(engine, config, target, out).await
        }
        DavCommand::Default { kind, .. } => {
            let kind = kind.ok_or_else(|| CliError::Usage("--clear needs --kind".to_owned()))?;
            clear_default(engine, config, kind.into(), out).await
        }
    }
}

/// `dav default`.
async fn choose_default<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    target: CollectionArgs,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let (account, collection) = find_collection(engine, config, target).await?;
    engine
        .set_default_collection(&account, collection.kind, Some(&collection.href))
        .await?;
    let new = match collection.kind {
        DavCollectionKind::AddressBook => "contacts",
        DavCollectionKind::Calendar => "events",
    };
    writeln!(
        out,
        "New {new} go to {}.",
        output::one_line(&collection.name)
    )?;
    Ok(())
}

/// `dav default --clear --kind …`: no account has a default of `kind` any more.
async fn clear_default<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    kind: DavCollectionKind,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    // Without DAV accounts there is nothing to clear: say how to add one.
    dav_accounts(config, None)?;
    engine.clear_default(kind).await?;
    writeln!(out, "No default {} any more.", output::kind_name(kind))?;
    Ok(())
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

/// The account and the collection `target` names: the one with that URL, else the one with
/// that name (in any case), among the collections of `--account` or of every DAV account, of
/// `--kind` if given. Several: an error listing them, to choose by URL, account or kind.
async fn find_collection<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    target: CollectionArgs,
) -> Result<(AccountId, DavCollection), CliError> {
    let accounts = dav_accounts(config, target.account.clone())?;
    let kind = target.kind.map(DavCollectionKind::from);
    let candidates: Vec<(AccountId, DavCollection)> = engine
        .dav_accounts()
        .await?
        .into_iter()
        .filter_map(|summary| {
            let id = accounts.iter().find(|id| id.as_str() == summary.id)?;
            Some((id.clone(), summary.collections))
        })
        .flat_map(|(id, collections)| collections.into_iter().map(move |c| (id.clone(), c)))
        .filter(|(_, collection)| kind.is_none_or(|kind| collection.kind == kind))
        .collect();
    let wanted = target.collection.trim();
    let key = collection_key(wanted);
    let by_url =
        |(_, collection): &&(AccountId, DavCollection)| collection_key(&collection.href) == key;
    let by_name = |(_, collection): &&(AccountId, DavCollection)| {
        collection.name.eq_ignore_ascii_case(wanted)
    };
    let mut found: Vec<&(AccountId, DavCollection)> = candidates.iter().filter(by_url).collect();
    if found.is_empty() {
        found = candidates.iter().filter(by_name).collect();
    }
    match found.as_slice() {
        [(account, collection)] => Ok((account.clone(), collection.clone())),
        [] => Err(CliError::Usage(format!(
            "no address book or calendar {}; see `dav collections` (run `dav sync` \
             first to list them)",
            output::one_line(wanted)
        ))),
        several => Err(CliError::Usage(ambiguous(wanted, several))),
    }
}

/// The error for several collections called `wanted`: each with its account, kind and URL.
fn ambiguous(wanted: &str, several: &[&(AccountId, DavCollection)]) -> String {
    let candidates: Vec<String> = several
        .iter()
        .map(|(account, collection)| {
            format!(
                "  {account}\t{}\t{}",
                output::kind_name(collection.kind),
                output::one_line(&collection.href)
            )
        })
        .collect();
    format!(
        "several address books or calendars are called {}; give the URL (or --account \
         or --kind) of one of:\n{}",
        output::one_line(wanted),
        candidates.join("\n")
    )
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
