//! Account passwords in the OS keyring (keyring-core with the platform's native store).
//!
//! All passwords share one keyring entry (a JSON map from account id to password), so the
//! macOS Keychain asks once for the whole app instead of once per account. The map is kept in
//! memory to answer loads; a load it cannot answer and every change read the entry again first,
//! as another process (the CLI) may have changed it. Passwords of older versions (one entry per
//! account) move into the map when they are first read.
//!
//! Call [`use_platform_keyring`] once at startup. It picks the macOS Keychain, the Windows
//! Credential Manager or the Secret Service (Linux/BSD, via zbus). Without a store (e.g. Linux
//! without a Secret Service daemon) it fails; there is deliberately no file fallback, callers
//! ask for the password instead and keep it in memory. Tests install
//! `keyring_core::mock::Store` instead.

use crate::error::Error;
use hermod_core::AccountId;
use keyring_core::{CredentialStore, Entry};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Service and user name of the one entry holding every password. A service of its own: under
/// the legacy service any user name could be an account id.
const SECRETS_SERVICE: &str = "org.fuchss.hermod.secrets";
const SECRETS_USER: &str = "passwords";

/// Service name of the legacy per-account entries (Hermod 0.1); the user name is the account id.
const LEGACY_SERVICE: &str = "org.fuchss.hermod";

/// Passwords by account id, as stored in the secrets entry.
type Passwords = BTreeMap<String, String>;

/// The secrets entry as last read from or written to `store`.
struct CachedSecrets {
    /// The store the passwords came from. Holding it keeps its address from being reused, so a
    /// swapped default store (tests install mock stores) is never mistaken for this one.
    store: Arc<CredentialStore>,
    passwords: Passwords,
}

/// The process's cache of the secrets entry of the default store.
static CACHE: Mutex<Option<CachedSecrets>> = Mutex::new(None);

/// Makes the platform's native credential store the default store of keyring-core.
pub fn use_platform_keyring() -> Result<(), Error> {
    keyring_core::set_default_store(platform_store()?);
    Ok(())
}

#[cfg(target_os = "macos")]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    Ok(apple_native_keyring_store::keychain::Store::new()?)
}

#[cfg(target_os = "windows")]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    Ok(windows_native_keyring_store::Store::new()?)
}

/// Connects to the Secret Service over D-Bus; fails if no daemon provides it.
#[cfg(all(unix, not(target_os = "macos")))]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    Ok(zbus_secret_service_keyring_store::Store::new()?)
}

#[cfg(not(any(unix, target_os = "windows")))]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    Err(
        keyring_core::Error::NotSupportedByStore("no native keyring on this platform".into())
            .into(),
    )
}

/// Stores the account's password, replacing an older one (also a legacy entry).
pub fn save_password(account: &AccountId, password: &str) -> Result<(), Error> {
    save_in(&CACHE, default_store()?, account, password)
}

/// The stored password, or None if the keyring has none for the account.
pub fn load_password(account: &AccountId) -> Result<Option<String>, Error> {
    load_in(&CACHE, default_store()?, account)
}

/// Deletes the account's password (also a legacy entry); nothing stored is fine.
pub fn delete_password(account: &AccountId) -> Result<(), Error> {
    delete_in(&CACHE, default_store()?, account)
}

fn default_store() -> Result<Arc<CredentialStore>, Error> {
    keyring_core::get_default_store().ok_or_else(|| keyring_core::Error::NoDefaultStore.into())
}

fn save_in(
    cache: &Mutex<Option<CachedSecrets>>,
    store: Arc<CredentialStore>,
    account: &AccountId,
    password: &str,
) -> Result<(), Error> {
    change_passwords(cache, store.clone(), |passwords| {
        passwords.insert(account.to_string(), password.to_owned());
        true
    })?;
    // The map wins from now on, so a legacy entry left behind does no harm.
    let _ = delete_legacy(&store, account);
    Ok(())
}

