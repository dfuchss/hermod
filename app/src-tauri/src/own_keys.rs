//! The own key setup's commands: the account's usable `OpenPGP` keys, making one (gpg-agent asks
//! for its passphrase through the user's pinentry; Hermod never sees it), importing one from a
//! file, choosing it, the backup export, the expiry warnings and the S/MIME certificate import.
//!
//! Files are picked in native dialogs here, in the backend, so the UI never names a path. A
//! backup is written readable by the user only (mode 0600).

use crate::mail::{CommandResult, account_id};
use crate::state::{AppConnector, AppState};
use hermod_engine::{AccountId, Engine};
use hermod_protocol::{
    ImportedCertificate, KeyExpiryWarning, NewOwnKey, OwnKey, OwnKeyChoice, OwnKeys,
};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::{DialogExt, FilePath};

/// The largest key or PKCS#12 file Hermod reads; real ones have a few kilobytes.
const MAX_KEY_FILE_BYTES: u64 = 1024 * 1024;

fn text<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

/// The account's addresses and the usable secret keys for them.
#[tauri::command]
pub(crate) async fn own_keys(
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<OwnKeys> {
    state
        .engine
        .own_keys(&account_id(&account)?)
        .await
        .map_err(text)
}

/// Makes a new key for one of the account's addresses (not chosen yet).
#[tauri::command]
pub(crate) async fn create_own_key(
    state: State<'_, AppState>,
    account: String,
    key: NewOwnKey,
) -> CommandResult<OwnKey> {
    make_key(&state.engine, &account_id(&account)?, key).await
}

#[cfg(not(feature = "demo"))]
async fn make_key(
    engine: &Engine<AppConnector>,
    account: &AccountId,
    key: NewOwnKey,
) -> CommandResult<OwnKey> {
    engine.create_own_key(account, key).await.map_err(text)
}

/// The demo has no pinentry to ask: its keys are made with the demo passphrase.
#[cfg(feature = "demo")]
async fn make_key(
    engine: &Engine<AppConnector>,
    account: &AccountId,
    key: NewOwnKey,
) -> CommandResult<OwnKey> {
    crate::demo_pgp::create_own_key(engine, account, key).await
}

/// Makes a key the account's own, with how new `OpenPGP` mail starts.
#[tauri::command]
pub(crate) async fn use_own_key(
    state: State<'_, AppState>,
    account: String,
    choice: OwnKeyChoice,
) -> CommandResult<()> {
    let _editing = crate::mail::ACCOUNT_EDIT.lock().await;
    state
        .engine
        .use_own_key(&account_id(&account)?, choice)
        .await
        .map_err(text)
}

/// Asks for a key file and imports the account's own key from it; `None` if no file was
/// chosen.
#[tauri::command]
pub(crate) async fn import_own_key(
    app: AppHandle,
    state: State<'_, AppState>,
    account: String,
) -> CommandResult<Option<Vec<OwnKey>>> {
    let id = account_id(&account)?;
    let filter = ("OpenPGP keys", &["asc", "gpg", "pgp", "key"][..]);
    let Some(path) = pick_file(&app, "Import your OpenPGP key", filter).await? else {
        return Ok(None);
    };
    let data = read_key_file(&path)?;
    state
        .engine
        .import_own_key(&id, &data)
        .await
        .map(Some)
        .map_err(text)
}

/// Asks where to save a backup of the account's key `fingerprint` and writes it there (mode
/// 0600): the public key, or with `secret` the secret key (gpg-agent asks for its
/// passphrase). False if no file was chosen.
#[tauri::command]
pub(crate) async fn export_own_key(
    app: AppHandle,
    state: State<'_, AppState>,
    account: String,
    fingerprint: String,
    secret: bool,
) -> CommandResult<bool> {
    let id = account_id(&account)?;
    // The key must be the account's before anything is asked.
    state
        .engine
        .own_key_of(&id, &fingerprint)
        .await
        .map_err(text)?;
    let name = backup_file_name(&fingerprint, secret);
    let Some(path) = save_file(&app, &name).await? else {
        return Ok(false);
    };
    let exported = state
        .engine
        .export_own_key(&id, &fingerprint, secret)
        .await
        .map_err(text)?;
    tauri::async_runtime::spawn_blocking(move || write_private_file(&path, &exported))
        .await
        .map_err(text)??;
    Ok(true)
}

/// The own keys that expire within 30 days, for a one-time notice.
#[tauri::command]
pub(crate) async fn own_key_warnings(
    state: State<'_, AppState>,
) -> CommandResult<Vec<KeyExpiryWarning>> {
    state.engine.own_key_warnings().await.map_err(text)
}

/// Asks for a PKCS#12 file and imports its certificate and secret key into gpgsm (gpg-agent
/// asks for the file's passphrase); `None` if no file was chosen.
#[tauri::command]
pub(crate) async fn import_smime_certificate(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<Option<ImportedCertificate>> {
    let filter = ("PKCS#12 files", &["p12", "pfx"][..]);
    let Some(path) = pick_file(&app, "Import your S/MIME certificate", filter).await? else {
        return Ok(None);
    };
    let data = read_key_file(&path)?;
    state
        .engine
        .import_smime_certificate(&data)
        .await
        .map(Some)
        .map_err(text)
}

async fn pick_file(
    app: &AppHandle,
    title: &str,
    (kind, extensions): (&str, &[&str]),
) -> CommandResult<Option<PathBuf>> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title(title)
        .add_filter(kind, extensions)
        .pick_file(move |path| {
            let _ = answer.send(path);
        });
    answered.await.ok().flatten().map(local_path).transpose()
}

async fn save_file(app: &AppHandle, name: &str) -> CommandResult<Option<PathBuf>> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_file_name(name)
        .add_filter("OpenPGP keys", &["asc"])
        .save_file(move |path| {
            let _ = answer.send(path);
        });
    answered.await.ok().flatten().map(local_path).transpose()
}

