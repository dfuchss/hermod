//! Account passwords for the engine's connections: the OS keyring, else what the user typed in
//! this session. A typed password goes to the keyring too (see `mail::keep_password`) and stays
//! in memory for the session, which is all that is left when the keyring refuses it.

use hermod_engine::{AccountId, Error, PasswordSource, secrets};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

/// Called with an account whose password is neither known nor in the keyring.
type OnMissing = Box<dyn Fn(&AccountId) + Send + Sync>;

/// One account's password state in a [`SessionPasswords`].
pub(crate) struct Snapshot {
    typed: Option<String>,
    missing: bool,
    rejected: bool,
}

pub(crate) struct SessionPasswords {
    typed: Mutex<HashMap<AccountId, String>>,
    /// Accounts that needed a password and got none yet, for a UI that starts late.
    missing: Mutex<HashSet<AccountId>>,
    /// Accounts whose password (typed or from the keyring) the server refused: no login is
    /// tried with it again until the user types a new one.
    rejected: Mutex<HashSet<AccountId>>,
    on_missing: OnMissing,
}

impl SessionPasswords {
    pub(crate) fn new(on_missing: impl Fn(&AccountId) + Send + Sync + 'static) -> Self {
        Self {
            typed: Mutex::new(HashMap::new()),
            missing: Mutex::new(HashSet::new()),
            rejected: Mutex::new(HashSet::new()),
            on_missing: Box::new(on_missing),
        }
    }

    /// Keeps `password` for this session.
    pub(crate) fn remember(&self, account: AccountId, password: String) {
        // Held throughout (like in `rejected`), so a refusal of the old password cannot fall
        // between clearing the refusal and storing the new one.
        let mut typed = lock(&self.typed);
        lock(&self.missing).remove(&account);
        lock(&self.rejected).remove(&account);
        typed.insert(account, password);
    }

    /// The password typed (or kept) for this session, if any.
    #[cfg(test)]
    pub(crate) fn typed(&self, account: &AccountId) -> Option<String> {
        lock(&self.typed).get(account).cloned()
    }

    /// What this session knows about the account's password, for [`Self::restore`].
    pub(crate) fn snapshot(&self, account: &AccountId) -> Snapshot {
        let typed = lock(&self.typed);
        Snapshot {
            typed: typed.get(account).cloned(),
            missing: lock(&self.missing).contains(account),
            rejected: lock(&self.rejected).contains(account),
        }
    }

    /// Puts back what [`Self::snapshot`] took: also a refusal, so a password the server
    /// refused is not tried again.
    pub(crate) fn restore(&self, account: &AccountId, snapshot: Snapshot) {
        let mut typed = lock(&self.typed);
        let mut missing = lock(&self.missing);
        let mut rejected = lock(&self.rejected);
        match snapshot.typed {
            Some(password) => typed.insert(account.clone(), password),
            None => typed.remove(account),
        };
        if snapshot.missing {
            missing.insert(account.clone());
        } else {
            missing.remove(account);
        }
        if snapshot.rejected {
            rejected.insert(account.clone());
        } else {
            rejected.remove(account);
        }
    }

    /// Forgets everything about a removed account.
    pub(crate) fn forget(&self, account: &AccountId) {
        lock(&self.typed).remove(account);
        lock(&self.missing).remove(account);
        lock(&self.rejected).remove(account);
    }

    /// Records that the account waits for the user; tells the UI once (not on every retry).
    fn ask_for(&self, account: &AccountId) {
        if lock(&self.missing).insert(account.clone()) {
            (self.on_missing)(account);
        }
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
        let reason = if lock(&self.rejected).contains(account) {
            "the server refused it; type it again".to_owned()
        } else {
            if let Some(password) = lock(&self.typed).get(account) {
                return Ok(password.clone());
            }
            match secrets::load_password(account) {
                Ok(Some(password)) => return Ok(password),
                Ok(None) => "the OS keyring has none".to_owned(),
                Err(error) => error.to_string(),
            }
        };
        self.ask_for(account);
        Err(Error::Password {
            account: account.to_string(),
            reason,
        })
    }

    fn rejected(&self, account: &AccountId, password: &str) {
        let mut typed = lock(&self.typed);
        // Typed anew while the refused login was under way: the new one is tried next.
        if typed
            .get(account)
            .is_some_and(|current| current != password)
        {
            return;
        }
        typed.remove(account);
        lock(&self.rejected).insert(account.clone());
        drop(typed);
        self.ask_for(account);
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

        // Asked once, not on every retry.
        assert!(passwords.password(&account()).is_err());
        assert_eq!(*lock(&reported), ["unknown"]);

        passwords.remember(account(), "secret".to_owned());
        assert_eq!(passwords.password(&account()).unwrap(), "secret");
        assert_eq!(passwords.missing(), Vec::<String>::new());
    }

    #[test]
    fn refused_password_is_not_tried_again_until_typed_anew() {
        use_mock_keyring();
        let account = AccountId::new("refused").unwrap();
        secrets::save_password(&account, "stale").unwrap();
        let reported = Arc::new(Mutex::new(Vec::new()));
        let reported_by_callback = Arc::clone(&reported);
        let passwords = SessionPasswords::new(move |account| {
            lock(&reported_by_callback).push(account.to_string());
        });
        assert_eq!(passwords.password(&account).unwrap(), "stale");

        passwords.rejected(&account, "stale");

        // Neither the keyring's password nor any other is handed out: no login is tried.
        assert!(passwords.password(&account).is_err());
        assert!(passwords.password(&account).is_err());
        assert_eq!(*lock(&reported), ["refused"]);
        assert_eq!(passwords.missing(), ["refused"]);

        passwords.remember(account.clone(), "fresh".to_owned());
        assert_eq!(passwords.password(&account).unwrap(), "fresh");
        assert_eq!(passwords.missing(), Vec::<String>::new());
    }

    #[test]
    fn restoring_a_snapshot_keeps_a_refusal() {
        use_mock_keyring();
        let account = AccountId::new("refused-before-edit").unwrap();
        let passwords = SessionPasswords::new(|_| {});
        passwords.remember(account.clone(), "wrong".to_owned());
        passwords.rejected(&account, "wrong");
        let before = passwords.snapshot(&account);

        passwords.remember(account.clone(), "edited".to_owned());
        passwords.restore(&account, before);

        assert!(passwords.password(&account).is_err());
        assert_eq!(passwords.missing(), vec!["refused-before-edit".to_owned()]);
    }

    #[test]
    fn refusal_of_an_older_password_keeps_the_one_typed_since() {
        use_mock_keyring();
        let account = AccountId::new("retyped").unwrap();
        let passwords = SessionPasswords::new(|_| {});
        passwords.remember(account.clone(), "old".to_owned());
        assert_eq!(passwords.password(&account).unwrap(), "old");

        // The login with "old" is refused only after the user typed "new".
        passwords.remember(account.clone(), "new".to_owned());
        passwords.rejected(&account, "old");

        assert_eq!(passwords.password(&account).unwrap(), "new");
        assert_eq!(passwords.missing(), Vec::<String>::new());
        passwords.rejected(&account, "new");
        assert!(passwords.password(&account).is_err());
    }
}
