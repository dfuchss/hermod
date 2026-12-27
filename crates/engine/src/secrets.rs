//! Account passwords in the OS keyring (keyring-core with the platform's native store).
//!
//! All passwords share one keyring entry (a JSON map from account id to password), so the
//! macOS Keychain asks once for the whole app instead of once per account. The map is kept in
//! memory to answer loads; a load it cannot answer and every change read the entry again first,
//! as another process (the CLI) may have changed it. Passwords of older versions (one entry per
//! account) move into the map when they are first read.
//!
//! Every accounts file has an entry of its own, so an account of a test setup
//! never sees or replaces the password of a real account with the same id.
//!
//! Call [`use_platform_keyring`] once at startup. It picks the macOS Keychain, the Windows
//! Credential Manager or the Secret Service (Linux/BSD, via zbus). Without a store (e.g. Linux
//! without a Secret Service daemon) it fails; there is deliberately no file fallback, callers
//! ask for the password instead and keep it in memory. Tests install
//! `keyring_core::mock::Store` instead.

use crate::config::{Paths, resolved_location};
use crate::error::Error;
use hermod_core::AccountId;
use keyring_core::{CredentialStore, Entry};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Service and user name of the entry holding every password of the platform's accounts file;
/// the user names of other accounts files start with this one ([`Profile::Other`]). A service
/// of its own: under the legacy service any user name could be an account id.
const SECRETS_SERVICE: &str = "org.fuchss.hermod.secrets";
const SECRETS_USER: &str = "passwords";

/// Service name of the legacy per-account entries (Hermod 0.1); the user name is the account id.
const LEGACY_SERVICE: &str = "org.fuchss.hermod";

/// Passwords by account id, as stored in the secrets entry.
type Passwords = BTreeMap<String, String>;

/// Whose passwords: those of one accounts file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Profile {
    /// The platform's accounts file, the only one with legacy entries.
    Platform,
    /// Another accounts file (`HERMOD_CONFIG`, `--config`), by the user name of its entry.
    Other(String),
}

impl Profile {
    /// The profile of `config_file`, given the platform's accounts file (if there is one).
    /// All spellings of a path are one profile, see [`resolved_location`].
    fn of(config_file: &Path, platform: Option<&Path>) -> Self {
        let location = resolved_location(config_file);
        if platform.is_some_and(|platform| resolved_location(platform) == location) {
            return Self::Platform;
        }
        // A path that is not Unicode is named by its bytes, so two of them stay apart. The
        // Windows Credential Manager refuses user names over 513 bytes; the user is then asked
        // for the password in every session, as without a keyring.
        let path = location.to_str().map_or_else(
            || format!("{:?}", location.as_os_str().as_encoded_bytes()),
            str::to_owned,
        );
        Self::Other(format!("{SECRETS_USER}:{path}"))
    }

    /// User name of the profile's secrets entry.
    fn user(&self) -> &str {
        match self {
            Self::Platform => SECRETS_USER,
            Self::Other(user) => user,
        }
    }
}

/// Where passwords are kept: a credential store, and whose entry in it.
#[derive(Clone)]
struct Keyring {
    /// Holding the store keeps its address from being reused, so a swapped default store
    /// (tests install mock stores) is never mistaken for this one.
    store: Arc<CredentialStore>,
    profile: Profile,
}

impl Keyring {
    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.store, &other.store) && self.profile == other.profile
    }
}

/// The secrets entry as last read from or written to `keyring`.
struct CachedSecrets {
    keyring: Keyring,
    passwords: Passwords,
}

/// The process's cache of the secrets entry of the default store.
static CACHE: Mutex<Option<CachedSecrets>> = Mutex::new(None);

/// The process's profile, chosen in [`use_platform_keyring`].
static PROFILE: Mutex<Profile> = Mutex::new(Profile::Platform);

/// Makes the platform's native credential store the default store of keyring-core, and keeps
/// the passwords of the accounts file `config_file` (None: the platform's) there from now on.
pub fn use_platform_keyring(config_file: Option<&Path>) -> Result<(), Error> {
    let profile = config_file.map_or(Profile::Platform, |config_file| {
        let platform = Paths::platform().ok().map(|paths| paths.config_file);
        Profile::of(config_file, platform.as_deref())
    });
    // Before the store: no password is ever looked up in another profile's entry.
    *lock(&PROFILE) = profile;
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
    save_in(&CACHE, &default_keyring()?, account, password)
}

/// The stored password, or None if the keyring has none for the account.
pub fn load_password(account: &AccountId) -> Result<Option<String>, Error> {
    load_in(&CACHE, &default_keyring()?, account)
}

/// Deletes the account's password (also a legacy entry); nothing stored is fine.
pub fn delete_password(account: &AccountId) -> Result<(), Error> {
    delete_in(&CACHE, &default_keyring()?, account)
}

