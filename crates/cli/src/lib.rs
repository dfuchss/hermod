//! `hermod-cli`: the sync engine on the command line, for trying and debugging it without the
//! app. Commands write to the [`Console`], so tests can run them against the fake server.

mod calendar;
mod contacts;
mod dav;
mod output;
mod passwords;
mod smime;

pub use calendar::{Answer, CalendarCommand, Cancellation};
pub use contacts::ContactsCommand;
pub use dav::{CollectionArgs, CollectionKindArg, DavCommand, NewDavAccount};
pub use passwords::KeyringOrPrompt;
pub use smime::SmimeCommand;

use clap::{Args, Parser, Subcommand, ValueEnum};
use hermod_engine::{
    AccountConfig, AccountId, Config, ConnectionSecurity, Connector, Engine, EngineSettings,
    GpgBackend, GpgsmBackend, ImapServer, Incoming, MessageId, Paths, PopServer, secrets,
};
use hermod_protocol::{SearchRequest, SearchScope, SearchSort};
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "hermod-cli",
    version,
    about = "Hermod's mail sync engine on the command line"
)]
pub struct Cli {
    /// Accounts file [default: accounts.toml in the platform config directory]
    #[arg(long, global = true, env = "HERMOD_CONFIG")]
    pub config: Option<PathBuf>,
    /// Offline store [default: the folder chosen in the app's Settings > Storage, else the
    /// platform data directory]
    #[arg(long, global = true, env = "HERMOD_DATA_DIR")]
    pub data_dir: Option<PathBuf>,
    /// Home directory of gpg and gpgsm [default: $GNUPGHOME or ~/.gnupg]
    #[arg(long, global = true, env = "HERMOD_GNUPG_HOME")]
    pub gnupg_home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Manage accounts
    #[command(subcommand)]
    Account(AccountCommand),
    /// DAV accounts (CardDAV contacts and CalDAV calendars): add, list, sync
    #[command(subcommand)]
    Dav(DavCommand),
    /// Search the synced contacts; recipient suggestions
    #[command(subcommand)]
    Contacts(ContactsCommand),
    /// Calendars: the agenda and invitations in stored mail
    #[command(subcommand)]
    Calendar(CalendarCommand),
    /// S/MIME certificates in the gpgsm home: import (also PKCS#12) and list
    #[command(subcommand)]
    Smime(SmimeCommand),
    /// Check the signature (PGP/MIME or S/MIME) and encryption of a message file (.eml) as the
    /// reader would; never asks for a passphrase
    Verify {
        file: PathBuf,
        /// Check with this account's settings (e.g. S/MIME revocation checks)
        #[arg(long)]
        account: Option<String>,
    },
    /// Sync every mailbox once
    Sync {
        /// Only this account
        #[arg(long)]
        account: Option<String>,
    },
    /// Keep syncing (IDLE on INBOX, polling for the rest; POP3 and, without --account, DAV
    /// accounts poll) and print events until Ctrl-C
    Watch {
        /// Only this account
        #[arg(long)]
        account: Option<String>,
    },
    /// List the newest messages of a mailbox from the offline store
    List {
        /// Mailbox name as on the server, e.g. INBOX
        mailbox: String,
        /// Account (needed if there are several)
        #[arg(long)]
        account: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Show a message as text
    Show { message_id: i64 },
    /// Search the stored mail, with the filters of the app's search box (from:, in:, -word,
    /// a OR b and the rest)
    Search(SearchArgs),
}

/// `search`: the query, where to look and in which order.
#[derive(Debug, Args)]
pub struct SearchArgs {
    query: String,
    /// The most hits shown (at most 500)
    #[arg(long, default_value_t = 20)]
    limit: usize,
    /// Everywhere, in one account (--account) or in one folder (--mailbox); Trash and Junk
    /// only when searched in (or named with in:)
    #[arg(long, value_enum, default_value_t = SearchScopeArg::Everywhere)]
    scope: SearchScopeArg,
    /// The account of --scope account or folder (needed if there are several)
    #[arg(long)]
    account: Option<String>,
    /// The folder of --scope folder, named as on the server, e.g. INBOX
    #[arg(long)]
    mailbox: Option<String>,
    /// Best matches first (relevance) or newest first (date)
    #[arg(long, value_enum, default_value_t = SearchSortArg::Relevance)]
    sort: SearchSortArg,
}

/// Where `search` looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SearchScopeArg {
    Everywhere,
    Account,
    Folder,
}

