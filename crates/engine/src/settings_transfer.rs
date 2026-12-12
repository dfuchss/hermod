//! Exporting the settings to a file and importing them on another computer.
//!
//! The export is the accounts file as the engine has it: accounts (servers, users, senders,
//! security choices), identities, signatures and preferences. It holds no secret (passwords
//! live in the keyring) and no path of this computer. The import reads such a file as
//! untrusted input: a preview says what it would do per account, and only what the user then
//! chooses is applied. Accounts that only an accounts file may set up (insecure plain-text
//! connections to this computer, for test servers) are refused. New accounts have no password
//! yet: the app asks for it.

use crate::config::{AccountConfig, Config, ConnectionSecurity, DavAccountConfig, Incoming};
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::AccountId;
use hermod_protocol::{
    AccountChange, SettingsChange, SettingsImport, SettingsImported, SettingsPreview,
};
use std::path::PathBuf;

/// The largest settings file an import reads.
pub const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;

/// The first lines of an exported file.
const EXPORT_HEADER: &str = "# Hermod settings, exported without passwords (they stay in \
                             the keyring).\n# Import them in Settings > Accounts.\n\n";

impl<C: Connector> Engine<C> {
    /// The settings as an accounts file (TOML), without secrets. Without the mail rules too:
    /// they name folders by this computer's mailbox ids.
    pub fn settings_export(&self) -> Result<String, Error> {
        let mut config = self.config();
        config.rules.clear();
        let text = toml::to_string(&config).map_err(|error| {
            Error::Transfer(format!("the settings could not be written: {error}"))
        })?;
        Ok(format!("{EXPORT_HEADER}{text}"))
    }

    /// Writes [`Self::settings_export`] to `path` (atomically, mode 0600).
    pub async fn export_settings(&self, path: PathBuf) -> Result<(), Error> {
        let text = self.settings_export()?;
        crate::export::write_private(path, text.into_bytes()).await
    }

    /// Reads a settings file: what importing it would do (nothing is changed).
    pub fn preview_settings(&self, text: &str) -> Result<(Config, SettingsPreview), Error> {
        let config: Config = toml::from_str(text).map_err(|error| {
            Error::Transfer(format!("this is not a Hermod settings file: {error}"))
        })?;
        let mut accounts: Vec<AccountChange> = config
            .accounts
            .iter()
            .map(|account| self.mail_change(account))
            .collect();
        accounts.extend(config.dav.iter().map(|account| self.dav_change(account)));
        let known = self.signatures();
        let new_signatures = config
            .signatures
            .iter()
            .filter(|signature| is_new_signature(signature, &known))
            .map(|signature| signature.name.clone())
            .collect();
        let preview = SettingsPreview {
            token: 0,
            accounts,
            new_signatures,
            has_preferences: true,
        };
        Ok((config, preview))
    }

    /// Applies what the user chose from a previewed settings file `config`: creates or updates
    /// the chosen accounts (one failing does not stop the others), then the signatures and
    /// identities, then the preferences.
    pub async fn import_settings(
        &self,
        config: Config,
        choice: &SettingsImport,
    ) -> Result<SettingsImported, Error> {
        let mut done = SettingsImported::default();
        let chosen = |id: &AccountId| {
            choice
                .accounts
                .iter()
                .any(|wanted| *wanted == id.to_string())
        };
        for account in config.accounts.iter().filter(|account| chosen(&account.id)) {
            let change = self.mail_change(account);
            let result = match change.change {
                SettingsChange::Create => self.add_account(account.clone()).await,
                SettingsChange::Update => self.update_account(account.clone()).await,
                SettingsChange::Unchanged => continue,
                SettingsChange::Refused => Err(refused(&change)),
            };
            record(&mut done, &change, result);
        }
        for account in config.dav.iter().filter(|account| chosen(&account.id)) {
            let change = self.dav_change(account);
            let result = match change.change {
                SettingsChange::Create => self.add_dav_account(account.clone()).await,
                SettingsChange::Update => self.update_dav_account(account.clone()).await,
                SettingsChange::Unchanged => continue,
                SettingsChange::Refused => Err(refused(&change)),
            };
            record(&mut done, &change, result);
        }
        if choice.signatures {
            self.import_signatures(&config, &done).await?;
        }
        if choice.preferences {
            self.import_preferences(&config).await?;
        }
        Ok(done)
    }

