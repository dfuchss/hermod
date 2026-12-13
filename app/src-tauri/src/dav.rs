//! What the DAV commands do: adding a DAV account (contacts and calendars) and the recipient
//! suggestions of the compose window. Generic over the connector, so tests run against the
//! fake servers.

use crate::mail::{
    ACCOUNT_EDIT, CommandResult, account_id, keep_new_password, keep_password, restore_password,
};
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

/// Changes the settings of the DAV account `new.id` (an empty password keeps the stored one,
/// unless the server or user changes: the password must be typed again before it goes there).
/// An unchanged URL stays as the accounts file has it (a local test server's `http://` with
/// it); a new one must be `https://`.
pub(crate) async fn update_dav_account<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    new: NewDavAccount,
) -> CommandResult<AddedDavAccount> {
    let _editing = ACCOUNT_EDIT.lock().await;
    let id = account_id(new.id.trim())?;
    // Checked before the password is stored under the id: it may name a mail account.
    let current = engine
        .config()
        .dav
        .into_iter()
        .find(|known| known.id == id)
        .ok_or_else(|| format!("no DAV account {id}"))?;
    let account =
        if hermod_engine::normalized_url(&new.url) == hermod_engine::normalized_url(&current.url) {
            dav_config_with(&new, current.url.clone(), current.insecure_plain_loopback)?
        } else {
            dav_config(&new)?
        };
    let elsewhere =
        url_host(&account.url) != url_host(&current.url) || account.username != current.username;
    if new.password.is_empty() && elsewhere {
        return Err(crate::mail::PASSWORD_AGAIN.to_owned());
    }
    let (keyring_error, backup) = keep_new_password(passwords, &account.id, new.password);
    if let Err(error) = engine.update_dav_account(account.clone()).await {
        // An error after the new settings took effect (the store, watching) leaves them on.
        if engine.config().dav_account(&account.id) == Some(&current) {
            return Err(restore_password(
                passwords,
                &account.id,
                backup,
                error.to_string(),
            ));
        }
        return Err(error.to_string());
    }
    dav_account_added(engine, &account, keyring_error).await
}

/// What `confirm_dav_redirect` does: the address the account's discovery was redirected to
/// becomes its URL. Under the same lock as an account edit, with the same rule: a password
/// goes to another host only if the user typed it again.
pub(crate) async fn confirm_dav_redirect<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    account: &str,
    password: String,
) -> CommandResult<()> {
    let _editing = ACCOUNT_EDIT.lock().await;
    let id = account_id(account.trim())?;
    let current = engine
        .config()
        .dav
        .into_iter()
        .find(|known| known.id == id)
        .ok_or_else(|| format!("no DAV account {id}"))?;
    let target = engine
        .pending_dav_redirect(&id)
        .ok_or_else(|| "no redirect waits for your confirmation".to_owned())?;
    if password.is_empty() && url_host(&target) != url_host(&current.url) {
        return Err(crate::mail::PASSWORD_AGAIN.to_owned());
    }
    let (_keyring_error, backup) = keep_new_password(passwords, &id, password);
    if let Err(error) = engine.confirm_dav_redirect(&id).await {
        if engine.config().dav_account(&id) == Some(&current) {
            return Err(restore_password(passwords, &id, backup, error.to_string()));
        }
        return Err(error.to_string());
    }
    Ok(())
}

/// The host a URL names, in lower case; None if it names none.
fn url_host(url: &str) -> Option<String> {
    let parsed = tauri::Url::parse(&hermod_engine::normalized_url(url)).ok()?;
    parsed.host_str().map(str::to_ascii_lowercase)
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
    if new.url.trim().is_empty() {
        return Err("server address and user name are required".to_owned());
    }
    let url = hermod_engine::normalized_url(&new.url);
    if !hermod_engine::is_https(&url) {
        return Err("Hermod syncs contacts and calendars over https:// only".to_owned());
    }
    dav_config_with(new, url, false)
}