fn local_path(path: FilePath) -> CommandResult<PathBuf> {
    path.into_path()
        .map_err(|error| format!("Hermod can only use a file on this computer: {error}"))
}

/// The proposed name of a backup: `openpgp-ABCD1234-public.asc` or `...-secret.asc`.
fn backup_file_name(fingerprint: &str, secret: bool) -> String {
    let short: String = fingerprint
        .chars()
        .filter(char::is_ascii_hexdigit)
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let part = if secret { "secret" } else { "public" };
    format!("openpgp-{short}-{part}.asc")
}

/// Reads a key file, refusing anything larger than [`MAX_KEY_FILE_BYTES`].
fn read_key_file(path: &Path) -> CommandResult<Vec<u8>> {
    let cannot_read =
        |error: std::io::Error| format!("{} could not be read: {error}", path.display());
    let size = std::fs::metadata(path).map_err(cannot_read)?.len();
    if size > MAX_KEY_FILE_BYTES {
        return Err(format!(
            "{} is too large for a key file ({size} bytes)",
            path.display()
        ));
    }
    std::fs::read(path).map_err(cannot_read)
}

/// Writes `data` to `path`, readable and writable by the user only (mode 0600): into a new
/// temporary file next to it (created 0600, so no one can open it in between), then renamed
/// over `path`. A file there is replaced, never written into: no reader that opened it earlier
/// sees the key, and a symbolic link is replaced rather than followed.
fn write_private_file(path: &Path, data: &[u8]) -> CommandResult<()> {
    let cannot_write =
        |error: std::io::Error| format!("{} could not be written: {error}", path.display());
    let directory = match path.parent() {
        Some(directory) if !directory.as_os_str().is_empty() => directory,
        _ => Path::new("."),
    };
    let mut file = tempfile::Builder::new()
        .prefix(".hermod-key-")
        .tempfile_in(directory)
        .map_err(cannot_write)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(cannot_write)?;
    }
    std::io::Write::write_all(&mut file, data)
        .and_then(|()| file.as_file().sync_all())
        .map_err(cannot_write)?;
    file.persist(path)
        .map_err(|error| cannot_write(error.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backups_are_named_after_the_key() {
        assert_eq!(
            backup_file_name("5116578A7D44604D375E84915AA36DA296B7E534", true),
            "openpgp-96B7E534-secret.asc"
        );
        assert_eq!(
            backup_file_name("5116 578A 96B7 E534", false),
            "openpgp-96B7E534-public.asc"
        );
    }

    #[cfg(unix)]
    #[test]
    fn backups_are_readable_by_the_user_only_even_when_replacing_a_file() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("key.asc");
        std::fs::write(&path, "an older, longer file").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private_file(&path, b"key").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"key");
        let fresh = directory.path().join("fresh.asc");
        write_private_file(&fresh, b"key").unwrap();
        let mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_backup_replaces_a_symbolic_link_instead_of_following_it() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere.txt");
        std::fs::write(&elsewhere, "untouched").unwrap();
        let path = directory.path().join("key.asc");
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        write_private_file(&path, b"key").unwrap();
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"untouched");
        assert!(!std::fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(std::fs::read(&path).unwrap(), b"key");
        let names: Vec<_> = std::fs::read_dir(directory.path()).unwrap().collect();
        assert_eq!(names.len(), 2, "no temporary file is left");
    }

    #[cfg(unix)]
    #[test]
    fn a_reader_of_the_replaced_file_does_not_see_the_key() {
        use std::io::Read;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("key.asc");
        std::fs::write(&path, "old").unwrap();
        let mut early = std::fs::File::open(&path).unwrap();
        write_private_file(&path, b"secret key").unwrap();
        let mut seen = String::new();
        early.read_to_string(&mut seen).unwrap();
        assert_eq!(seen, "old");
    }

    #[test]
    fn key_files_have_a_size_limit() {
        let directory = tempfile::tempdir().unwrap();
        let small = directory.path().join("small.asc");
        std::fs::write(&small, "key").unwrap();
        assert_eq!(read_key_file(&small).unwrap(), b"key");
        let large = directory.path().join("large.asc");
        let file = std::fs::File::create(&large).unwrap();
        file.set_len(MAX_KEY_FILE_BYTES + 1).unwrap();
        assert!(read_key_file(&large).unwrap_err().contains("too large"));
        assert!(read_key_file(&directory.path().join("missing")).is_err());
    }
}
