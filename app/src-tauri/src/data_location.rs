//! Where the mail data lives (Settings > Storage): showing the folder, moving the data to
//! another one, and removing the copy a move left behind.
//!
//! A move stops the accounts, then a thread of its own holds the store (no change reaches the
//! data meanwhile) and copies, checks and switches it (`hermod_engine::move_data_dir`). On
//! success that thread keeps holding the store and restarts the app, which opens the new folder:
//! a restart opens every part of the app afresh on the new place, where switching in the running
//! process would have to replace the engine under every command. On failure the store is let go
//! and the accounts start again on the folder they had. The demo answers the folder dialog with
//! a folder of its own directory and does not restart.

use crate::mail::CommandResult;
use crate::state::AppState;
use hermod_engine::{MoveRequest, StorageLocation};
use hermod_protocol::{
    DataDirMoveMode, DataDirMoveProgress, DataDirMoved, DataDirTarget, DataLocation,
};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;
use tauri::{AppHandle, Manager, State};

/// The folder last chosen to move to, by its token: the page never names a path.
static CHOSEN: LazyLock<Mutex<Option<(u64, PathBuf)>>> = LazyLock::new(Mutex::default);

/// Set while a move runs (see [`Moving`]).
static MOVING: AtomicBool = AtomicBool::new(false);

/// One move at a time: held by the move under way. When it goes (on every return, and when
/// the command is dropped while it waits) compose windows open again, unless the move is
/// done and the app restarts on the new folder.
struct Moving<R: tauri::Runtime> {
    app: AppHandle<R>,
    done: bool,
}

impl<R: tauri::Runtime> Moving<R> {
    /// None while another move runs.
    fn start(app: &AppHandle<R>) -> Option<Self> {
        MOVING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self {
                app: app.clone(),
                done: false,
            })
    }
}

impl<R: tauri::Runtime> Drop for Moving<R> {
    fn drop(&mut self) {
        if !self.done {
            crate::compose::block(&self.app, false);
        }
        MOVING.store(false, Ordering::SeqCst);
    }
}

/// How far the running move has got.
static PROGRESS: LazyLock<Mutex<DataDirMoveProgress>> = LazyLock::new(Mutex::default);

/// How long the page may show that the move is done before the app restarts.
const RESTART_PAUSE: Duration = Duration::from_millis(1500);

#[cfg(target_os = "macos")]
const REVEAL_LABEL: &str = "Show in Finder";
#[cfg(target_os = "windows")]
const REVEAL_LABEL: &str = "Show in Explorer";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const REVEAL_LABEL: &str = "Show in file manager";

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// The reason of a refusal as a sentence, without the path it names: the page shows the
/// folder already, and words with a path read as an internal error there.
fn reason(error: hermod_engine::Error) -> String {
    let text = match error {
        hermod_engine::Error::Config { reason, .. } => reason,
        other => other.to_string(),
    };
    let mut chars = text.chars();
    let mut sentence: String = chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    });
    if !sentence.ends_with('.') {
        sentence.push('.');
    }
    sentence
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

/// `HERMOD_DATA_DIR` names the data folder; it wins over one chosen here. The demo ignores
/// it (it uses its own folder).
fn overridden() -> bool {
    cfg!(not(feature = "demo"))
        && std::env::var_os("HERMOD_DATA_DIR").is_some_and(|value| !value.is_empty())
}

/// The folder the location file names for the next start, if that is not the one in use.
fn next_folder(state: &AppState) -> CommandResult<Option<PathBuf>> {
    if overridden() {
        return Ok(None);
    }
    let location = StorageLocation::load(&state.paths.config_file).map_err(text)?;
    let next = location
        .data_dir
        .unwrap_or_else(|| state.default_data_dir.clone());
    Ok((next != state.paths.data_dir).then_some(next))
}

/// Where the mail data is, where it goes at the next start, and the old copy.
#[tauri::command]
pub(crate) async fn data_location(state: State<'_, AppState>) -> CommandResult<DataLocation> {
    let location = StorageLocation::load(&state.paths.config_file).map_err(text)?;
    Ok(DataLocation {
        path: shown(&state.paths.data_dir),
        default_path: shown(&state.default_data_dir),
        overridden: overridden(),
        next: next_folder(&state)?.as_deref().map(shown),
        previous: location.previous.as_deref().map(shown),
        reveal_label: REVEAL_LABEL.to_owned(),
    })
}

