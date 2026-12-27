//! The engine and what the commands share, opened once at startup.

use crate::discovery::Discoveries;
use crate::events;
use crate::passwords::SessionPasswords;
use hermod_engine::{Config, Engine, EngineSettings, GpgBackend, GpgsmBackend, Paths};
#[cfg(not(feature = "demo"))]
use hermod_engine::{TlsConnector, secrets};
use std::sync::Arc;
use tauri::AppHandle;

/// The engine's way to the servers: real ones, or the demo's fake servers (feature `demo`).
#[cfg(not(feature = "demo"))]
pub(crate) type AppConnector = TlsConnector;
#[cfg(feature = "demo")]
pub(crate) type AppConnector = crate::demo::DemoConnector;

/// gpg and gpgsm, each if installed.
struct Backends {
    openpgp: Option<GpgBackend>,
    smime: Option<GpgsmBackend>,
}

pub(crate) struct AppState {
    pub engine: Engine<AppConnector>,
    pub passwords: Arc<SessionPasswords>,
    /// The add-account dialog's search for server settings.
    pub discoveries: Discoveries,
    /// The accounts file and the data directory in use.
    pub paths: Paths,
    /// The data directory used unless another is chosen (the demo's own in the demo).
    pub default_data_dir: std::path::PathBuf,
}

impl AppState {
    /// Opens the engine on the platform directories (shared with `hermod-cli`; `HERMOD_CONFIG`
    /// and `HERMOD_DATA_DIR` override them, and a data folder chosen in Settings > Storage
    /// replaces the platform's) with the platform keyring. Without a keyring,
    /// passwords are asked for in the UI.
    #[cfg(not(feature = "demo"))]
    pub(crate) fn open(app: &AppHandle) -> Result<Self, hermod_engine::Error> {
        let paths = Paths::from_environment()?;
        // On failure every keyring lookup fails as well, which asks the user instead.
        let _ = secrets::use_platform_keyring();
        let config = Config::load(&paths.config_file)?;
        let passwords = session_passwords(app);
        let connector = TlsConnector::new(Arc::clone(&passwords) as _);
        // Without gpg (gpgsm), mail is neither signed nor encrypted with OpenPGP (S/MIME);
        // the UI says why.
        let crypto = Backends {
            openpgp: GpgBackend::discover(None, None).ok(),
            smime: GpgsmBackend::discover(None, None).ok(),
        };
        Self::with(paths, config, connector, passwords, crypto)
    }

    /// Opens the engine on the demo's throwaway directories and fake servers; refuses to start
    /// without `HERMOD_DEMO=1`, so a demo build is never mistaken for the real app.
    #[cfg(feature = "demo")]
    pub(crate) fn open(app: &AppHandle) -> Result<Self, hermod_engine::Error> {
        if !crate::demo::enabled() {
            return Err(hermod_engine::Error::Config {
                path: std::path::PathBuf::from("HERMOD_DEMO"),
                reason: "this build has the demo feature; start it with HERMOD_DEMO=1".to_owned(),
            });
        }
        crate::demo::arrange_window(app);
        let demo = crate::demo::setup()?;
        let state = Self::with(
            demo.paths,
            demo.config,
            demo.connector,
            session_passwords(app),
            Backends {
                openpgp: demo.crypto,
                smime: None,
            },
        )?;
        for (address, fingerprint) in demo.pins {
            // Only the key-changed example is missing without it.
            let _ = tauri::async_runtime::block_on(state.engine.pin_recipient_key(
                hermod_engine::ProtectionScheme::OpenPgp,
                &address,
                &fingerprint,
            ));
        }
        Ok(state)
    }

    fn with(
        paths: Paths,
        config: Config,
        connector: AppConnector,
        passwords: Arc<SessionPasswords>,
        crypto: Backends,
    ) -> Result<Self, hermod_engine::Error> {
        #[cfg(not(feature = "demo"))]
        let default_data_dir = Paths::platform()?.data_dir;
        #[cfg(feature = "demo")]
        let default_data_dir = paths.data_dir.clone();
        let preferences = config.preferences();
        let settings = EngineSettings {
            undo_window: preferences.undo.window(),
            #[cfg(feature = "demo")]
            download_limits: crate::demo::DOWNLOAD_LIMITS,
            ..EngineSettings::default()
        };
        let mut engine = Engine::open(&paths.data_dir, config.accounts, connector, settings)?
            .with_dav_accounts(config.dav)?
            .with_identities(config.identities)
            .with_signatures(config.signatures)
            .with_smart_inbox(config.smart_inbox)
            .with_rules(config.rules)
            .keeping_config_file(paths.config_file.clone(), preferences);
        if let Some(backend) = crypto.openpgp {
            engine = engine.with_crypto(backend);
        }
        if let Some(backend) = crypto.smime {
            engine = engine.with_smime(backend);
        }
        // Without a usable system resolver, DKIM/DMARC stay unchecked; the server's results
        // are still shown.
        if let Ok(authenticator) = hermod_engine::MailAuthenticator::system() {
            engine = engine.with_authentication(authenticator);
        }
        Ok(Self {
            engine,
            passwords,
            discoveries: Discoveries::default(),
            paths,
            default_data_dir,
        })
    }
}

fn session_passwords(app: &AppHandle) -> Arc<SessionPasswords> {
    let notifier = app.clone();
    Arc::new(SessionPasswords::new(move |account| {
        events::password_needed(&notifier, account);
    }))
}
