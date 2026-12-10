//! What the contacts commands do: adding a contacts account and the recipient suggestions of
//! the compose window. Generic over the connector, so tests run against the fake servers.

use crate::mail::{CommandResult, account_id};
use crate::passwords::SessionPasswords;
use hermod_engine::{
    CardDavServer, Config, Connector, ContactsAccountConfig, ContactsServer, Engine, secrets,
};
use hermod_protocol::{AddedContactsAccount, NewContactsAccount, RecipientSuggestion};
use std::path::Path;

/// At most this many suggestions per query.
const MAX_SUGGESTIONS: usize = 8;

/// Saves the contacts account to the accounts file and its password to the keyring (or,
/// without one, for this session), and adds it to the running engine.
pub(crate) async fn add_contacts_account<C: Connector>(
    engine: &Engine<C>,
    config_file: &Path,
    passwords: &SessionPasswords,
    new: NewContactsAccount,
) -> CommandResult<AddedContactsAccount> {
    let account = contacts_config(&new)?;
    let mut config = Config::load(config_file).map_err(|error| error.to_string())?;
    config
        .add_contacts_account(account.clone())
        .map_err(|error| error.to_string())?;
    engine
        .add_contacts_account(account.clone())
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
        .contacts_accounts()
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|summary| summary.id == account.id.to_string())
        .ok_or_else(|| format!("account {} vanished", account.id))?;
    Ok(AddedContactsAccount {
        account: summary,
        keyring_error,
    })
}

fn contacts_config(new: &NewContactsAccount) -> CommandResult<ContactsAccountConfig> {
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
        return Err("Hermod syncs contacts over https:// only".to_owned());
    }
    Ok(ContactsAccountConfig {
        id: account_id(new.id.trim())?,
        server: ContactsServer::CardDav(CardDavServer {
            url,
            username: username.to_owned(),
        }),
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

    fn new_account(url: &str) -> NewContactsAccount {
        NewContactsAccount {
            id: " cloud ".to_owned(),
            url: url.to_owned(),
            username: "ada".to_owned(),
            password: "app-password".to_owned(),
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
    async fn an_added_contacts_account_is_saved_without_its_password() {
        crate::passwords::use_mock_keyring();
        let directory = TempDir::new().unwrap();
        let engine = engine(&directory);
        let config_file = directory.path().join("accounts.toml");
        let passwords = SessionPasswords::new(|_| {});
        let added = add_contacts_account(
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
        assert!(text.contains("[contacts.carddav]"), "{text}");
        assert!(!text.contains("app-password"), "{text}");
        let id = AccountId::new("cloud").unwrap();
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("app-password")
        );
        assert!(
            add_contacts_account(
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
        let error = add_contacts_account(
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