/// A hit in the cache is answered from it. A miss reads the entry again (another process, such
/// as the CLI, may have added the password), then falls back to the account's legacy entry and
/// moves its password into the map. A damaged entry is an error.
fn load_in(
    cache: &Mutex<Option<CachedSecrets>>,
    store: Arc<CredentialStore>,
    account: &AccountId,
) -> Result<Option<String>, Error> {
    let mut cached = lock(cache);
    if let Some(password) =
        cached_passwords(&cached, &store).and_then(|passwords| passwords.get(account.as_str()))
    {
        return Ok(Some(password.clone()));
    }
    let mut passwords = read_passwords(&store)?;
    let found = passwords.get(account.as_str()).cloned();
    *cached = Some(CachedSecrets {
        store: store.clone(),
        passwords: passwords.clone(),
    });
    if found.is_some() {
        return Ok(found);
    }
    let password = match legacy_entry(&store, account)?.get_password() {
        Ok(password) => password,
        Err(keyring_core::Error::NoEntry) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    passwords.insert(account.to_string(), password.clone());
    // If the map cannot be written, the legacy entry stays and is read again next time.
    if write_passwords(&store, &passwords).is_ok() {
        *cached = Some(CachedSecrets {
            store: store.clone(),
            passwords,
        });
        let _ = delete_legacy(&store, account);
    }
    Ok(Some(password))
}

fn delete_in(
    cache: &Mutex<Option<CachedSecrets>>,
    store: Arc<CredentialStore>,
    account: &AccountId,
) -> Result<(), Error> {
    change_passwords(cache, store.clone(), |passwords| {
        passwords.remove(account.as_str()).is_some()
    })?;
    delete_legacy(&store, account)
}

/// Applies `change` (true if it changed anything) to the entry as stored right now, not to the
/// cache: another process may have changed the entry since it was read. The lock is held
/// throughout, so concurrent changes in this process never lose one another. A damaged entry
/// is started afresh, as its passwords are lost anyway and it must not block new ones.
fn change_passwords(
    cache: &Mutex<Option<CachedSecrets>>,
    store: Arc<CredentialStore>,
    change: impl FnOnce(&mut Passwords) -> bool,
) -> Result<(), Error> {
    let mut cached = lock(cache);
    let mut passwords = match read_passwords(&store) {
        Err(Error::Keyring(keyring_core::Error::BadDataFormat(..))) => Passwords::new(),
        read => read?,
    };
    if change(&mut passwords) {
        write_passwords(&store, &passwords)?;
    }
    *cached = Some(CachedSecrets { store, passwords });
    Ok(())
}

/// The cached passwords, if `cache` holds those of `store`.
fn cached_passwords<'cache>(
    cache: &'cache Option<CachedSecrets>,
    store: &Arc<CredentialStore>,
) -> Option<&'cache Passwords> {
    cache
        .as_ref()
        .filter(|secrets| Arc::ptr_eq(&secrets.store, store))
        .map(|secrets| &secrets.passwords)
}

fn lock(cache: &Mutex<Option<CachedSecrets>>) -> MutexGuard<'_, Option<CachedSecrets>> {
    cache.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The passwords of the secrets entry; none if there is no entry yet.
fn read_passwords(store: &Arc<CredentialStore>) -> Result<Passwords, Error> {
    match secrets_entry(store)?.get_password() {
        Ok(text) => serde_json::from_str(&text).map_err(|error| {
            keyring_core::Error::BadDataFormat(text.into_bytes(), Box::new(error)).into()
        }),
        Err(keyring_core::Error::NoEntry) => Ok(Passwords::new()),
        Err(error) => Err(error.into()),
    }
}

fn write_passwords(store: &Arc<CredentialStore>, passwords: &Passwords) -> Result<(), Error> {
    let text = serde_json::to_string(passwords)
        .map_err(|error| keyring_core::Error::Invalid("passwords".into(), error.to_string()))?;
    Ok(secrets_entry(store)?.set_password(&text)?)
}

