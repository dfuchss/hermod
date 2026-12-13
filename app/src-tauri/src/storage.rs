//! What the IMAP accounts download (Settings > Storage), opening a folder that is not synced,
//! the storage view with Free space, and searching on the servers.

use crate::mail::{CommandResult, account_id};
use crate::state::AppState;
use hermod_engine::{
    AccountStorage, Connector, DownloadOptions, Engine, FreeSpace, FreeSpaceRequest, MailboxId,
    ServerSearchRequest, ServerSearchResult,
};
use tauri::{AppHandle, State};

fn text(error: &hermod_engine::Error) -> String {
    error.to_string()
}

pub(crate) fn options<C: Connector>(
    engine: &Engine<C>,
    account: &str,
) -> CommandResult<DownloadOptions> {
    engine
        .download_options(&account_id(account)?)
        .map_err(|error| text(&error))
}

pub(crate) async fn save_options<C: Connector>(
    engine: &Engine<C>,
    options: DownloadOptions,
) -> CommandResult<DownloadOptions> {
    let account = account_id(&options.account)?;
    engine
        .set_download_options(options)
        .await
        .map_err(|error| text(&error))?;
    engine
        .download_options(&account)
        .map_err(|error| text(&error))
}

/// The download options of an IMAP account.
#[tauri::command]
pub(crate) async fn download_options(
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<DownloadOptions> {
    options(&state.engine, &account)
}

/// Replaces the download options of an IMAP account (they apply from the next sync); returns
/// them as saved.
#[tauri::command]
pub(crate) async fn set_download_options(
    state: State<'_, AppState>,
    options: DownloadOptions,
) -> CommandResult<DownloadOptions> {
    save_options(&state.engine, options).await
}

/// Syncs one folder now (one the download options leave out, opened in the list).
#[tauri::command]
pub(crate) async fn sync_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    mailbox: i64,
) -> CommandResult<()> {
    let result = state.engine.sync_folder(MailboxId(mailbox)).await;
    crate::badge::refresh_later(&app);
    result.map_err(|error| text(&error))
}

/// What the mail of each account takes on disk.
#[tauri::command]
pub(crate) async fn storage_usage(
    state: State<'_, AppState>,
) -> CommandResult<Vec<AccountStorage>> {
    state.engine.storage().await.map_err(|error| text(&error))
}

/// What Free space would drop for the request, without dropping anything.
#[tauri::command]
pub(crate) async fn free_space_preview(
    state: State<'_, AppState>,
    request: FreeSpaceRequest,
) -> CommandResult<FreeSpace> {
    state
        .engine
        .free_space_preview(&request)
        .await
        .map_err(|error| text(&error))
}

/// Drops the bodies of old or large mail the server still has (kept by their headers).
#[tauri::command]
pub(crate) async fn free_space(
    state: State<'_, AppState>,
    request: FreeSpaceRequest,
) -> CommandResult<FreeSpace> {
    state
        .engine
        .free_space(&request)
        .await
        .map_err(|error| text(&error))
}

/// Searches the IMAP servers (for mail whose body is not stored).
#[tauri::command]
pub(crate) async fn search_on_server(
    state: State<'_, AppState>,
    request: ServerSearchRequest,
) -> CommandResult<ServerSearchResult> {
    state
        .engine
        .search_on_server(&request)
        .await
        .map_err(|error| text(&error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
    use hermod_engine::{
        AccountConfig, AccountId, BodyDownload, Config, ConnectionSecurity, DownloadPolicy,
        EngineSettings, FolderDownload, ImapServer, Incoming,
    };
    use tempfile::TempDir;

    #[tokio::test]
    async fn download_options_are_saved_and_read_back() {
        let directory = TempDir::new().unwrap();
        let config_file = directory.path().join("accounts.toml");
        Config {
            accounts: vec![AccountConfig {
                id: AccountId::new("work").unwrap(),
                incoming: Incoming::Imap(ImapServer {
                    host: "imap.example.org".to_owned(),
                    port: 993,
                    security: ConnectionSecurity::Tls,
                    username: "me".to_owned(),
                }),
                smtp: None,
                sender: None,
                openpgp: hermod_engine::OpenPgpSettings::default(),
                smime: hermod_engine::SmimeSettings::default(),
                authentication: hermod_engine::AuthenticationSettings::default(),
                invitation_calendar: None,
            }],
            ..Config::default()
        }
        .save(&config_file)
        .unwrap();
        let engine = Engine::from_config_file(
            &directory.path().join("data"),
            &config_file,
            FakeConnector(FakeServer::new(PLAIN)),
            EngineSettings::default(),
        )
        .unwrap();
        assert!(options(&engine, "work").unwrap().is_default());
        let wanted = DownloadOptions {
            account: "work".to_owned(),
            policy: DownloadPolicy {
                bodies: BodyDownload::Full,
                max_age_days: Some(30),
                max_size_kb: Some(512),
            },
            folders: vec![FolderDownload {
                name: "Archive".to_owned(),
                sync: false,
                policy: None,
            }],
        };
        assert_eq!(save_options(&engine, wanted.clone()).await.unwrap(), wanted);
        assert_eq!(Config::load(&config_file).unwrap().downloads, [wanted]);
        assert!(options(&engine, "nobody").is_err());
    }
}
