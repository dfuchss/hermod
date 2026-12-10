//! `contacts …`: searching the synced contacts and the recipient suggestions.

use crate::{CliError, output};
use clap::Subcommand;
use hermod_engine::{Connector, Engine};
use std::io::Write;

#[derive(Debug, Subcommand)]
pub enum ContactsCommand {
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

/// The contacts commands.
pub(crate) async fn run<C: Connector>(
    engine: &Engine<C>,
    command: ContactsCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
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
