//! Account passwords for the engine's connections: the OS keyring, else what the user typed in
//! this session. Typed passwords stay in memory only.

use hermod_engine::{AccountId, Error, PasswordSource, secrets};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

/// Called with an account whose password is neither known nor in the keyring.
type OnMissing = Box<dyn Fn(&AccountId) + Send + Sync>;

pub(crate) struct SessionPasswords {
    typed: Mutex<HashMap<AccountId, String>>,
    /// Accounts that needed a password and got none yet, for a UI that starts late.
    missing: Mutex<HashSet<AccountId>>,
    on_missing: OnMissing,
}

impl SessionPasswords {
    pub(crate) fn new(on_missing: impl Fn(&AccountId) + Send + Sync + 'static) -> Self {
        Self {
            typed: Mutex::new(HashMap::new()),
            missing: Mutex::new(HashSet::new()),
            on_missing: Box::new(on_missing),
        }
    }

    /// Keeps `password` for this session.
    pub(crate) fn remember(&self, account: AccountId, password: String) {
        lock(&self.missing).remove(&account);
        lock(&self.typed).insert(account, password);
    }

    /// The accounts still waiting for a password, sorted.
    pub(crate) fn missing(&self) -> Vec<String> {
        let mut accounts: Vec<String> = lock(&self.missing)
            .iter()
            .map(ToString::to_string)
            .collect();
        accounts.sort();
        accounts
    }
}

impl PasswordSource for SessionPasswords {
    fn password(&self, account: &AccountId) -> Result<String, Error> {
        if let Some(password) = lock(&self.typed).get(account) {
            return Ok(password.clone());
        }
        let reason = match secrets::load_password(account) {
            Ok(Some(password)) => return Ok(password),
            Ok(None) => "the OS keyring has none".to_owned(),
            Err(error) => error.to_string(),
        };
        lock(&self.missing).insert(account.clone());
        (self.on_missing)(account);
        Err(Error::Password {
            account: account.to_string(),
            reason,
        })
    }
}

/// The guarded data stays consistent even if a holder panicked: every update is one call.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Installs keyring-core's mock store once per test binary: tests run in parallel and must not
/// replace each other's store.
#[cfg(test)]
pub(crate) fn use_mock_keyring() {
    static MOCK: std::sync::Once = std::sync::Once::new();
    MOCK.call_once(|| {
        keyring_core::set_default_store(keyring_core::mock::Store::new().unwrap());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn account() -> AccountId {
        AccountId::new("unknown").unwrap()
    }

    #[test]
    fn missing_password_is_reported_until_typed() {
        use_mock_keyring();
        let reported = Arc::new(Mutex::new(Vec::new()));
        let reported_by_callback = Arc::clone(&reported);
        let passwords = SessionPasswords::new(move |account| {
            lock(&reported_by_callback).push(account.to_string());
        });

        assert!(passwords.password(&account()).is_err());
        assert_eq!(*lock(&reported), ["unknown"]);
        assert_eq!(passwords.missing(), ["unknown"]);

        passwords.remember(account(), "secret".to_owned());
        assert_eq!(passwords.password(&account()).unwrap(), "secret");
        assert_eq!(passwords.missing(), Vec::<String>::new());
    }
}