/// The account `new` describes, at the (checked) `url`.
fn dav_config_with(
    new: &NewDavAccount,
    url: String,
    insecure_plain_loopback: bool,
) -> CommandResult<DavAccountConfig> {
    let username = new.username.trim();
    if username.is_empty() {
        return Err("server address and user name are required".to_owned());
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
        insecure_plain_loopback,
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
    async fn an_address_nobody_reported_is_not_confirmed_whatever_password_comes_with_it() {
        crate::passwords::use_mock_keyring();
        let directory = TempDir::new().unwrap();
        let engine = engine(&directory);
        let passwords = SessionPasswords::new(|_| {});
        add_dav_account(&engine, &passwords, new_account("cloud.example.invalid"))
            .await
            .unwrap();
        for password in ["", "another-password"] {
            let error = confirm_dav_redirect(&engine, &passwords, "cloud", password.to_owned())
                .await
                .unwrap_err();
            assert_eq!(error, "no redirect waits for your confirmation");
        }
        let id = AccountId::new("cloud").unwrap();
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("app-password")
        );
        assert_eq!(engine.config().dav[0].url, "https://cloud.example.invalid");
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

    /// A local test server's DAV account `dav-edit`, as only the accounts file sets it up.
    fn local_dav_account(directory: &TempDir) -> DavAccountConfig {
        let local = DavAccountConfig {
            id: AccountId::new("dav-edit").unwrap(),
            url: "http://127.0.0.1:10080/".to_owned(),
            username: "ada".to_owned(),
            contacts: true,
            calendars: true,
            insecure_plain_loopback: true,
        };
        hermod_engine::Config {
            dav: vec![local.clone()],
            ..hermod_engine::Config::default()
        }
        .save(&directory.path().join("accounts.toml"))
        .unwrap();
        local
    }

    fn edit_form(url: &str, username: &str, password: &str) -> NewDavAccount {
        NewDavAccount {
            id: "dav-edit".to_owned(),
            url: url.to_owned(),
            username: username.to_owned(),
            password: password.to_owned(),
            contacts: true,
            calendars: false,
        }
    }

    #[tokio::test]
    async fn a_dav_edit_keeps_an_unchanged_url_and_wants_the_password_for_a_new_server() {
        crate::passwords::use_mock_keyring();
        let directory = TempDir::new().unwrap();
        let config_file = directory.path().join("accounts.toml");
        let local = local_dav_account(&directory);
        let engine = engine(&directory);
        let passwords = SessionPasswords::new(|_| {});
        let form = edit_form;

        // Only the calendars switched off: the local test server stays as the file has it.
        update_dav_account(&engine, &passwords, form(&local.url, "ada", ""))
            .await
            .unwrap();
        let saved = hermod_engine::Config::load(&config_file).unwrap();
        assert_eq!(
            saved.dav[0],
            DavAccountConfig {
                calendars: false,
                ..local.clone()
            }
        );

        // Another server or user wants the password again; a new URL must be https.
        for (url, username) in [
            ("https://cloud.example.invalid", "ada"),
            (local.url.as_str(), "grace"),
        ] {
            let error = update_dav_account(&engine, &passwords, form(url, username, ""))
                .await
                .unwrap_err();
            assert_eq!(error, crate::mail::PASSWORD_AGAIN);
        }
        let error = update_dav_account(
            &engine,
            &passwords,
            form("http://127.0.0.1:10081/", "ada", "typed"),
        )
        .await
        .unwrap_err();
        assert!(error.contains("https://"), "{error}");
        update_dav_account(
            &engine,
            &passwords,
            form("https://cloud.example.invalid", "ada", "typed"),
        )
        .await
        .unwrap();
        let saved = hermod_engine::Config::load(&config_file).unwrap();
        assert_eq!(saved.dav[0].url, "https://cloud.example.invalid");
        assert!(!saved.dav[0].insecure_plain_loopback);
        let text = std::fs::read_to_string(&config_file).unwrap();
        assert!(!text.contains("typed"), "{text}");
        engine.shutdown().await;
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