/// The order of `search`'s hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SearchSortArg {
    Date,
    Relevance,
}

#[derive(Debug, Subcommand)]
pub enum AccountCommand {
    /// Add an IMAP (or with --pop3 a POP3) account; asks for the password and stores it in the
    /// OS keyring
    Add(NewAccount),
    /// List the configured accounts
    List,
    /// Change the incoming server of an account (its id, password, sender and SMTP settings
    /// stay); the store starts over if it now points at another server or user
    Update(NewAccount),
    /// Remove a mail or DAV account with everything stored for it and its keyring password
    Remove { id: String },
}

/// The arguments of `account add`.
#[derive(Debug, Args)]
pub struct NewAccount {
    /// Short name of the account, e.g. work
    id: String,
    #[arg(long)]
    host: String,
    #[arg(long)]
    username: String,
    /// Port [default: IMAP 993 (143 with --starttls), POP3 995 (110 with --starttls)]
    #[arg(long)]
    port: Option<u16>,
    /// Use STARTTLS instead of implicit TLS
    #[arg(long)]
    starttls: bool,
    /// A POP3 server: mail is downloaded into local mailboxes and left on the server
    #[arg(long)]
    pop3: bool,
    #[command(flatten)]
    delete: PopDeletion,
}

/// When mail is deleted on a POP3 server.
#[derive(Debug, Args)]
struct PopDeletion {
    /// POP3: delete mail from the server as soon as it is stored here
    #[arg(long = "delete-from-server", requires = "pop3", conflicts_with_all = ["after_days", "when_deleted_locally"])]
    at_once: bool,
    /// POP3: delete mail from the server this many days after it was downloaded
    #[arg(
        long = "delete-after-days",
        requires = "pop3",
        value_name = "DAYS",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    after_days: Option<u32>,
    /// POP3: delete mail from the server once it is deleted here
    #[arg(long = "delete-when-deleted-locally", requires = "pop3")]
    when_deleted_locally: bool,
}