    fn mail_change(&self, account: &AccountConfig) -> AccountChange {
        let (kind, security) = match &account.incoming {
            Incoming::Imap(server) => ("IMAP", server.security),
            Incoming::Pop3(server) => ("POP3", server.security),
        };
        let mut change = AccountChange {
            id: account.id.to_string(),
            kind: kind.to_owned(),
            server: format!("{}@{}", account.username(), account.host()),
            change: SettingsChange::Create,
            reason: None,
        };
        let insecure = security == ConnectionSecurity::InsecurePlainLoopback
            || account
                .smtp
                .as_ref()
                .is_some_and(|smtp| smtp.security == ConnectionSecurity::InsecurePlainLoopback);
        let refusal = id_problem(&account.id)
            .or_else(|| insecure.then(|| INSECURE.to_owned()))
            .or_else(|| self.dav_account(&account.id).ok().map(|_| TAKEN.to_owned()));
        if let Some(reason) = refusal {
            return refuse(change, reason);
        }
        if let Ok(existing) = self.account(&account.id) {
            if existing.pop3().is_some() != account.pop3().is_some() {
                return refuse(
                    change,
                    "IMAP and POP3 cannot change into each other".to_owned(),
                );
            }
            change.change = if existing == *account {
                SettingsChange::Unchanged
            } else {
                SettingsChange::Update
            };
            if (existing.host(), existing.username()) != (account.host(), account.username())
                && account.pop3().is_none()
            {
                change.reason = Some(ANEW.to_owned());
            }
        }
        change
    }

    fn dav_change(&self, account: &DavAccountConfig) -> AccountChange {
        let mut change = AccountChange {
            id: account.id.to_string(),
            kind: "DAV".to_owned(),
            server: format!("{} at {}", account.username, account.url),
            change: SettingsChange::Create,
            reason: None,
        };
        let refusal = id_problem(&account.id)
            .or_else(|| {
                (account.insecure_plain_loopback || !account.url.starts_with("https://"))
                    .then(|| INSECURE.to_owned())
            })
            .or_else(|| self.account(&account.id).ok().map(|_| TAKEN.to_owned()));
        if let Some(reason) = refusal {
            return refuse(change, reason);
        }
        if let Ok(existing) = self.dav_account(&account.id) {
            change.change = if existing == *account {
                SettingsChange::Unchanged
            } else {
                SettingsChange::Update
            };
        }
        change
    }

    /// Adds the file's new signatures, and gives the imported accounts the file's identities.
    async fn import_signatures(
        &self,
        config: &Config,
        done: &SettingsImported,
    ) -> Result<(), Error> {
        let mut signatures = self.signatures();
        signatures.extend(
            config
                .signatures
                .iter()
                .filter(|signature| is_new_signature(signature, &signatures))
                .cloned()
                .collect::<Vec<_>>(),
        );
        self.set_signatures(signatures).await?;
        let imported: Vec<&String> = done.created.iter().chain(&done.updated).collect();
        let known = self.signatures();
        let old = {
            let mut user = self.user_settings();
            let old = user.clone();
            let ours = |id: &AccountId| imported.iter().any(|wanted| **wanted == id.to_string());
            user.identities.retain(|identity| !ours(&identity.account));
            for identity in config
                .identities
                .iter()
                .filter(|identity| ours(&identity.account))
            {
                let mut identity = identity.clone();
                for choice in [
                    &mut identity.new_mail_signature,
                    &mut identity.reply_signature,
                ] {
                    if choice
                        .as_ref()
                        .is_some_and(|id| !known.iter().any(|s| &s.id == id))
                    {
                        *choice = None;
                    }
                }
                user.identities.push(identity);
            }
            old
        };
        self.save_or_restore(old).await
    }

    async fn import_preferences(&self, config: &Config) -> Result<(), Error> {
        let old = {
            let mut user = self.user_settings();
            let old = user.clone();
            user.preferences = config.preferences();
            user.undo_window = config.undo.window();
            old
        };
        self.save_or_restore(old).await
    }
}

const INSECURE: &str = "it connects without TLS: only the accounts file itself can set that up";
const TAKEN: &str = "another kind of account has this name";
const ANEW: &str = "another server or user: its mail is downloaded anew";

/// Why an account id from a file is unfit, if it is: it names a keyring entry.
fn id_problem(id: &AccountId) -> Option<String> {
    let text = id.to_string();
    let fit = (1..=64).contains(&text.chars().count())
        && text.trim() == text
        && !text.chars().any(char::is_control);
    (!fit).then(|| "its name is empty, too long or has control characters".to_owned())
}

fn refuse(mut change: AccountChange, reason: String) -> AccountChange {
    change.change = SettingsChange::Refused;
    change.reason = Some(reason);
    change
}

fn refused(change: &AccountChange) -> Error {
    Error::Transfer(change.reason.clone().unwrap_or_default())
}

fn record(done: &mut SettingsImported, change: &AccountChange, result: Result<(), Error>) {
    match (result, change.change) {
        (Ok(()), SettingsChange::Create) => done.created.push(change.id.clone()),
        (Ok(()), _) => done.updated.push(change.id.clone()),
        (Err(error), _) => done.failed.push((change.id.clone(), error.to_string())),
    }
}

/// Whether a signature of the file is new here: neither its id nor its name is taken.
fn is_new_signature(
    signature: &hermod_protocol::Signature,
    known: &[hermod_protocol::Signature],
) -> bool {
    !known.iter().any(|other| {
        (!signature.id.is_empty() && other.id == signature.id)
            || other
                .name
                .trim()
                .eq_ignore_ascii_case(signature.name.trim())
    })
}
