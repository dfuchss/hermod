//! What the DAV commands do: adding a DAV account (contacts and calendars) and the recipient
//! suggestions of the compose window. Generic over the connector, so tests run against the
//! fake servers.

use crate::mail::{CommandResult, account_id};
use crate::passwords::SessionPasswords;
use hermod_engine::{Config, Connector, DavAccountConfig, Engine, secrets};
use hermod_protocol::{AddedDavAccount, NewDavAccount, RecipientSuggestion};
use std::path::Path;

/// At most this many suggestions per query.
const MAX_SUGGESTIONS: usize = 8;

/// Saves the DAV account to the accounts file and its password to the keyring (or, without
/// one, for this session), and adds it to the running engine.
pub(crate) async fn add_dav_account<C: Connector>(
    engine: &Engine<C>,
    config_file: &Path,
    passwords: &SessionPasswords,
    new: NewDavAccount,
) -> CommandResult<AddedDavAccount> {
    let account = dav_config(&new)?;
    let mut config = Config::load(config_file).map_err(|error| error.to_string())?;
    config
        .add_dav_account(account.clone())
        .map_err(|error| error.to_string())?;
    engine
        .add_dav_account(account.clone())
        .await
        .map_err(|error| error.to_string())?;
    config
        .save(config_file)
        .map_err(|error| error.to_string())?;
    let keyring_error = secrets::save_password(&account.id, &new.password)
        .err()
        .map(|error| error.to_string());
    passwords.remember(account.id.clone(), new.password);
    let summary = engine
        .dav_accounts()
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|summary| summary.id == account.id.to_string())
        .ok_or_else(|| format!("account {} vanished", account.id))?;
    Ok(AddedDavAccount {
        account: summary,
        keyring_error,
    })
}

fn dav_config(new: &NewDavAccount) -> CommandResult<DavAccountConfig> {
    let url = new.url.trim();
    let username = new.username.trim();
    if url.is_empty() || username.is_empty() {
        return Err("server address and user name are required".to_owned());
    }
    let url = if url.contains("://") {
        url.to_owned()
    } else {
        format!("https://{url}")
    };
    if !url.starts_with("https://") {
        return Err("Hermod syncs contacts and calendars over https:// only".to_owned());
    }
    if !new.contacts && !new.calendars {
        return Err("choose contacts, calendars or both".to_owned());
    }
    Ok(DavAccountConfig {
        id: account_id(new.id.trim())?,
        url,
        username: username.to_owned(),
        contacts: new.contacts,
        calendars: new.calendars,
    })
}

/// Recipients for what was typed: contacts first, then addresses from stored mail.
pub(crate) async fn suggest_recipients<C: Connector>(
    engine: &Engine<C>,
    query: &str,
) -> CommandResult<Vec<RecipientSuggestion>> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    engine
        .recipient_suggestions(query, MAX_SUGGESTIONS)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
    use hermod_engine::{AccountId, EngineSettings};
    use tempfile::TempDir;

    fn new_account(url: &str) -> NewDavAccount {
        NewDavAccount {
            id: " cloud ".to_owned(),
            url: url.to_owned(),
            username: "ada".to_owned(),
            password: "app-password".to_owned(),
            contacts: true,
            calendars: true,
        }
    }

    fn engine(directory: &TempDir) -> Engine<FakeConnector> {
        Engine::open(
            &directory.path().join("data"),
            Vec::new(),
            FakeConnector(FakeServer::new(PLAIN)),
            EngineSettings::default(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn an_added_dav_account_is_saved_without_its_password() {
        crate::passwords::use_mock_keyring();
        let directory = TempDir::new().unwrap();
        let engine = engine(&directory);
        let config_file = directory.path().join("accounts.toml");
        let passwords = SessionPasswords::new(|_| {});
        let added = add_dav_account(
            &engine,
            &config_file,
            &passwords,
            new_account("cloud.example.invalid"),
        )
        .await
        .unwrap();
        assert_eq!(added.account.id, "cloud");
        assert_eq!(added.account.url, "https://cloud.example.invalid");
        let text = std::fs::read_to_string(&config_file).unwrap();
        assert!(text.contains("[[dav]]"), "{text}");
        assert!(!text.contains("app-password"), "{text}");
        let id = AccountId::new("cloud").unwrap();
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("app-password")
        );
        assert!(
            add_dav_account(
                &engine,
                &config_file,
                &passwords,
                new_account("https://other.example.invalid")
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn plain_http_is_refused() {
        let directory = TempDir::new().unwrap();
        let error = add_dav_account(
            &engine(&directory),
            &directory.path().join("accounts.toml"),
            &SessionPasswords::new(|_| {}),
            new_account("http://cloud.example.invalid"),
        )
        .await
        .unwrap_err();
        assert!(error.contains("https://"), "{error}");
    }

    #[tokio::test]
    async fn an_account_without_contacts_and_calendars_is_refused() {
        let directory = TempDir::new().unwrap();
        let mut nothing = new_account("https://cloud.example.invalid");
        nothing.contacts = false;
        nothing.calendars = false;
        let error = add_dav_account(
            &engine(&directory),
            &directory.path().join("accounts.toml"),
            &SessionPasswords::new(|_| {}),
            nothing,
        )
        .await
        .unwrap_err();
        assert!(error.contains("contacts, calendars or both"), "{error}");
    }

    #[tokio::test]
    async fn suggestions_need_something_typed() {
        let directory = TempDir::new().unwrap();
        let engine = engine(&directory);
        assert_eq!(suggest_recipients(&engine, "  ").await.unwrap(), Vec::new());
        assert_eq!(
            suggest_recipients(&engine, "ada").await.unwrap(),
            Vec::new()
        );
    }
}