impl NewAccount {
    /// The incoming server the arguments describe.
    fn incoming(self) -> Incoming {
        let security = if self.starttls {
            ConnectionSecurity::StartTls
        } else {
            ConnectionSecurity::Tls
        };
        let default_port = match (self.pop3, self.starttls) {
            (false, false) => 993,
            (false, true) => 143,
            (true, false) => 995,
            (true, true) => 110,
        };
        let port = self.port.unwrap_or(default_port);
        if !self.pop3 {
            return Incoming::Imap(ImapServer {
                host: self.host,
                port,
                security,
                username: self.username,
            });
        }
        Incoming::Pop3(PopServer {
            host: self.host,
            port,
            security,
            username: self.username,
            leave_on_server: !self.delete.at_once,
            delete_after_days: self.delete.after_days,
            delete_when_deleted_locally: self.delete.when_deleted_locally,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error(transparent)]
    Engine(#[from] hermod_engine::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0}")]
    Usage(String),
}

/// Where commands write and how they ask for passwords.
pub struct Console<'console> {
    pub out: &'console mut dyn Write,
    pub prompt_password: &'console dyn Fn(&str) -> io::Result<String>,
}

/// Runs one command.
pub async fn run<C: Connector>(
    cli: Cli,
    connector: C,
    console: &mut Console<'_>,
) -> Result<(), CliError> {
    let paths = resolve_paths(&cli)?;
    let config = Config::load(&paths.config_file)?;
    match cli.command {
        Command::Account(AccountCommand::List) => output::accounts(console.out, &config),
        Command::Smime(command) => {
            smime::run(cli.gnupg_home.as_deref(), command, console.out).await
        }
        command => {
            let mut engine = Engine::from_config_file(
                &paths.data_dir,
                &paths.config_file,
                connector,
                EngineSettings::default(),
            )?;
            // Without gpg or gpgsm, signatures of that scheme are reported as not checkable.
            if let Ok(backend) = GpgBackend::discover(None, cli.gnupg_home.clone()) {
                engine = engine.with_crypto(backend);
            }
            if let Ok(backend) = GpgsmBackend::discover(None, cli.gnupg_home.clone()) {
                engine = engine.with_smime(backend);
            }
            // Accounts are added through the engine too: it holds the store lock, so an add
            // fails while the app runs instead of being lost when the app saves the file.
            let result = match command {
                Command::Account(AccountCommand::Add(new)) => {
                    let id = new.id.clone();
                    add_account(&engine, &id, new.incoming(), console).await
                }
                Command::Dav(DavCommand::Add(new)) => dav::add(&engine, new, console).await,
                command => run_engine_command(&engine, &config, command, console.out).await,
            };
            // The actors hold the store (and its lock) until they stopped: waited for, so
            // the next invocation can open it.
            engine.shutdown().await;
            result
        }
    }
}

async fn run_engine_command<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    command: Command,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        Command::Sync { account } => sync(engine, &accounts(config, account)?, out).await,
        Command::Watch { account } => {
            let dav = if account.is_none() {
                config.dav.iter().map(|dav| dav.id.clone()).collect()
            } else {
                Vec::new()
            };
            let mail = if account.is_none() && config.accounts.is_empty() && !dav.is_empty() {
                Vec::new()
            } else {
                accounts(config, account)?
            };
            watch(engine, &mail, &dav, out).await
        }
        Command::Dav(command) => dav::run(engine, config, command, out).await,
        Command::Contacts(command) => contacts::run(engine, command, out).await,
        Command::Calendar(command) => calendar::run(engine, command, out).await,
        Command::List {
            mailbox,
            account,
            limit,
        } => {
            let account = single_account(config, account)?;
            let messages = engine.messages_named(&account, &mailbox, 0, limit).await?;
            output::message_lines(out, &messages)
        }
        Command::Show { message_id } => {
            let message = engine.message(MessageId(message_id)).await?;
            output::message(out, &message)
        }
        Command::Search(args) => search(engine, config, args, out).await,
        Command::Verify { file, account } => {
            let account = account
                .map(AccountId::new)
                .transpose()
                .map_err(|error| CliError::Usage(format!("invalid account: {error}")))?;
            smime::verify(engine, &file, account.as_ref(), out).await
        }
        Command::Account(command) => account_command(engine, config, command, out).await,
        Command::Smime(_) => Ok(()),
    }
}

/// `account update` and `account remove`, which go through the engine.
async fn account_command<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    command: AccountCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        AccountCommand::Update(new) => {
            let id = AccountId::new(&new.id).map_err(|error| CliError::Usage(error.to_string()))?;
            let mut account = config
                .account(&id)
                .cloned()
                .ok_or_else(|| CliError::Usage(format!("no mail account {id}")))?;
            account.incoming = new.incoming();
            engine.update_account(account).await?;
            writeln!(out, "Updated account {id}.")?;
        }
        AccountCommand::Remove { id } => {
            let id = AccountId::new(id).map_err(|error| CliError::Usage(error.to_string()))?;
            engine.remove_account(&id).await?;
            writeln!(out, "Removed account {id} and its stored data.")?;
        }
        AccountCommand::Add(_) | AccountCommand::List => {}
    }
    Ok(())
}

/// The same files as the app's: the flags (or their variables) first, then the data folder
/// chosen in the app's Settings > Storage, then the platform directories.
fn resolve_paths(cli: &Cli) -> Result<Paths, CliError> {
    Ok(Paths::resolve(cli.config.clone(), cli.data_dir.clone())?)
}