fn delete_legacy(store: &Arc<CredentialStore>, account: &AccountId) -> Result<(), Error> {
    match legacy_entry(store, account)?.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn secrets_entry(store: &Arc<CredentialStore>) -> Result<Entry, Error> {
    Ok(Entry::new_in_store(store, SECRETS_SERVICE, SECRETS_USER)?)
}

fn legacy_entry(store: &Arc<CredentialStore>, account: &AccountId) -> Result<Entry, Error> {
    Ok(Entry::new_in_store(
        store,
        LEGACY_SERVICE,
        account.as_str(),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_store() -> Arc<CredentialStore> {
        keyring_core::mock::Store::new().unwrap()
    }

    fn empty_cache() -> Mutex<Option<CachedSecrets>> {
        Mutex::new(None)
    }

    fn account(id: &str) -> AccountId {
        AccountId::new(id).unwrap()
    }

    fn legacy_password(store: &Arc<CredentialStore>, id: &str) -> Option<String> {
        match legacy_entry(store, &account(id)).unwrap().get_password() {
            Ok(password) => Some(password),
            Err(keyring_core::Error::NoEntry) => None,
            Err(error) => panic!("legacy entry: {error}"),
        }
    }

    #[test]
    fn passwords_round_trip_through_the_default_store() {
        keyring_core::set_default_store(keyring_core::mock::Store::new().unwrap());
        let account = AccountId::new("work").unwrap();
        assert_eq!(load_password(&account).unwrap(), None);

        save_password(&account, "secret").unwrap();
        assert_eq!(load_password(&account).unwrap().as_deref(), Some("secret"));

        delete_password(&account).unwrap();
        assert_eq!(load_password(&account).unwrap(), None);
    }

    #[test]
    fn passwords_round_trip_through_the_secrets_entry() {
        let store = mock_store();
        let cache = empty_cache();
        save_in(&cache, store.clone(), &account("work"), "secret").unwrap();
        save_in(&cache, store.clone(), &account("work"), "newer").unwrap();
        assert_eq!(
            load_in(&cache, store.clone(), &account("work"))
                .unwrap()
                .as_deref(),
            Some("newer")
        );
        // Read anew from the keyring, as in the next run.
        assert_eq!(
            load_in(&empty_cache(), store.clone(), &account("work"))
                .unwrap()
                .as_deref(),
            Some("newer")
        );
        assert_eq!(legacy_password(&store, "work"), None);

        delete_in(&cache, store.clone(), &account("work")).unwrap();
        assert_eq!(
            load_in(&cache, store.clone(), &account("work")).unwrap(),
            None
        );
        assert_eq!(
            load_in(&empty_cache(), store, &account("work")).unwrap(),
            None
        );
    }

    #[test]
    fn one_entry_holds_the_passwords_of_several_accounts() {
        let store = mock_store();
        let cache = empty_cache();
        save_in(&cache, store.clone(), &account("work"), "one").unwrap();
        save_in(&cache, store.clone(), &account("home"), "two").unwrap();

        let stored = read_passwords(&store).unwrap();
        let expected = Passwords::from([
            ("home".to_owned(), "two".to_owned()),
            ("work".to_owned(), "one".to_owned()),
        ]);
        assert_eq!(stored, expected);

        delete_in(&cache, store.clone(), &account("work")).unwrap();
        let fresh = empty_cache();
        assert_eq!(
            load_in(&fresh, store.clone(), &account("work")).unwrap(),
            None
        );
        assert_eq!(
            load_in(&fresh, store, &account("home")).unwrap().as_deref(),
            Some("two")
        );
    }

    #[test]
    fn a_legacy_password_moves_into_the_secrets_entry() {
        let store = mock_store();
        legacy_entry(&store, &account("work"))
            .unwrap()
            .set_password("old")
            .unwrap();

        let cache = empty_cache();
        assert_eq!(
            load_in(&cache, store.clone(), &account("work"))
                .unwrap()
                .as_deref(),
            Some("old")
        );
        assert_eq!(legacy_password(&store, "work"), None);
        assert_eq!(
            read_passwords(&store)
                .unwrap()
                .get("work")
                .map(String::as_str),
            Some("old")
        );
        assert_eq!(
            load_in(&cache, store, &account("work")).unwrap().as_deref(),
            Some("old")
        );
    }

    #[test]
    fn deleting_a_password_deletes_its_legacy_entry() {
        let store = mock_store();
        legacy_entry(&store, &account("work"))
            .unwrap()
            .set_password("old")
            .unwrap();

        let cache = empty_cache();
        delete_in(&cache, store.clone(), &account("work")).unwrap();
        assert_eq!(legacy_password(&store, "work"), None);
        assert_eq!(load_in(&cache, store, &account("work")).unwrap(), None);
    }

    #[test]
    fn saving_a_password_replaces_its_legacy_entry() {
        let store = mock_store();
        legacy_entry(&store, &account("work"))
            .unwrap()
            .set_password("old")
            .unwrap();

        save_in(&empty_cache(), store.clone(), &account("work"), "new").unwrap();
        assert_eq!(legacy_password(&store, "work"), None);
        assert_eq!(
            load_in(&empty_cache(), store, &account("work"))
                .unwrap()
                .as_deref(),
            Some("new")
        );
    }

    #[test]
    fn concurrent_saves_keep_every_password() {
        let store = mock_store();
        let cache = empty_cache();
        let ids: Vec<String> = (0..8).map(|number| format!("account-{number}")).collect();
        std::thread::scope(|scope| {
            for id in &ids {
                let (cache, store) = (&cache, store.clone());
                scope.spawn(move || save_in(cache, store, &account(id), id).unwrap());
            }
        });

        let stored = read_passwords(&store).unwrap();
        assert_eq!(stored.len(), ids.len());
        for id in &ids {
            assert_eq!(stored.get(id), Some(id));
        }
    }

    #[test]
    fn another_store_is_read_anew() {
        let (first, second) = (mock_store(), mock_store());
        let cache = empty_cache();
        save_in(&cache, first.clone(), &account("work"), "secret").unwrap();
        assert_eq!(load_in(&cache, second, &account("work")).unwrap(), None);
        assert_eq!(
            load_in(&cache, first, &account("work")).unwrap().as_deref(),
            Some("secret")
        );
    }

    #[test]
    fn a_save_keeps_a_password_another_process_added() {
        let store = mock_store();
        let cache = empty_cache();
        save_in(&cache, store.clone(), &account("work"), "one").unwrap();
        // The CLI writes the entry behind the cache's back.
        let mut theirs = read_passwords(&store).unwrap();
        theirs.insert("cli".to_owned(), "two".to_owned());
        write_passwords(&store, &theirs).unwrap();

        save_in(&cache, store.clone(), &account("home"), "three").unwrap();
        let stored = read_passwords(&store).unwrap();
        assert_eq!(stored.get("cli").map(String::as_str), Some("two"));
        assert_eq!(stored.get("work").map(String::as_str), Some("one"));
        assert_eq!(stored.get("home").map(String::as_str), Some("three"));
    }

    #[test]
    fn a_load_finds_a_password_another_process_added() {
        let store = mock_store();
        let cache = empty_cache();
        save_in(&cache, store.clone(), &account("work"), "one").unwrap();
        assert_eq!(
            load_in(&cache, store.clone(), &account("cli")).unwrap(),
            None
        );
        let mut theirs = read_passwords(&store).unwrap();
        theirs.insert("cli".to_owned(), "two".to_owned());
        write_passwords(&store, &theirs).unwrap();

        assert_eq!(
            load_in(&cache, store, &account("cli")).unwrap().as_deref(),
            Some("two")
        );
    }

    #[test]
    fn a_damaged_entry_fails_loads_but_not_saves() {
        let store = mock_store();
        secrets_entry(&store)
            .unwrap()
            .set_password("not json")
            .unwrap();
        let cache = empty_cache();
        assert!(load_in(&cache, store.clone(), &account("work")).is_err());
        delete_in(&cache, store.clone(), &account("work")).unwrap();

        save_in(&cache, store.clone(), &account("work"), "new").unwrap();
        assert_eq!(
            load_in(&empty_cache(), store, &account("work"))
                .unwrap()
                .as_deref(),
            Some("new")
        );
    }
}
