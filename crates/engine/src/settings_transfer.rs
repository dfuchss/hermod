//! Exporting the settings to a file and importing them on another computer.
//!
//! The export is the accounts file as the engine has it: accounts (servers, users, senders,
//! security choices), identities, signatures and preferences. It holds no secret (passwords
//! live in the keyring) and no path of this computer. The import reads such a file as
//! untrusted input: a preview says what it would do per account, and only what the user then
//! chooses is applied. Accounts that only an accounts file may set up (insecure plain-text
//! connections to this computer, for test servers) are refused. New accounts have no password
//! yet: the app asks for it.
//!
//! The rules of the account editor hold: an existing account is not pointed at another server
//! or user (its stored password would go there), and its security settings (`OpenPGP`, S/MIME
//! with Autocrypt, the DKIM check and the trusted authserv-id) stay as they are; new accounts
//! start with the default ones. A new account's servers outside its address's domain (a DAV
//! account's: its user name's, if that is an address) are listed, and the app does not choose
//! such an account for the user.

use crate::accounts::DavEdit;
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
            .map(|account| self.mail_change(account).0)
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
            let (change, account) = self.mail_change(account);
            let result = match change.change {
                SettingsChange::Create => self.add_account(account).await,
                SettingsChange::Update => self.update_account(account).await,
                SettingsChange::Unchanged => continue,
                SettingsChange::Refused => Err(refused(&change)),
            };
            record(&mut done, &change, result);
        }
        for account in config.dav.iter().filter(|account| chosen(&account.id)) {
            let change = self.dav_change(account);
            let result = match change.change {
                SettingsChange::Create => self.add_dav_account(account.clone()).await,
                SettingsChange::Update => self.import_dav_update(account).await,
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

    /// What importing the mail account `account` would do, and the account it would set:
    /// the file's, with the security settings of the account it updates (or the defaults).
    fn mail_change(&self, account: &AccountConfig) -> (AccountChange, AccountConfig) {
        let existing = self.account(&account.id).ok();
        let imported = with_security_of(account, existing.as_ref());
        let (kind, security) = match &account.incoming {
            Incoming::Imap(server) => ("IMAP", server.security),
            Incoming::Pop3(server) => ("POP3", server.security),
        };
        let mut change = AccountChange {
            id: account.id.to_string(),
            kind: kind.to_owned(),
            server: servers(account),
            change: SettingsChange::Create,
            reason: None,
            foreign_hosts: Vec::new(),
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
            return (refuse(change, reason), imported);
        }
        let Some(existing) = existing else {
            change.foreign_hosts = foreign_hosts(account);
            change.reason = security_note(account, &imported);
            return (change, imported);
        };
        if existing.pop3().is_some() != account.pop3().is_some() {
            let reason = "IMAP and POP3 cannot change into each other".to_owned();
            return (refuse(change, reason), imported);
        }
        if password_goes_elsewhere(&existing, account) {
            return (refuse(change, ELSEWHERE.to_owned()), imported);
        }
        change.change = if existing == imported {
            SettingsChange::Unchanged
        } else {
            SettingsChange::Update
        };
        change.reason = security_note(account, &imported);
        (change, imported)
    }

    /// Updates the DAV account from the file, if it is still on the same server: `dav_change`
    /// checked that without the lifecycle lock, and an edit may have come in between.
    async fn import_dav_update(&self, account: &DavAccountConfig) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        if let Ok(existing) = self.dav_account(&account.id)
            && !existing.same_server(account)
        {
            return Err(Error::Transfer(ELSEWHERE.to_owned()));
        }
        self.update_dav_account_locked(account.clone(), DavEdit::Import)
            .await
    }

    fn dav_change(&self, account: &DavAccountConfig) -> AccountChange {
        // The address as it will be stored (a bare host name is an https address).
        let account = &DavAccountConfig {
            url: crate::normalized_url(&account.url),
            ..account.clone()
        };
        let mut change = AccountChange {
            id: account.id.to_string(),
            kind: "DAV".to_owned(),
            server: format!("{} at {}", account.username, account.url),
            change: SettingsChange::Create,
            reason: None,
            foreign_hosts: Vec::new(),
        };
        let refusal = id_problem(&account.id)
            .or_else(|| {
                (account.insecure_plain_loopback || !crate::is_https(&account.url))
                    .then(|| INSECURE.to_owned())
            })
            .or_else(|| self.account(&account.id).ok().map(|_| TAKEN.to_owned()));
        if let Some(reason) = refusal {
            return refuse(change, reason);
        }
        if let Ok(existing) = self.dav_account(&account.id) {
            if !existing.same_server(account) {
                return refuse(change, ELSEWHERE.to_owned());
            }
            // The file's account as it would be kept (its URL already is): another spelling of
            // the same address or hrefs changes nothing.
            let mut imported = account.clone();
            imported.collections.normalise();
            let stored = DavAccountConfig {
                url: crate::normalized_url(&existing.url),
                ..existing
            };
            change.change = if stored == imported {
                SettingsChange::Unchanged
            } else {
                SettingsChange::Update
            };
        } else {
            change.foreign_hosts = dav_foreign_hosts(account);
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
            // Local is this device's address book: whether it is the default stays as here.
            let contacts = user.preferences.contacts;
            user.preferences = config.preferences();
            user.preferences.contacts = contacts;
            user.undo_window = config.undo.window();
            user.smart_inbox = config.smart_inbox.clone();
            old
        };
        self.save_or_restore(old).await
    }
}

