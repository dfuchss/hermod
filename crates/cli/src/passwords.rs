//! Passwords for the CLI's connections: the OS keyring, else a prompt (kept for the session).

use hermod_engine::{AccountId, Error, PasswordSource, secrets};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

/// Reads passwords from the keyring; without one (or without an entry) asks on the terminal.
/// Prompted passwords stay in memory only, for this process.
#[derive(Default)]
pub struct KeyringOrPrompt {
    known: Mutex<HashMap<AccountId, String>>,
}

impl PasswordSource for KeyringOrPrompt {
    fn password(&self, account: &AccountId) -> Result<String, Error> {
        // Held while prompting, so parallel connections of one account ask only once.
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(password) = known.get(account) {
            return Ok(password.clone());
        }
        let password = match secrets::load_password(account) {
            Ok(Some(password)) => password,
            Ok(None) | Err(_) => rpassword::prompt_password(format!("Password for {account}: "))
                .map_err(|error| Error::Password {
                    account: account.to_string(),
                    reason: error.to_string(),
                })?,
        };
        known.insert(account.clone(), password.clone());
        Ok(password)
    }
}