async fn add_account<C: Connector>(
    engine: &Engine<C>,
    id: &str,
    incoming: Incoming,
    console: &mut Console<'_>,
) -> Result<(), CliError> {
    let id = AccountId::new(id).map_err(|error| CliError::Usage(error.to_string()))?;
    // Sending needs `smtp` and `sender` in the accounts file (or the app's account form).
    let account = AccountConfig {
        id: id.clone(),
        incoming,
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
        smtp: None,
        sender: None,
    };
    let prompt = format!("Password for {}@{}: ", account.username(), account.host());
    // A taken id is refused before the password is asked for (and checked again when added).
    engine.config().add_account(account.clone())?;
    let password = (console.prompt_password)(&prompt)?;
    engine.add_account(account).await?;
    match secrets::save_password(&id, &password) {
        Ok(()) => writeln!(console.out, "Password stored in the OS keyring.")?,
        Err(error) => writeln!(
            console.out,
            "Could not store the password in the OS keyring ({error}); \
             it will be asked for in every session."
        )?,
    }
    writeln!(console.out, "Added account {id}.")?;
    Ok(())
}

async fn sync<C: Connector>(
    engine: &Engine<C>,
    accounts: &[AccountId],
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let mut events = engine.subscribe();
    for account in accounts {
        let result = engine.sync(account).await;
        while let Ok(event) = events.try_recv() {
            output::event(out, &event)?;
        }
        result?;
    }
    engine.shutdown().await;
    Ok(())
}

async fn watch<C: Connector>(
    engine: &Engine<C>,
    accounts: &[AccountId],
    dav: &[AccountId],
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let mut events = engine.subscribe();
    for account in accounts {
        engine.watch(account).await?;
    }
    for account in dav {
        engine.watch_dav(account).await?;
    }
    writeln!(
        out,
        "Watching {} account(s); Ctrl-C ends.",
        accounts.len() + dav.len()
    )?;
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(event) => output::event(out, &event)?,
                Err(error) => writeln!(out, "({error})")?,
            },
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    engine.shutdown().await;
    Ok(())
}

/// The requested account, or every configured one.
fn accounts(config: &Config, requested: Option<String>) -> Result<Vec<AccountId>, CliError> {
    match requested {
        Some(id) => Ok(vec![configured_account(config, &id)?]),
        None if config.accounts.is_empty() => Err(no_accounts()),
        None => Ok(config
            .accounts
            .iter()
            .map(|account| account.id.clone())
            .collect()),
    }
}

/// The requested account, or the only configured one.
/// `search`: one page of hits, through the same filtered search as the app's search box.
async fn search<C: Connector>(
    engine: &Engine<C>,
    config: &Config,
    args: SearchArgs,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let scope = match args.scope {
        SearchScopeArg::Everywhere => SearchScope::Everywhere,
        SearchScopeArg::Account => {
            SearchScope::Account(single_account(config, args.account)?.to_string())
        }
        SearchScopeArg::Folder => {
            let account = single_account(config, args.account)?;
            let name = args.mailbox.ok_or_else(|| {
                CliError::Usage("--scope folder needs --mailbox, e.g. --mailbox INBOX".to_owned())
            })?;
            SearchScope::Mailbox(engine.mailbox_named(&account, &name).await?.0)
        }
    };
    let request = SearchRequest {
        query: args.query,
        scope,
        sort: match args.sort {
            SearchSortArg::Date => SearchSort::Date,
            SearchSortArg::Relevance => SearchSort::Relevance,
        },
        after: None,
        limit: args.limit,
    };
    let page = engine.search_page(&request).await?;
    output::message_lines(out, &page.messages)
}

fn single_account(config: &Config, requested: Option<String>) -> Result<AccountId, CliError> {
    if let Some(id) = requested {
        return configured_account(config, &id);
    }
    match config.accounts.as_slice() {
        [only] => Ok(only.id.clone()),
        [] => Err(no_accounts()),
        _ => Err(CliError::Usage(
            "several accounts are configured; pick one with --account".to_owned(),
        )),
    }
}

fn configured_account(config: &Config, id: &str) -> Result<AccountId, CliError> {
    let id = AccountId::new(id).map_err(|error| CliError::Usage(error.to_string()))?;
    config
        .account(&id)
        .map(|account| account.id.clone())
        .ok_or_else(|| CliError::Usage(format!("no account {id}; see `account list`")))
}

fn no_accounts() -> CliError {
    CliError::Usage("no accounts configured; add one with `account add`".to_owned())
}
