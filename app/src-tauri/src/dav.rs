//! What the DAV commands do: adding a DAV account (contacts and calendars) and the recipient
//! suggestions of the compose window. Generic over the connector, so tests run against the
//! fake servers.

use crate::mail::{CommandResult, account_id, keep_password};
use crate::passwords::SessionPasswords;
use hermod_engine::{Connector, DavAccountConfig, Engine};
use hermod_protocol::{AddedDavAccount, NewDavAccount, RecipientSuggestion};

/// At most this many suggestions per query.
const MAX_SUGGESTIONS: usize = 8;

/// Adds the DAV account to the running engine (which saves the accounts file) and its
/// password to the keyring (or, without one, for this session).
pub(crate) async fn add_dav_account<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    new: NewDavAccount,
) -> CommandResult<AddedDavAccount> {
    let account = dav_config(&new)?;
    engine
        .add_dav_account(account.clone())
        .await
        .map_err(|error| error.to_string())?;
    let keyring_error = keep_password(passwords, &account.id, new.password);
    dav_account_added(engine, &account, keyring_error).await
}

/// Changes the settings of the DAV account `new.id` (an empty password keeps the stored one).
pub(crate) async fn update_dav_account<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    new: NewDavAccount,
) -> CommandResult<AddedDavAccount> {
    let account = dav_config(&new)?;
    // Checked before the password is stored under the id: it may name a mail account.
    if !engine.is_dav_account(&account.id) {
        return Err(format!("no DAV account {}", account.id));
    }
    let keyring_error = if new.password.is_empty() {
        None
    } else {
        keep_password(passwords, &account.id, new.password)
    };
    engine
        .update_dav_account(account.clone())
        .await
        .map_err(|error| error.to_string())?;
    dav_account_added(engine, &account, keyring_error).await
}

async fn dav_account_added<C: Connector>(
    engine: &Engine<C>,
    account: &DavAccountConfig,
    keyring_error: Option<String>,
) -> CommandResult<AddedDavAccount> {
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
        insecure_plain_loopback: false,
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
    use hermod_engine::{AccountId, EngineSettings, secrets};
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
        Engine::from_config_file(
            &directory.path().join("data"),
            &directory.path().join("accounts.toml"),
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
        let added = add_dav_account(&engine, &passwords, new_account("cloud.example.invalid"))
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
        let error = add_dav_account(&engine(&directory), &SessionPasswords::new(|_| {}), nothing)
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
