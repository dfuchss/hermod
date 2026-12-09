//! The accounts file (TOML, server settings only; passwords live in the keyring) and the
//! platform directories.

use crate::error::Error;
use hermod_core::AccountId;
use hermod_imap::{Security, ServerAddress};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Directory name under the platform config and data directories; the Tauri identifier, so
/// the app and the CLI share their files.
const APP_DIRECTORY: &str = "org.fuchss.hermod";

/// How a server connection is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionSecurity {
    /// TLS from the first byte (IMAP port 993, SMTP 465).
    Tls,
    /// STARTTLS on a plain connection (IMAP port 143, SMTP 587).
    StartTls,
}

/// The IMAP server of an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImapServer {
    pub host: String,
    pub port: u16,
    pub security: ConnectionSecurity,
    pub username: String,
}

impl ImapServer {
    pub fn address(&self) -> ServerAddress {
        ServerAddress {
            host: self.host.clone(),
            port: self.port,
            security: match self.security {
                ConnectionSecurity::Tls => Security::ImplicitTls,
                ConnectionSecurity::StartTls => Security::StartTls,
            },
        }
    }
}

/// The SMTP submission server of an account. It logs in with the account's (IMAP) password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpServer {
    pub host: String,
    pub port: u16,
    pub security: ConnectionSecurity,
    pub username: String,
}

impl SmtpServer {
    pub fn address(&self) -> hermod_smtp::SmtpServer {
        hermod_smtp::SmtpServer {
            host: self.host.clone(),
            port: self.port,
            security: match self.security {
                ConnectionSecurity::Tls => hermod_smtp::Security::ImplicitTls,
                ConnectionSecurity::StartTls => hermod_smtp::Security::StartTls,
            },
        }
    }
}

/// Who the account's mail is from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sender {
    /// Display name, e.g. `Ada Lovelace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub email: String,
}

/// `OpenPGP` settings of an account (`[account.openpgp]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPgpSettings {
    /// Fingerprint of the own key that signs (and that encrypted mail is also encrypted to);
    /// without it, the only secret key with a user ID for the sender address is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key: Option<String>,
    /// New messages start signed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_by_default: bool,
    /// New messages start encrypted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub encrypt_by_default: bool,
}

impl OpenPgpSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// One mail account. Without `smtp` and `sender` it can read mail but not send it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountConfig {
    pub id: AccountId,
    pub imap: ImapServer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smtp: Option<SmtpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<Sender>,
    #[serde(default, skip_serializing_if = "OpenPgpSettings::is_default")]
    pub openpgp: OpenPgpSettings,
}

/// Contents of the accounts file: `[[account]]` tables.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, rename = "account")]
    pub accounts: Vec<AccountConfig>,
}

impl Config {
    /// Reads the file; a missing file is an empty configuration.
    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(config_error(path, &error)),
        };
        toml::from_str(&text).map_err(|error| config_error(path, &error))
    }

    /// Writes the file, creating its directory.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        let text = toml::to_string(self).map_err(|error| config_error(path, &error))?;
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory).map_err(|error| config_error(directory, &error))?;
        }
        fs::write(path, text).map_err(|error| config_error(path, &error))
    }

    pub fn add_account(&mut self, account: AccountConfig) -> Result<(), Error> {
        if self.account(&account.id).is_some() {
            return Err(Error::DuplicateAccount(account.id.to_string()));
        }
        self.accounts.push(account);
        Ok(())
    }

    pub fn account(&self, id: &AccountId) -> Option<&AccountConfig> {
        self.accounts.iter().find(|account| &account.id == id)
    }
}

/// Where the accounts file and the offline store live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    /// The platform directories, e.g. `~/.config/org.fuchss.hermod/accounts.toml` and
    /// `~/.local/share/org.fuchss.hermod` on Linux, `~/Library/Application Support/...` on macOS.
    pub fn platform() -> Result<Self, Error> {
        let config_dir = dirs::config_dir().ok_or(Error::NoPlatformDirectories)?;
        let data_dir = dirs::data_dir().ok_or(Error::NoPlatformDirectories)?;
        Ok(Self {
            config_file: config_dir.join(APP_DIRECTORY).join("accounts.toml"),
            data_dir: data_dir.join(APP_DIRECTORY),
        })
    }
}

fn config_error(path: &Path, error: &impl std::fmt::Display) -> Error {
    Error::Config {
        path: path.to_owned(),
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str) -> AccountConfig {
        AccountConfig {
            id: AccountId::new(id).unwrap(),
            imap: ImapServer {
                host: "imap.example.org".to_owned(),
                port: 993,
                security: ConnectionSecurity::Tls,
                username: "me@example.org".to_owned(),
            },
            openpgp: OpenPgpSettings::default(),
            smtp: None,
            sender: None,
        }
    }

    #[test]
    fn smtp_settings_round_trip_and_stay_optional() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut sending = account("private");
        sending.smtp = Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: "me@example.org".to_owned(),
        });
        sending.sender = Some(Sender {
            name: Some("Me".to_owned()),
            email: "me@example.org".to_owned(),
        });
        let config = Config {
            accounts: vec![account("work"), sending],
        };
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[account.smtp]"), "{text}");
        assert_eq!(Config::load(&path).unwrap(), config);
    }

    #[test]
    fn accounts_round_trip_through_the_file() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("nested").join("accounts.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());

        let mut config = Config::default();
        config.add_account(account("work")).unwrap();
        config.save(&path).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[account]]"), "{text}");
        assert!(text.contains(r#"security = "tls""#), "{text}");
        assert!(!text.contains("password"));
        assert_eq!(Config::load(&path).unwrap(), config);
    }

    #[test]
    fn duplicate_accounts_are_rejected() {
        let mut config = Config::default();
        config.add_account(account("work")).unwrap();
        assert!(matches!(
            config.add_account(account("work")),
            Err(Error::DuplicateAccount(id)) if id == "work"
        ));
    }

    #[test]
    fn broken_file_names_its_path() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        fs::write(&path, "[[account]]\nid = 3").unwrap();
        let error = Config::load(&path).unwrap_err().to_string();
        assert!(error.contains("accounts.toml"), "{error}");
    }
}
