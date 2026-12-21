//! Import and export: mail files into a folder, a folder into an mbox file, an `.eml` folder
//! tree into a POP3 account and a folder into such a tree, a message into an `.eml` file, and
//! the settings; and downloading a message too large to download by itself.
//! Every path comes from the system's file dialog (never from the page); the demo answers the
//! dialogs with files of its own directory instead.
//!
//! An import, export or download runs while its command waits; the page polls its progress
//! with [`transfer_progress`] under an id it chose, and [`cancel_transfer`] stops it.

use crate::error::CommandResult;
use crate::mail::account_id;
use crate::state::AppState;
use hermod_engine::{Config, MailboxId, MessageId, TransferControl};
use hermod_protocol::{
    ExportReport, ImportReport, MessageSource, SettingsImport, SettingsImported, SettingsPreview,
    TransferProgress,
};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use tauri::{AppHandle, State};

/// The imports and exports that run, by the page's id, with their latest progress.
static TRANSFERS: LazyLock<Mutex<HashMap<u64, Running>>> = LazyLock::new(Mutex::default);

/// The settings file read for the last preview, by its token.
static PREVIEWED: LazyLock<Mutex<Option<(u64, Config)>>> = LazyLock::new(Mutex::default);

struct Running {
    control: TransferControl,
    progress: Arc<Mutex<TransferProgress>>,
}

/// Registers transfer `id` (one at a time per id); removed again when the guard drops.
fn start(id: u64) -> CommandResult<(TransferControl, Finished)> {
    let progress = Arc::new(Mutex::new(TransferProgress::default()));
    let latest = Arc::clone(&progress);
    let control = TransferControl::new(move |now| {
        *latest.lock().unwrap_or_else(PoisonError::into_inner) = now;
    });
    let mut transfers = TRANSFERS.lock().unwrap_or_else(PoisonError::into_inner);
    if transfers.contains_key(&id) {
        return Err("This import or export is running already.".into());
    }
    let running = Running {
        control: control.clone(),
        progress,
    };
    transfers.insert(id, running);
    Ok((control, Finished(id)))
}

/// Forgets a transfer when its command ends, however it ends.
struct Finished(u64);

impl Drop for Finished {
    fn drop(&mut self) {
        TRANSFERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Asks for mail files (mbox or `.eml`) and imports them into `mailbox`; None if none were
/// chosen. Duplicates and failures per message are in the report.
#[tauri::command]
pub(crate) async fn import_mail(
    app: AppHandle,
    state: State<'_, AppState>,
    mailbox: i64,
    transfer: u64,
) -> CommandResult<Option<ImportReport>> {
    let Some(files) = dialogs::pick_mail_files(&app).await? else {
        return Ok(None);
    };
    let (control, _finished) = start(transfer)?;
    let imported = state
        .engine
        .import_files(MailboxId(mailbox), files, control)
        .await?;
    Ok(Some(imported))
}

/// Asks where to save `mailbox` as an mbox file (`name` proposed) and writes it; None if no
/// file was chosen.
#[tauri::command]
pub(crate) async fn export_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    mailbox: i64,
    name: String,
    transfer: u64,
) -> CommandResult<Option<ExportReport>> {
    let proposed = crate::attachments::safe_file_name(Some(&format!("{name}.mbox")), "");
    let Some(path) = dialogs::save_file(&app, &proposed, ("Mbox files", "mbox")).await? else {
        return Ok(None);
    };
    let (control, _finished) = start(transfer)?;
    let exported = state
        .engine
        .export_mailbox(MailboxId(mailbox), path, control)
        .await?;
    Ok(Some(exported))
}

/// Asks for a directory and imports it as an `.eml` folder tree into the POP3 account
/// `account`: the directory becomes a folder inside `parent` (None: at the top; a whole
/// mailbox there merges into the account's Inbox and other folders). None if no directory was
/// chosen.
#[tauri::command]
pub(crate) async fn import_eml_tree(
    app: AppHandle,
    state: State<'_, AppState>,
    account: String,
    parent: Option<i64>,
    transfer: u64,
) -> CommandResult<Option<ImportReport>> {
    let account = account_id(&account)?;
    let Some(root) = dialogs::pick_folder(&app, "Import an .eml folder tree").await? else {
        return Ok(None);
    };
    let (control, _finished) = start(transfer)?;
    let imported = state
        .engine
        .import_eml_tree(&account, parent.map(MailboxId), root, control)
        .await?;
    Ok(Some(imported))
}

/// Asks for a directory and writes `mailbox` with the folders inside it there as an `.eml`
/// folder tree; None if no directory was chosen.
#[tauri::command]
pub(crate) async fn export_eml_tree(
    app: AppHandle,
    state: State<'_, AppState>,
    mailbox: i64,
    transfer: u64,
) -> CommandResult<Option<ExportReport>> {
    let title = "Export as an .eml folder tree: choose where it goes";
    let Some(directory) = dialogs::pick_folder(&app, title).await? else {
        return Ok(None);
    };
    let (control, _finished) = start(transfer)?;
    let exported = state
        .engine
        .export_eml_tree(MailboxId(mailbox), directory, control)
        .await?;
    Ok(Some(exported))
}

/// How far the import or export `transfer` is; None if it is not running.
#[tauri::command]
pub(crate) fn transfer_progress(transfer: u64) -> Option<TransferProgress> {
    TRANSFERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&transfer)
        .map(|running| {
            *running
                .progress
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        })
}

