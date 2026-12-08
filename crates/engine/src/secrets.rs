//! Account passwords in the OS keyring (keyring-core with the platform's native store).
//!
//! Call [`use_platform_keyring`] once at startup. It picks the macOS Keychain, the Windows
//! Credential Manager or the Secret Service (Linux/BSD, via zbus). Without a store (e.g. Linux
//! without a Secret Service daemon) it fails; there is deliberately no file fallback, callers
//! ask for the password instead and keep it in memory. Tests install
//! `keyring_core::mock::Store` instead.

use crate::error::Error;
use hermod_core::AccountId;
use keyring_core::{CredentialStore, Entry};
use std::sync::Arc;

/// Service name of Hermod's keyring entries; the user name is the account id.
const KEYRING_SERVICE: &str = "org.fuchss.hermod";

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

pub fn save_password(account: &AccountId, password: &str) -> Result<(), Error> {
    Ok(entry(account)?.set_password(password)?)
}

/// The stored password, or None if the keyring has none for the account.
pub fn load_password(account: &AccountId) -> Result<Option<String>, Error> {
    match entry(account)?.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn delete_password(account: &AccountId) -> Result<(), Error> {
    match entry(account)?.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn entry(account: &AccountId) -> Result<Entry, Error> {
    Ok(Entry::new(KEYRING_SERVICE, &account.to_string())?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