fn default_keyring() -> Result<Keyring, Error> {
    let store = keyring_core::get_default_store().ok_or(keyring_core::Error::NoDefaultStore)?;
    Ok(Keyring {
        store,
        profile: lock(&PROFILE).clone(),
    })
}

fn save_in(
    cache: &Mutex<Option<CachedSecrets>>,
    keyring: &Keyring,
    account: &AccountId,
    password: &str,
) -> Result<(), Error> {
    change_passwords(cache, keyring.clone(), |passwords| {
        passwords.insert(account.to_string(), password.to_owned());
        true
    })?;
    // The map wins from now on, so a legacy entry left behind does no harm.
    let _ = delete_legacy(keyring, account);
    Ok(())
}

/// A hit in the cache is answered from it. A miss reads the entry again (another process, such
/// as the CLI, may have added the password), then falls back to the account's legacy entry and
/// moves its password into the map. A damaged entry is an error.
fn load_in(
    cache: &Mutex<Option<CachedSecrets>>,
    keyring: &Keyring,
    account: &AccountId,
) -> Result<Option<String>, Error> {
    let mut cached = lock(cache);
    if let Some(password) = cached_passwords(cached.as_ref(), keyring)
        .and_then(|passwords| passwords.get(account.as_str()))
    {
        return Ok(Some(password.clone()));
    }
    let mut passwords = read_passwords(keyring)?;
    let found = passwords.get(account.as_str()).cloned();
    *cached = Some(CachedSecrets {
        keyring: keyring.clone(),
        passwords: passwords.clone(),
    });
    if found.is_some() {
        return Ok(found);
    }
    let Some(legacy) = legacy_entry(keyring, account)? else {
        return Ok(None);
    };
    let password = match legacy.get_password() {
        Ok(password) => password,
        Err(keyring_core::Error::NoEntry) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    passwords.insert(account.to_string(), password.clone());
    // If the map cannot be written, the legacy entry stays and is read again next time.
    if write_passwords(keyring, &passwords).is_ok() {
        *cached = Some(CachedSecrets {
            keyring: keyring.clone(),
            passwords,
        });
        let _ = delete_legacy(keyring, account);
    }
    Ok(Some(password))
}

fn delete_in(
    cache: &Mutex<Option<CachedSecrets>>,
    keyring: &Keyring,
    account: &AccountId,
) -> Result<(), Error> {
    change_passwords(cache, keyring.clone(), |passwords| {
        passwords.remove(account.as_str()).is_some()
    })?;
    delete_legacy(keyring, account)
}

/// Applies `change` (true if it changed anything) to the entry as stored right now, not to the
/// cache: another process may have changed the entry since it was read. The lock is held
/// throughout, so concurrent changes in this process never lose one another. A damaged entry
/// is started afresh, as its passwords are lost anyway and it must not block new ones.
fn change_passwords(
    cache: &Mutex<Option<CachedSecrets>>,
    keyring: Keyring,
    change: impl FnOnce(&mut Passwords) -> bool,
) -> Result<(), Error> {
    let mut cached = lock(cache);
    let mut passwords = match read_passwords(&keyring) {
        Err(Error::Keyring(keyring_core::Error::BadDataFormat(..))) => Passwords::new(),
        read => read?,
    };
    if change(&mut passwords) {
        write_passwords(&keyring, &passwords)?;
    }
    *cached = Some(CachedSecrets { keyring, passwords });
    Ok(())
}

/// The cached passwords, if `cache` holds those of `keyring`.
fn cached_passwords<'cache>(
    cache: Option<&'cache CachedSecrets>,
    keyring: &Keyring,
) -> Option<&'cache Passwords> {
    cache
        .filter(|secrets| secrets.keyring.is(keyring))
        .map(|secrets| &secrets.passwords)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The passwords of the secrets entry; none if there is no entry yet.
fn read_passwords(keyring: &Keyring) -> Result<Passwords, Error> {
    match secrets_entry(keyring)?.get_password() {
        Ok(text) => serde_json::from_str(&text).map_err(|error| {
            keyring_core::Error::BadDataFormat(text.into_bytes(), Box::new(error)).into()
        }),
        Err(keyring_core::Error::NoEntry) => Ok(Passwords::new()),
        Err(error) => Err(error.into()),
    }
}

fn write_passwords(keyring: &Keyring, passwords: &Passwords) -> Result<(), Error> {
    let text = serde_json::to_string(passwords)
        .map_err(|error| keyring_core::Error::Invalid("passwords".into(), error.to_string()))?;
    Ok(secrets_entry(keyring)?.set_password(&text)?)
}