/// Asks for a folder to move the mail data to (or takes the platform's, `default`) and
/// checks it; None if none was chosen. A folder that is refused is an error with the reason.
#[tauri::command]
pub(crate) async fn choose_data_dir(
    app: AppHandle,
    state: State<'_, AppState>,
    default: bool,
) -> CommandResult<Option<DataDirTarget>> {
    if overridden() {
        return Err(
            "HERMOD_DATA_DIR names the mail data folder, and it wins over one chosen here; \
             unset it to move the data in Hermod."
                .to_owned(),
        );
    }
    if next_folder(&state)?.is_some() {
        return Err("Hermod uses another folder from its next start; restart it first.".to_owned());
    }
    let target = if default {
        state.default_data_dir.clone()
    } else {
        match dialogs::pick_folder(&app).await? {
            Some(folder) => folder,
            None => return Ok(None),
        }
    };
    let current = state.paths.data_dir.clone();
    let checked = tauri::async_runtime::spawn_blocking(move || {
        hermod_engine::inspect_target(&current, &target)
    })
    .await
    .map_err(text)?
    .map_err(reason)?;
    let token = next_token();
    *CHOSEN.lock().unwrap_or_else(PoisonError::into_inner) = Some((token, checked.path.clone()));
    Ok(Some(DataDirTarget {
        token,
        path: shown(&checked.path),
        existing: checked.existing,
        required_bytes: checked.required,
        free_bytes: checked.free,
        target_modified: checked.target_modified,
        current_modified: checked.current_modified,
    }))
}

/// Moves the mail data to the folder chosen under `token` as `mode` says and restarts the
/// app on it. From the start no compose window opens; the open ones save their drafts and
/// close, then no account starts any more (`begin_relocation`) and the running ones stop. On
/// failure nothing changed: the move ends, the accounts start again on the folder in use and
/// compose windows open again.
#[tauri::command]
pub(crate) async fn move_data_dir(
    app: AppHandle,
    state: State<'_, AppState>,
    token: u64,
    mode: DataDirMoveMode,
) -> CommandResult<DataDirMoved> {
    // A stale token fails before any compose window is asked to close.
    if CHOSEN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_none_or(|(chosen, _)| *chosen != token)
    {
        return Err("Choose the folder again.".to_owned());
    }
    let mut moving = Moving::start(&app).ok_or("The mail data is being moved already.")?;
    // No compose window opens from now on; the open ones save their drafts and close while
    // the accounts still run (a server draft's upload is queued through its actor).
    crate::compose::block(&app, true);
    if !crate::compose::close_all(&app).await {
        return Err(
            "A draft could not be saved, so its window stayed open. Save or close it, then \
             move the data again."
                .to_owned(),
        );
    }
    crate::message_window::close_all(&app);
    state.engine.begin_relocation();
    state.engine.shutdown().await;
    let result = copy_and_restart(&app, token, mode).await;
    if result.is_err() {
        state.engine.end_relocation();
        crate::commands::watch_all(&app);
    }
    moving.done = result.is_ok();
    result
}

/// The move itself, once the accounts stopped: on a thread of its own, as it holds the store.
async fn copy_and_restart(
    app: &AppHandle,
    token: u64,
    mode: DataDirMoveMode,
) -> CommandResult<DataDirMoved> {
    let target = CHOSEN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .filter(|(chosen, _)| *chosen == token)
        .map(|(_, path)| path)
        .ok_or("Choose the folder again.")?;
    *PROGRESS.lock().unwrap_or_else(PoisonError::into_inner) = DataDirMoveProgress::default();
    let (answer, answered) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    let started = std::thread::Builder::new()
        .name("hermod-data-move".to_owned())
        .spawn(move || relocate(&handle, &target, mode, answer));
    match started {
        Ok(_) => answered
            .await
            .unwrap_or_else(|_| Err("The move stopped unexpectedly.".to_owned())),
        Err(error) => Err(text(error)),
    }
}

/// Copies (or switches to) `target` while holding the store; answers, and on success keeps
/// the store held and restarts the app, so no change lands in the old copy.
fn relocate(
    app: &AppHandle,
    target: &Path,
    mode: DataDirMoveMode,
    answer: tokio::sync::oneshot::Sender<CommandResult<DataDirMoved>>,
) {
    let state = app.state::<AppState>();
    let request = MoveRequest {
        from: &state.paths.data_dir,
        to: target,
        config_file: &state.paths.config_file,
        default_data_dir: &state.default_data_dir,
    };
    let mut answer = Some(answer);
    let frozen = state
        .engine
        .while_frozen(|_| -> Result<Infallible, String> {
            let mut progress = |copied: u64, total: u64| -> Result<(), hermod_engine::Error> {
                *PROGRESS.lock().unwrap_or_else(PoisonError::into_inner) = DataDirMoveProgress {
                    copied_bytes: copied,
                    total_bytes: total,
                };
                Ok(())
            };
            let moved = match mode {
                DataDirMoveMode::UseExisting => hermod_engine::use_existing(&request),
                DataDirMoveMode::Copy => {
                    hermod_engine::move_data_dir(&request, false, &mut progress)
                }
                DataDirMoveMode::Replace => {
                    hermod_engine::move_data_dir(&request, true, &mut progress)
                }
            };
            moved.map_err(reason)?;
            if let Some(answer) = answer.take() {
                let _ = answer.send(Ok(DataDirMoved {
                    path: shown(target),
                    restarting: cfg!(not(feature = "demo")),
                }));
            }
            restart_holding_store(app)
        });
    let failed = match frozen {
        Ok(Ok(never)) => match never {},
        Ok(Err(error)) => error,
        Err(error) => text(error),
    };
    if let Some(answer) = answer {
        let _ = answer.send(Err(failed));
    }
}