/// Stops the import or export `transfer` after the message it is at.
#[tauri::command]
pub(crate) fn cancel_transfer(transfer: u64) {
    if let Some(running) = TRANSFERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&transfer)
    {
        running.control.cancel();
    }
}

/// Asks where to save the message as an `.eml` file (named after `subject`) and writes it as
/// stored (encrypted mail stays encrypted); false if no file was chosen.
#[tauri::command]
pub(crate) async fn save_message_eml(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    subject: String,
) -> CommandResult<bool> {
    let stem = if subject.trim().is_empty() {
        "message"
    } else {
        subject.trim()
    };
    let proposed = crate::attachments::safe_file_name(Some(&format!("{stem}.eml")), "");
    let Some(path) = dialogs::save_file(&app, &proposed, ("Mail messages", "eml")).await? else {
        return Ok(false);
    };
    state.engine.save_message(MessageId(id), path).await?;
    Ok(true)
}

/// The most of a message the source view gets, so one view cannot freeze the webview.
const SOURCE_LIMIT: usize = 2 * 1024 * 1024;

/// The stored message as text for the source view (bytes decoded lossy as UTF-8, cut at
/// [`SOURCE_LIMIT`]).
#[tauri::command]
pub(crate) async fn message_source(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<MessageSource> {
    let (raw, partial) = state.engine.message_source(MessageId(id)).await?;
    let cut = raw.len() > SOURCE_LIMIT;
    // Cutting the bytes may split a character; the lossy decoding makes it a replacement.
    let mut text = String::from_utf8_lossy(&raw[..raw.len().min(SOURCE_LIMIT)]).into_owned();
    if cut && text.ends_with('\u{FFFD}') {
        text.pop();
    }
    Ok(MessageSource { text, cut, partial })
}

/// Downloads message `id`, one too large to download by itself, from its server, streamed to
/// disk (progress in bytes under `transfer`); afterwards it is stored whole like any message.
/// A failed or cancelled download leaves it as it was.
#[tauri::command]
pub(crate) async fn download_message(
    state: State<'_, AppState>,
    id: i64,
    transfer: u64,
) -> CommandResult<()> {
    let (control, _finished) = start(transfer)?;
    Ok(state
        .engine
        .download_message(MessageId(id), control)
        .await?)
}

/// Asks where to save the settings (without passwords) and writes them; false if no file was
/// chosen.
#[tauri::command]
pub(crate) async fn export_settings(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<bool> {
    let proposed = "hermod-settings.toml";
    let Some(path) = dialogs::save_file(&app, proposed, ("Settings", "toml")).await? else {
        return Ok(false);
    };
    state.engine.export_settings(path).await?;
    Ok(true)
}

/// Asks for a settings file and says what importing it would do; None if none was chosen.
#[tauri::command]
pub(crate) async fn preview_settings_import(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<Option<SettingsPreview>> {
    let Some(path) = dialogs::pick_settings_file(&app).await? else {
        return Ok(None);
    };
    let contents = read_settings_file(path).await?;
    let (config, mut preview) = state.engine.preview_settings(&contents)?;
    preview.token = next_token();
    *PREVIEWED.lock().unwrap_or_else(PoisonError::into_inner) = Some((preview.token, config));
    Ok(Some(preview))
}

/// Imports what the user chose from the previewed file; new accounts start syncing and ask
/// for their passwords.
#[tauri::command]
pub(crate) async fn apply_settings_import(
    app: AppHandle,
    state: State<'_, AppState>,
    choice: SettingsImport,
) -> CommandResult<SettingsImported> {
    let config = match PREVIEWED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        Some((token, config)) if token == choice.token => config,
        _ => return Err("Choose the settings file again.".into()),
    };
    let _editing = crate::mail::ACCOUNT_EDIT.lock().await;
    let imported = state.engine.import_settings(config, &choice).await?;
    // An updated DAV account settled its waiting redirect, as an edit does.
    for account in &imported.updated {
        crate::dav::forget_declined(Some(account));
    }
    for account in imported.created.iter().chain(&imported.updated) {
        if account_id(account).is_ok() {
            crate::commands::watch_later(app.clone(), account.clone());
        }
    }
    Ok(imported)
}

async fn read_settings_file(path: PathBuf) -> CommandResult<String> {
    let read = tauri::async_runtime::spawn_blocking(move || {
        let cannot_read =
            |error: std::io::Error| format!("{} could not be read: {error}", path.display());
        // Read up to the limit, whatever size the file had a moment before.
        let mut bytes = Vec::new();
        std::fs::File::open(&path)
            .and_then(|file| {
                file.take(hermod_engine::MAX_SETTINGS_BYTES + 1)
                    .read_to_end(&mut bytes)
            })
            .map_err(cannot_read)?;
        if bytes.len() as u64 > hermod_engine::MAX_SETTINGS_BYTES {
            return Err(format!(
                "{} is too large for a settings file",
                path.display()
            ));
        }
        String::from_utf8(bytes).map_err(|_| format!("{} is not a text file", path.display()))
    });
    Ok(read.await??)
}

fn next_token() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The system's file dialogs.
#[cfg(not(feature = "demo"))]
mod dialogs {
    use crate::error::CommandResult;
    use std::path::PathBuf;
    use tauri::{AppHandle, Manager};
    use tauri_plugin_dialog::FilePath;

    /// Mbox files often have no extension (Thunderbird's), so no filter.
    pub(super) async fn pick_mail_files(app: &AppHandle) -> CommandResult<Option<Vec<PathBuf>>> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        crate::window::file_dialog(app)
            .set_title("Import mail (mbox or .eml files)")
            .pick_files(move |paths| {
                let _ = answer.send(paths);
            });
        answered
            .await
            .ok()
            .flatten()
            .map(|paths| paths.into_iter().map(local_path).collect())
            .transpose()
    }

    pub(super) async fn pick_folder(
        app: &AppHandle,
        title: &str,
    ) -> CommandResult<Option<PathBuf>> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        crate::window::file_dialog(app)
            .set_title(title)
            .pick_folder(move |path| {
                let _ = answer.send(path);
            });
        answered.await.ok().flatten().map(local_path).transpose()
    }

    pub(super) async fn pick_settings_file(app: &AppHandle) -> CommandResult<Option<PathBuf>> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        crate::window::file_dialog(app)
            .set_title("Import settings")
            .add_filter("Hermod settings", &["toml"])
            .pick_file(move |path| {
                let _ = answer.send(path);
            });
        answered.await.ok().flatten().map(local_path).transpose()
    }

    pub(super) async fn save_file(
        app: &AppHandle,
        name: &str,
        (kind, extension): (&str, &str),
    ) -> CommandResult<Option<PathBuf>> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        let mut dialog = crate::window::file_dialog(app)
            .set_file_name(name)
            .add_filter(kind, &[extension]);
        if let Ok(documents) = app.path().document_dir() {
            dialog = dialog.set_directory(documents);
        }
        dialog.save_file(move |path| {
            let _ = answer.send(path);
        });
        answered.await.ok().flatten().map(local_path).transpose()
    }

    fn local_path(path: FilePath) -> CommandResult<PathBuf> {
        Ok(path
            .into_path()
            .map_err(|error| format!("Hermod can only use a file on this computer: {error}"))?)
    }
}