const INSECURE: &str = "it connects without TLS: only the accounts file itself can set that up";
const TAKEN: &str = "another kind of account has this name";
const ELSEWHERE: &str = "it names another server or user than this account has: Hermod \
                         sends its password there only once you type it, in the account's \
                         settings";
const SECURITY: &str = "its security settings (OpenPGP, S/MIME, sender checks) are not \
                        imported: they stay as set here";

/// `account` with the security settings of `existing` (the account it updates), or the
/// default ones for a new account.
fn with_security_of(account: &AccountConfig, existing: Option<&AccountConfig>) -> AccountConfig {
    AccountConfig {
        openpgp: existing.map_or_default(|known| known.openpgp.clone()),
        smime: existing.map_or_default(|known| known.smime.clone()),
        authentication: existing.map_or_default(|known| known.authentication.clone()),
        ..account.clone()
    }
}

/// The user and incoming server, and the sending server if it is another host.
fn servers(account: &AccountConfig) -> String {
    let incoming = format!("{}@{}", account.username(), account.host());
    match account
        .smtp
        .as_ref()
        .filter(|smtp| !same_host(&smtp.host, account.host()))
    {
        Some(smtp) => format!(
            "{incoming}, sending through {}@{}",
            smtp.username, smtp.host
        ),
        None => incoming,
    }
}

/// Whether the changed account would log in somewhere the stored password never went: another
/// incoming server or user, or another (or a first) SMTP server or user (as in the account
/// editor).
fn password_goes_elsewhere(current: &AccountConfig, changed: &AccountConfig) -> bool {
    let incoming =
        !same_host(current.host(), changed.host()) || current.username() != changed.username();
    let smtp = changed.smtp.as_ref().is_some_and(|new| {
        current
            .smtp
            .as_ref()
            .is_none_or(|old| !same_host(&old.host, &new.host) || old.username != new.username)
    });
    incoming || smtp
}

/// Host names compared as DNS does: without case or a trailing dot.
fn same_host(one: &str, other: &str) -> bool {
    let normal = |host: &str| host.trim().trim_end_matches('.').to_ascii_lowercase();
    normal(one) == normal(other)
}

/// The host a URL names, in lower case; None if it names none.
fn url_host(url: &str) -> Option<String> {
    let parsed = url::Url::parse(&crate::normalized_url(url)).ok()?;
    parsed.host_str().map(str::to_ascii_lowercase)
}

/// The servers of `account` outside the domain of its address (the sender's, else the user
/// name's); none if it has no address.
fn foreign_hosts(account: &AccountConfig) -> Vec<String> {
    let address = account
        .sender
        .as_ref()
        .map_or_else(|| account.username(), |sender| sender.email.as_str());
    let Some((_, domain)) = address.rsplit_once('@') else {
        return Vec::new();
    };
    let hosts =
        std::iter::once(account.host()).chain(account.smtp.as_ref().map(|smtp| smtp.host.as_str()));
    crate::discovery::trust::foreign_hosts(hosts, &[domain.to_owned()])
}

/// The server of a new DAV account if it lies outside the domain of its user name, when that
/// is an address (as a mail account's servers are checked against its address): the file
/// could otherwise send the password the app asks for to any server.
fn dav_foreign_hosts(account: &DavAccountConfig) -> Vec<String> {
    let Some((_, domain)) = account.username.rsplit_once('@') else {
        return Vec::new();
    };
    let Some(host) = url_host(&account.url) else {
        return Vec::new();
    };
    crate::discovery::trust::foreign_hosts([host.as_str()], &[domain.to_owned()])
}

/// The note that the file's security settings for an account are left out, if they differ.
fn security_note(file: &AccountConfig, imported: &AccountConfig) -> Option<String> {
    let differs = file.openpgp != imported.openpgp
        || file.smime != imported.smime
        || file.authentication != imported.authentication;
    differs.then(|| SECURITY.to_owned())
}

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