/// Restarts the app on the new folder, never letting go of the store (called while it is
/// held): changes the page still sends wait until the process ends. The demo stays as it is.
fn restart_holding_store(app: &AppHandle) -> ! {
    std::thread::sleep(RESTART_PAUSE);
    #[cfg(not(feature = "demo"))]
    app.request_restart();
    #[cfg(feature = "demo")]
    let _ = app;
    loop {
        std::thread::park();
    }
}

/// How far the running move has got.
#[tauri::command]
pub(crate) fn data_dir_move_progress() -> DataDirMoveProgress {
    *PROGRESS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Shows the folder in use in the system's file manager.
#[tauri::command]
pub(crate) async fn reveal_data_dir(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .reveal_item_in_dir(&state.paths.data_dir)
        .map_err(text)
}

/// Removes the copy the last move left behind; returns what to tell the user.
#[tauri::command]
pub(crate) async fn remove_old_data_dir(state: State<'_, AppState>) -> CommandResult<String> {
    if overridden() {
        return Err(
            "HERMOD_DATA_DIR names the mail data folder; unset it to remove the old copy in \
             Hermod."
                .to_owned(),
        );
    }
    let config_file = state.paths.config_file.clone();
    let running = state.paths.data_dir.clone();
    let default = state.default_data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        hermod_engine::remove_previous(&config_file, &running, &default)
    })
    .await
    .map_err(text)?
    .map(|removed| removal_notice(&removed))
    .map_err(reason)
}

/// What the user hears after removing the old copy.
fn removal_notice(removed: &hermod_engine::RemovedCopy) -> String {
    let folder = shown(&removed.folder);
    let done = if removed.data_removed {
        format!("Removed the old copy in {folder}.")
    } else {
        format!("Forgot the old copy in {folder}; no Hermod data was left there.")
    };
    match &removed.kept_for {
        Some(other) => {
            format!("{done} The folder stays because it holds other files, such as {other}.")
        }
        None => done,
    }
}

fn next_token() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The system's folder dialog.
#[cfg(not(feature = "demo"))]
mod dialogs {
    use crate::mail::CommandResult;
    use std::path::PathBuf;
    use tauri::AppHandle;

    pub(super) async fn pick_folder(app: &AppHandle) -> CommandResult<Option<PathBuf>> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        crate::window::file_dialog(app)
            .set_title("Move mail data to")
            .pick_folder(move |folder| {
                let _ = answer.send(folder);
            });
        answered
            .await
            .ok()
            .flatten()
            .map(|folder| {
                folder.into_path().map_err(|error| {
                    format!("Hermod can only use a folder on this computer: {error}")
                })
            })
            .transpose()
    }
}

/// The demo's stand-in for the folder dialog: a new folder in its own directory, so tests and
/// screenshots never show a native dialog or touch a real folder.
#[cfg(feature = "demo")]
mod dialogs {
    use crate::mail::CommandResult;
    use std::future::{Ready, ready};
    use std::path::PathBuf;
    use tauri::AppHandle;

    pub(super) fn pick_folder(_: &AppHandle) -> Ready<CommandResult<Option<PathBuf>>> {
        ready(Ok(Some(
            std::env::temp_dir()
                .join("hermod-demo")
                .join("files")
                .join("Hermod data"),
        )))
    }
}

#[cfg(test)]
mod tests {
    use tauri::Manager;

    #[test]
    fn the_removal_notice_names_what_keeps_the_folder() {
        let removed = |data_removed, kept_for: Option<&str>| {
            super::removal_notice(&hermod_engine::RemovedCopy {
                folder: std::path::PathBuf::from("old"),
                data_removed,
                kept_for: kept_for.map(str::to_owned),
            })
        };
        assert_eq!(removed(true, None), "Removed the old copy in old.");
        assert_eq!(
            removed(false, Some("taxes.pdf")),
            "Forgot the old copy in old; no Hermod data was left there. The folder stays \
             because it holds other files, such as taxes.pdf."
        );
    }

    /// A second move is refused while one runs, and does not let compose windows open; when
    /// the move ends without restarting, they open again.
    #[test]
    fn one_move_at_a_time_and_compose_opens_again_after_a_failed_one() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(crate::compose::ComposeWindows::default());
        let first = super::Moving::start(app.handle()).unwrap();
        crate::compose::block(app.handle(), true);
        assert!(super::Moving::start(app.handle()).is_none());
        assert!(crate::compose::blocked(app.handle()), "still blocked");
        drop(first);
        assert!(!crate::compose::blocked(app.handle()));
        let mut done = super::Moving::start(app.handle()).unwrap();
        crate::compose::block(app.handle(), true);
        done.done = true;
        drop(done);
        assert!(
            crate::compose::blocked(app.handle()),
            "kept for the restart"
        );
    }

    /// A refusal reads as a sentence without the folder's path (the page names the folder).
    #[test]
    fn a_refusal_is_told_without_its_path() {
        let refused = hermod_engine::Error::Config {
            path: "/Volumes/Backup/Hermod".into(),
            reason: "the folder is not empty and holds no Hermod data".to_owned(),
        };
        assert_eq!(
            super::reason(refused),
            "The folder is not empty and holds no Hermod data."
        );
    }
}