fn delete_legacy(keyring: &Keyring, account: &AccountId) -> Result<(), Error> {
    let Some(legacy) = legacy_entry(keyring, account)? else {
        return Ok(());
    };
    match legacy.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn secrets_entry(keyring: &Keyring) -> Result<Entry, Error> {
    Ok(Entry::new_in_store(
        &keyring.store,
        SECRETS_SERVICE,
        keyring.profile.user(),
    )?)
}

/// The account's legacy entry; None for another accounts file than the platform's, whose
/// accounts must not touch it.
fn legacy_entry(keyring: &Keyring, account: &AccountId) -> Result<Option<Entry>, Error> {
    match keyring.profile {
        Profile::Platform => Ok(Some(Entry::new_in_store(
            &keyring.store,
            LEGACY_SERVICE,
            account.as_str(),
        )?)),
        Profile::Other(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new store, as the platform's accounts file uses it.
    fn mock_store() -> Keyring {
        Keyring {
            store: keyring_core::mock::Store::new().unwrap(),
            profile: Profile::Platform,
        }
    }

    /// The same store, as the accounts file `config_file` uses it.
    fn other_profile(keyring: &Keyring, config_file: &Path) -> Keyring {
        Keyring {
            store: keyring.store.clone(),
            profile: Profile::of(config_file, None),
        }
    }

    fn save_legacy(keyring: &Keyring, id: &str, password: &str) {
        let entry = legacy_entry(keyring, &account(id)).unwrap().unwrap();
        entry.set_password(password).unwrap();
    }

    fn empty_cache() -> Mutex<Option<CachedSecrets>> {
        Mutex::new(None)
    }

    fn account(id: &str) -> AccountId {
        AccountId::new(id).unwrap()
    }

    fn legacy_password(store: &Keyring, id: &str) -> Option<String> {
        let entry = legacy_entry(store, &account(id)).unwrap().unwrap();
        match entry.get_password() {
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
        save_in(&cache, &store, &account("work"), "secret").unwrap();
        save_in(&cache, &store, &account("work"), "newer").unwrap();
        assert_eq!(
            load_in(&cache, &store, &account("work"))
                .unwrap()
                .as_deref(),
            Some("newer")
        );
        // Read anew from the keyring, as in the next run.
        assert_eq!(
            load_in(&empty_cache(), &store, &account("work"))
                .unwrap()
                .as_deref(),
            Some("newer")
        );
        assert_eq!(legacy_password(&store, "work"), None);

        delete_in(&cache, &store, &account("work")).unwrap();
        assert_eq!(load_in(&cache, &store, &account("work")).unwrap(), None);
        assert_eq!(
            load_in(&empty_cache(), &store, &account("work")).unwrap(),
            None
        );
    }

    #[test]
    fn one_entry_holds_the_passwords_of_several_accounts() {
        let store = mock_store();
        let cache = empty_cache();
        save_in(&cache, &store, &account("work"), "one").unwrap();
        save_in(&cache, &store, &account("home"), "two").unwrap();

        let stored = read_passwords(&store).unwrap();
        let expected = Passwords::from([
            ("home".to_owned(), "two".to_owned()),
            ("work".to_owned(), "one".to_owned()),
        ]);
        assert_eq!(stored, expected);

        delete_in(&cache, &store, &account("work")).unwrap();
        let fresh = empty_cache();
        assert_eq!(load_in(&fresh, &store, &account("work")).unwrap(), None);
        assert_eq!(
            load_in(&fresh, &store, &account("home"))
                .unwrap()
                .as_deref(),
            Some("two")
        );
    }

    #[test]
    fn a_legacy_password_moves_into_the_secrets_entry() {
        let store = mock_store();
        save_legacy(&store, "work", "old");

        let cache = empty_cache();
        assert_eq!(
            load_in(&cache, &store, &account("work"))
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
            load_in(&cache, &store, &account("work"))
                .unwrap()
                .as_deref(),
            Some("old")
        );
    }

    #[test]
    fn deleting_a_password_deletes_its_legacy_entry() {
        let store = mock_store();
        save_legacy(&store, "work", "old");

        let cache = empty_cache();
        delete_in(&cache, &store, &account("work")).unwrap();
        assert_eq!(legacy_password(&store, "work"), None);
        assert_eq!(load_in(&cache, &store, &account("work")).unwrap(), None);
    }

    #[test]
    fn saving_a_password_replaces_its_legacy_entry() {
        let store = mock_store();
        save_legacy(&store, "work", "old");

        save_in(&empty_cache(), &store, &account("work"), "new").unwrap();
        assert_eq!(legacy_password(&store, "work"), None);
        assert_eq!(
            load_in(&empty_cache(), &store, &account("work"))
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
                let (cache, store) = (&cache, &store);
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
        save_in(&cache, &first, &account("work"), "secret").unwrap();
        assert_eq!(load_in(&cache, &second, &account("work")).unwrap(), None);
        assert_eq!(
            load_in(&cache, &first, &account("work"))
                .unwrap()
                .as_deref(),
            Some("secret")
        );
    }

    #[test]
    fn a_save_keeps_a_password_another_process_added() {
        let store = mock_store();
        let cache = empty_cache();
        save_in(&cache, &store, &account("work"), "one").unwrap();
        // The CLI writes the entry behind the cache's back.
        let mut theirs = read_passwords(&store).unwrap();
        theirs.insert("cli".to_owned(), "two".to_owned());
        write_passwords(&store, &theirs).unwrap();

        save_in(&cache, &store, &account("home"), "three").unwrap();
        let stored = read_passwords(&store).unwrap();
        assert_eq!(stored.get("cli").map(String::as_str), Some("two"));
        assert_eq!(stored.get("work").map(String::as_str), Some("one"));
        assert_eq!(stored.get("home").map(String::as_str), Some("three"));
    }

    #[test]
    fn a_load_finds_a_password_another_process_added() {
        let store = mock_store();
        let cache = empty_cache();
        save_in(&cache, &store, &account("work"), "one").unwrap();
        assert_eq!(load_in(&cache, &store, &account("cli")).unwrap(), None);
        let mut theirs = read_passwords(&store).unwrap();
        theirs.insert("cli".to_owned(), "two".to_owned());
        write_passwords(&store, &theirs).unwrap();

        assert_eq!(
            load_in(&cache, &store, &account("cli")).unwrap().as_deref(),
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
        assert!(load_in(&cache, &store, &account("work")).is_err());
        delete_in(&cache, &store, &account("work")).unwrap();

        save_in(&cache, &store, &account("work"), "new").unwrap();
        assert_eq!(
            load_in(&empty_cache(), &store, &account("work"))
                .unwrap()
                .as_deref(),
            Some("new")
        );
    }

    #[test]
    fn profiles_do_not_share_the_passwords_of_an_account_id() {
        let directory = tempfile::TempDir::new().unwrap();
        let platform = mock_store();
        let first = other_profile(&platform, &directory.path().join("first.toml"));
        let second = other_profile(&platform, &directory.path().join("second.toml"));
        let work = account("work");
        // One cache for all of them: it must not mix them either.
        let cache = empty_cache();
        save_in(&cache, &platform, &work, "real").unwrap();
        assert_eq!(load_in(&cache, &first, &work).unwrap(), None);
        save_in(&cache, &first, &work, "one").unwrap();
        assert_eq!(load_in(&cache, &second, &work).unwrap(), None);
        save_in(&cache, &second, &work, "two").unwrap();

        delete_in(&cache, &first, &work).unwrap();
        for (keyring, expected) in [
            (&platform, Some("real")),
            (&first, None),
            (&second, Some("two")),
        ] {
            for cache in [&cache, &empty_cache()] {
                let loaded = load_in(cache, keyring, &work).unwrap();
                assert_eq!(loaded.as_deref(), expected, "{:?}", keyring.profile);
            }
        }
    }

    #[test]
    fn another_profile_leaves_legacy_entries_alone() {
        let platform = mock_store();
        save_legacy(&platform, "work", "old");
        let other = other_profile(&platform, Path::new("/test/accounts.toml"));
        let cache = empty_cache();
        assert_eq!(load_in(&cache, &other, &account("work")).unwrap(), None);
        save_in(&cache, &other, &account("work"), "test").unwrap();
        delete_in(&cache, &other, &account("work")).unwrap();
        assert_eq!(legacy_password(&platform, "work").as_deref(), Some("old"));

        let migrated = load_in(&cache, &platform, &account("work")).unwrap();
        assert_eq!(migrated.as_deref(), Some("old"));
        assert_eq!(legacy_password(&platform, "work"), None);
    }

    #[test]
    fn the_platform_accounts_file_keeps_its_entry() {
        let keyring = mock_store();
        save_in(&empty_cache(), &keyring, &account("work"), "secret").unwrap();
        let entry =
            Entry::new_in_store(&keyring.store, "org.fuchss.hermod.secrets", "passwords").unwrap();
        assert_eq!(entry.get_password().unwrap(), r#"{"work":"secret"}"#);
    }

    #[test]
    fn a_profile_is_named_after_its_accounts_file() {
        let directory = tempfile::TempDir::new().unwrap();
        let platform = directory.path().join("platform/accounts.toml");
        let of = |path: &Path| Profile::of(path, Some(&platform));

        assert_eq!(of(&platform), Profile::Platform);
        assert_eq!(
            of(&directory.path().join("test/../platform/accounts.toml")),
            Profile::Platform
        );
        let other = directory.path().join("test/accounts.toml");
        let folder = directory.path().canonicalize().unwrap();
        let expected = folder.join("test").join("accounts.toml");
        assert_eq!(
            of(&other),
            Profile::Other(format!("passwords:{}", expected.display()))
        );
    }
}
