//! The engine and what the commands share, opened once at startup.

use crate::events;
use crate::passwords::SessionPasswords;
use hermod_engine::{Config, Engine, EngineSettings, Paths, TlsConnector, secrets};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::AppHandle;

pub(crate) struct AppState {
    pub engine: Engine<TlsConnector>,
    pub passwords: Arc<SessionPasswords>,
    pub config_file: PathBuf,
}

impl AppState {
    /// Opens the engine on the platform directories (shared with `hermod-cli`) with the
    /// platform keyring. Without a keyring, passwords are asked for in the UI.
    pub(crate) fn open(app: &AppHandle) -> Result<Self, hermod_engine::Error> {
        let paths = Paths::platform()?;
        // On failure every keyring lookup fails as well, which asks the user instead.
        let _ = secrets::use_platform_keyring();
        let config = Config::load(&paths.config_file)?;
        let notifier = app.clone();
        let passwords = Arc::new(SessionPasswords::new(move |account| {
            events::password_needed(&notifier, account);
        }));
        let connector = TlsConnector::new(Arc::clone(&passwords) as _);
        let engine = Engine::open(
            &paths.data_dir,
            config.accounts,
            connector,
            EngineSettings::default(),
        )?;
        Ok(Self {
            engine,
            passwords,
            config_file: paths.config_file,
        })
    }
}