/// The demo's stand-ins for the file dialogs: files in its own directory, so tests and
/// screenshots never show a native dialog.
#[cfg(feature = "demo")]
mod dialogs {
    use crate::error::CommandResult;
    use std::future::{Ready, ready};
    use std::path::PathBuf;
    use tauri::AppHandle;

    pub(super) fn pick_mail_files(_: &AppHandle) -> Ready<CommandResult<Option<Vec<PathBuf>>>> {
        ready(write("old-mail.mbox", crate::demo::IMPORT_MBOX).map(|path| Some(vec![path])))
    }

    /// An import gets the demo's small `.eml` tree (written afresh); an export goes into the
    /// demo's directory.
    pub(super) fn pick_folder(_: &AppHandle, title: &str) -> Ready<CommandResult<Option<PathBuf>>> {
        if title.starts_with("Export") {
            return ready(folder().map(Some));
        }
        ready(folder().and_then(|folder| {
            let root = folder.join(crate::demo::IMPORT_TREE_NAME);
            crate::demo::write_import_tree(&root)?;
            Ok(Some(root))
        }))
    }

    pub(super) fn pick_settings_file(_: &AppHandle) -> Ready<CommandResult<Option<PathBuf>>> {
        ready(write("settings-to-import.toml", crate::demo::IMPORT_SETTINGS).map(Some))
    }

    pub(super) fn save_file(
        _: &AppHandle,
        name: &str,
        _: (&str, &str),
    ) -> Ready<CommandResult<Option<PathBuf>>> {
        ready(folder().map(|folder| Some(folder.join(name))))
    }

    fn write(name: &str, contents: &str) -> CommandResult<PathBuf> {
        let path = folder()?.join(name);
        std::fs::write(&path, contents)?;
        Ok(path)
    }

    /// `files` in the demo's directory.
    fn folder() -> CommandResult<PathBuf> {
        let folder = std::env::temp_dir().join("hermod-demo").join("files");
        std::fs::create_dir_all(&folder)?;
        Ok(folder)
    }
}
