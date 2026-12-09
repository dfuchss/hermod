//! Passwords for the CLI's connections: the OS keyring, else a prompt (kept for the session).

use hermod_engine::{AccountId, Error, PasswordSource, secrets};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

/// Reads passwords from the keyring; without one (or without an entry) asks on the terminal.
/// Prompted passwords stay in memory only, for this process.
/// A password the server refused is not used again: the user is asked instead.
#[derive(Default)]
pub struct KeyringOrPrompt {
    known: Mutex<HashMap<AccountId, String>>,
    refused: Mutex<HashSet<AccountId>>,
}

impl PasswordSource for KeyringOrPrompt {
    fn password(&self, account: &AccountId) -> Result<String, Error> {
        // Held while prompting, so parallel connections of one account ask only once.
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(password) = known.get(account) {
            return Ok(password.clone());
        }
        let refused = self
            .refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(account);
        let stored = if refused {
            None
        } else {
            secrets::load_password(account).ok().flatten()
        };
        let password = match stored {
            Some(password) => password,
            None => rpassword::prompt_password(format!("Password for {account}: ")).map_err(
                |error| Error::Password {
                    account: account.to_string(),
                    reason: error.to_string(),
                },
            )?,
        };
        known.insert(account.clone(), password.clone());
        Ok(password)
    }

    fn rejected(&self, account: &AccountId, password: &str) {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known
            .get(account)
            .is_some_and(|current| current != password)
        {
            return;
        }
        known.remove(account);
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account.clone());
    }
}
