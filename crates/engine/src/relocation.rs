//! Where the data directory is, and moving it (Settings > Storage).
//!
//! A data directory chosen by the user is named in the location file, `storage.toml` next to
//! the accounts file. It cannot live in the data directory itself, and the settings export
//! does not carry it (it writes only the accounts file's settings). `HERMOD_DATA_DIR` (and the
//! CLI's `--data-dir`) win over it; without either, the platform's data directory is used
//! (see [`crate::Paths::resolve`]).
//!
//! A move never loses mail. The caller stops the engine and holds its store
//! ([`crate::Engine::begin_relocation`], [`crate::Engine::while_frozen`]). [`move_data_dir`]
//! then writes a mark into the target that names everything the copy may write there, copies
//! every file of the mail data (each synced to disk), checks the copy (the same files with the
//! same sizes, and the store opens, which checks its `application_id` and schema), removes the
//! mark, and only then names the new place in the location file, written atomically. A crash
//! before that leaves the location file naming the old, untouched copy; after it, the new and
//! complete one. A half copy keeps its mark, so it is never taken for Hermod data, and the next
//! move into that folder removes what the mark names and starts over; any other file there
//! stops it. The old copy stays until the user removes it ([`remove_previous`]).
//!
//! A move copies, replaces and removes only Hermod's own mail data ([`HERMOD_NAMES`]). The
//! data directory may hold other files: on Windows and macOS the platform keeps settings and
//! data in one folder, so the accounts file and the location file are there, and the updater
//! keeps its state in the platform's data directory on every system ([`SETTINGS_NAMES`]).
//! Those and any file Hermod does not know stay where they are.
//!
//! A folder that holds Hermod data already is used as it is ([`use_existing`]), or replaced by
//! a fresh copy when the user confirms that (only Hermod's own files are removed there). Using
//! one as it is never offers the data left behind for removal: it may be the newer one.

use crate::config::write_atomically;
use crate::error::Error;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

/// Set while the data directory moves. Writers outside the store's writer (the rules and
/// reminders memories) write under its read lock and only while it is not set; setting it
/// takes the write lock, so it waits for a write under way and none starts after it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Pause(Arc<RwLock<bool>>);

impl Pause {
    pub(crate) fn set(&self, paused: bool) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = paused;
    }

    pub(crate) fn is_set(&self) -> bool {
        *self.0.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `write` unless paused; None if paused.
    pub(crate) fn unless_paused<Output>(&self, write: impl FnOnce() -> Output) -> Option<Output> {
        let paused = self.0.read().unwrap_or_else(PoisonError::into_inner);
        (!*paused).then(write)
    }
}

/// The location file, next to the accounts file.
pub const LOCATION_FILE: &str = "storage.toml";

/// Free space a copy leaves at least, beyond the data itself.
pub const SPACE_MARGIN: u64 = hermod_store::DOWNLOAD_SPACE_MARGIN;

/// The mark of a copy that is not finished and checked yet.
const UNFINISHED: &str = ".hermod-unfinished";

/// The store's database, whose header tells Hermod data (see [`hermod_store::holds_store`]).
const DATABASE: &str = "index.sqlite";

/// The store lock's file (see [`hermod_store::DataDirLock`]).
const LOCK_FILE: &str = "hermod.lock";

/// Files of a data directory that are not copied: the process lock and SQLite's shared
/// memory, both made again when the store opens.
const NOT_COPIED: [&str; 2] = [LOCK_FILE, "index.sqlite-shm"];

/// What Hermod itself writes at the top of a data directory: all that a move copies (but
/// [`NOT_COPIED`]), a replacing copy replaces and the removal of an old copy deletes. A new
/// file or folder of the mail data must be named here, or a move leaves it behind.
const HERMOD_NAMES: [&str; 9] = [
    "index.sqlite",
    "index.sqlite-wal",
    "index.sqlite-shm",
    "index.sqlite-journal",
    "hermod.lock",
    "blobs",
    crate::rules::APPLIED_FILE,
    crate::reminders::FIRED_FILE,
    crate::last_view::LAST_VIEW_FILE,
];

/// What the data directory's folder may hold besides the mail data: the accounts file and the
/// location file where the platform's settings and data folders are one (Windows, macOS),
/// and the updater's state, which it keeps in the platform's data folder. A move never copies,
/// replaces or removes them, and they do not make a folder count as taken.
const SETTINGS_NAMES: [&str; 4] = ["accounts.toml", LOCATION_FILE, "updater.json", "updates"];

/// What `WebKitGTK` keeps in the platform's data folder on Linux, where Tauri puts the web
/// view's data and caches: the page's own storage, in use while Hermod runs. The removal of an
/// old copy there leaves them alone and does not name them as files of others.
const WEB_VIEW_NAMES: [&str; 14] = [
    "CacheStorage",
    "WebKitCache",
    "applications",
    "cookies",
    "databases",
    "deviceidhashsalts",
    "hsts-storage.sqlite",
    "hsts-storage.sqlite-shm",
    "hsts-storage.sqlite-wal",
    "itp",
    "localstorage",
    "mediakeys",
    "serviceworkers",
    "storage",
];

/// Files the system leaves in folders it shows; a folder with only these counts as empty.
const SYSTEM_FILES: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

/// The first line of the location file.
const HEADER: &str = "# Where Hermod keeps its mail data, as chosen in Settings > Storage.\n";

/// What the location file says.
/// Keys it does not know (written by a newer Hermod) are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageLocation {
    /// The data directory chosen in Settings; None: the platform's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<PathBuf>,
    /// The data directory used before the last move, kept until the user removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PathBuf>,
}

impl StorageLocation {
    /// The location file that belongs to `config_file`.
    pub fn file(config_file: &Path) -> PathBuf {
        config_file.with_file_name(LOCATION_FILE)
    }

    /// Reads the location file of `config_file`; none at all is the default.
    pub fn load(config_file: &Path) -> Result<Self, Error> {
        let file = Self::file(config_file);
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(refusal(&file, error)),
        };
        let location: Self = toml::from_str(&text).map_err(|error| refusal(&file, error))?;
        if location
            .data_dir
            .iter()
            .chain(&location.previous)
            .any(|path| !path.is_absolute())
        {
            return Err(refusal(&file, "it names a folder by a relative path"));
        }
        Ok(location)
    }

    /// Writes the location file atomically (the old or the new one survives a crash, never a
    /// torn one); the default removes it.
    pub fn save(&self, config_file: &Path) -> Result<(), Error> {
        let file = Self::file(config_file);
        if *self == Self::default() {
            return match fs::remove_file(&file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(refusal(&file, error)),
                _ => Ok(()),
            };
        }
        let text = toml::to_string(self).map_err(|error| refusal(&file, error))?;
        write_atomically(&file, format!("{HEADER}{text}").as_bytes())
    }

    /// The data directory the location file of `config_file` names, if any. One that holds
    /// no store (a drive not connected) is refused rather than started empty.
    pub fn chosen_data_dir(config_file: &Path) -> Result<Option<PathBuf>, Error> {
        let Some(data_dir) = Self::load(config_file)?.data_dir else {
            return Ok(None);
        };
        if !data_dir.join("index.sqlite").is_file() {
            return Err(refusal(
                &Self::file(config_file),
                format!(
                    "the mail data folder it names, {}, is missing or holds no Hermod data (is \
                     its drive connected?); connect it, or delete this file to use the default \
                     folder",
                    data_dir.display()
                ),
            ));
        }
        Ok(Some(data_dir))
    }
}

/// A folder the data could move to, as [`inspect_target`] found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveTarget {
    pub path: PathBuf,
    /// It holds Hermod data already: it can be used as it is, or replaced by a copy once the
    /// user confirmed that.
    pub existing: bool,
    /// What a copy of the current data takes, in bytes.
    pub required: u64,
    /// The free space where the folder is, in bytes.
    pub free: u64,
    /// When the Hermod data in the folder last changed (Unix seconds), if it holds some.
    pub target_modified: Option<i64>,
    /// When the data in use last changed (Unix seconds).
    pub current_modified: Option<i64>,
}

/// One move: from the data directory in use to `to`.
#[derive(Debug, Clone, Copy)]
pub struct MoveRequest<'a> {
    /// The data directory in use.
    pub from: &'a Path,
    pub to: &'a Path,
    /// The accounts file, next to which the location file is.
    pub config_file: &'a Path,
    /// The platform's data directory: moving there removes the choice from the location file.
    pub default_data_dir: &'a Path,
}

/// What a folder holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Contents {
    /// Nothing (or it is not there yet).
    Empty,
    /// A copy that broke off.
    Unfinished,
    /// Hermod data.
    Store,
    /// Something else.
    Other,
}

/// Checks `target` as a new place for the data in `current`. Refused: a relative path, a
/// folder in the current one or around it, a folder that is neither empty nor Hermod data,
/// one Hermod cannot write to, and too little free space for a copy.
pub fn inspect_target(current: &Path, target: &Path) -> Result<MoveTarget, Error> {
    if !target.is_absolute() {
        return Err(refusal(target, "Hermod needs a full path"));
    }
    let place = existing_ancestor(target)?;
    check_apart(current, target, &place)?;
    let existing = match contents(target)? {
        Contents::Empty | Contents::Unfinished => false,
        Contents::Store => true,
        Contents::Other => {
            return Err(refusal(
                target,
                "the folder is not empty and holds no Hermod data; choose an empty folder",
            ));
        }
    };
    tempfile::tempfile_in(&place)
        .map_err(|error| refusal(target, format!("Hermod cannot write there ({error})")))?;
    let required = list(current)?.bytes();
    let free = fs4::available_space(&place).map_err(|error| refusal(&place, error))?;
    if !existing {
        check_space(target, required, free)?;
    }
    Ok(MoveTarget {
        path: target.to_owned(),
        existing,
        required,
        free,
        target_modified: existing.then(|| store_modified(target)).flatten(),
        current_modified: store_modified(current),
    })
}

/// When the store in `data_dir` last changed: the later of its database and WAL files.
fn store_modified(data_dir: &Path) -> Option<i64> {
    ["index.sqlite", "index.sqlite-wal"]
        .iter()
        .filter_map(|name| fs::metadata(data_dir.join(name)).ok()?.modified().ok())
        .max()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|since| i64::try_from(since.as_secs()).ok())
}

/// Fails unless `free` bytes hold `required` and the margin.
fn check_space(target: &Path, required: u64, free: u64) -> Result<(), Error> {
    let needed = required.saturating_add(SPACE_MARGIN);
    if free < needed {
        return Err(refusal(
            target,
            format!(
                "not enough free space: the mail data needs {} MB, {} MB are free there",
                needed.div_ceil(1_000_000),
                free / 1_000_000
            ),
        ));
    }
    Ok(())
}

/// Copies the data into `request.to`, checks the copy and then names it in the location
/// file. The folder is empty, holds a copy that broke off, or (`replace`, after the user
/// confirmed it) holds Hermod data that the copy replaces; only Hermod's own files are ever
/// removed there. The caller holds the store ([`crate::Engine::while_frozen`]). `progress`
/// hears the bytes copied and in all after each file; an error from it stops the copy (the
/// location file is left as it was).
pub fn move_data_dir(
    request: &MoveRequest<'_>,
    replace: bool,
    progress: &mut dyn FnMut(u64, u64) -> Result<(), Error>,
) -> Result<(), Error> {
    let target = inspect_target(request.from, request.to)?;
    if target.existing && !replace {
        return Err(refusal(request.to, "the folder holds Hermod data already"));
    }
    if replace {
        if !target.existing {
            return Err(refusal(request.to, "the folder holds no Hermod data"));
        }
        let reclaimed = list(request.to)?.bytes();
        check_space(
            request.to,
            target.required,
            target.free.saturating_add(reclaimed),
        )?;
    }
    let listing = list(request.from)?;
    // Held until the location file names the folder: no other Hermod starts a store there
    // meanwhile, or works on one being replaced.
    let lock = prepare(request.to, &listing, replace, request.config_file)?;
    copy(&listing, request, progress)?;
    verify(&listing, request.to, &lock)?;
    finish(request.to)?;
    let switched = switch(request, true);
    drop(lock);
    switched
}

/// Names `request.to`, which holds Hermod data already, in the location file, after
/// checking that its store opens. The data in use is left as it is and is not offered for
/// removal: it may well be newer than the folder taken.
pub fn use_existing(request: &MoveRequest<'_>) -> Result<(), Error> {
    let target = inspect_target(request.from, request.to)?;
    if !target.existing {
        return Err(refusal(request.to, "the folder holds no Hermod data"));
    }
    // Two processes on one store would replay the same changes twice.
    let lock = ensure_unused(request.to)?;
    drop(hermod_store::Store::open_locked(request.to, lock.clone())?);
    let switched = switch(request, false);
    drop(lock);
    switched
}

/// What [`remove_previous`] did with the old copy, which is forgotten in any case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedCopy {
    /// Where it was.
    pub folder: PathBuf,
    /// Hermod's mail data was there and is gone; false: there was none left (or no folder).
    pub data_removed: bool,
    /// A file or folder that is not Hermod's and keeps the folder; None: the folder is gone,
    /// or only the settings in use or the web view's data keep it.
    pub kept_for: Option<String>,
}

/// Removes the copy the last move left behind and forgets it. Only Hermod's mail data goes
/// ([`HERMOD_NAMES`]); settings files and any other file stay, and the folder itself goes only
/// if nothing else is left in it. Settings files (and their temporary files) in a folder that
/// is neither the accounts file's (`config_file`) nor the platform's data folder
/// (`default_data_dir`, where the updater keeps its state) are stale copies an older Hermod's
/// move made, and go too. Refused for the data directory in use (`running`) or one around or
/// inside it, one the location file names, one another process uses, and a folder with
/// Hermod's names but no store (one with only the lock file of them left, by a removal that
/// broke off, is finished).
pub fn remove_previous(
    config_file: &Path,
    running: &Path,
    default_data_dir: &Path,
) -> Result<RemovedCopy, Error> {
    let mut location = StorageLocation::load(config_file)?;
    let Some(previous) = location.previous.clone() else {
        return Err(refusal(
            &StorageLocation::file(config_file),
            "there is no old copy",
        ));
    };
    let removed = if previous.exists() {
        check_apart(running, &previous, &previous)
            .map_err(|_| refusal(&previous, "Hermod uses this folder now"))?;
        if location
            .data_dir
            .as_deref()
            .is_some_and(|next| same_folder(next, &previous))
        {
            return Err(refusal(
                &previous,
                "Hermod uses this folder after its restart",
            ));
        }
        remove_copy(&previous, config_file, default_data_dir)?
    } else {
        RemovedCopy {
            folder: previous.clone(),
            data_removed: false,
            kept_for: None,
        }
    };
    location.previous = None;
    location.save(config_file)?;
    Ok(removed)
}

/// Removes Hermod's mail data in the old copy `previous` (checked to be out of use), stale
/// settings copies where they are not the settings in use, and the folder if nothing is left.
fn remove_copy(
    previous: &Path,
    config_file: &Path,
    default_data_dir: &Path,
) -> Result<RemovedCopy, Error> {
    let platform = same_folder(default_data_dir, previous);
    let live_settings = platform
        || config_file
            .parent()
            .is_some_and(|folder| same_folder(folder, previous));
    let present = names(previous)?;
    // Without a store, Hermod's names may be another program's (its own `index.sqlite`).
    // Only the lock file of them left: a removal that broke off just before the end.
    if !hermod_store::holds_store(previous)
        && present
            .iter()
            .any(|name| name != LOCK_FILE && removable(name, config_file))
    {
        return Err(refusal(previous, "the folder holds no Hermod data"));
    }
    let data_removed = present
        .iter()
        .any(|name| name != LOCK_FILE && hermod_name(name));
    let lock = ensure_unused(previous)?;
    // The database next to last, so a removal that breaks off (a file another program
    // keeps open, as Windows' indexer or a virus scanner may) leaves a folder that still
    // counts as Hermod data and can be removed again. The lock file last, once the lock
    // is let go (Windows cannot remove an open file). Held while the rest goes, it keeps
    // out a Hermod that opens this folder by hand (`--data-dir`); none does in normal
    // use, as Hermod refuses to open the old copy.
    let mut doomed: Vec<OsString> = present
        .into_iter()
        .filter(|name| {
            name != LOCK_FILE
                && (removable(name, config_file)
                    || (!live_settings && stale(previous, name, config_file)))
        })
        .collect();
    doomed.sort_by_key(|name| name == DATABASE);
    for name in doomed {
        remove_path(&previous.join(&name))?;
    }
    drop(lock);
    let lock_file = previous.join(LOCK_FILE);
    if let Err(error) = fs::remove_file(&lock_file)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(refusal(&lock_file, error));
    }
    // The settings in use or files of others may be left: the folder stays then.
    let left = names(previous)?;
    if left.is_empty() {
        fs::remove_dir_all(previous).map_err(|error| refusal(previous, error))?;
    }
    let kept_for = left
        .into_iter()
        .filter(|name| !(live_settings && (settings_name(name) || temporary(previous, name))))
        .find(|name| !(platform && WEB_VIEW_NAMES.iter().any(|own| name == *own)))
        .map(|name| name.to_string_lossy().into_owned());
    Ok(RemovedCopy {
        folder: previous.to_owned(),
        data_removed,
        kept_for,
    })
}

/// Whether `name`, at the top of a data directory, is Hermod's mail data: copied by a move
/// (unless [`skipped`]), replaced by a replacing copy and deleted with an old copy. Never the
/// accounts file (`config_file`, whatever its name) or the location file.
fn removable(name: &OsStr, config_file: &Path) -> bool {
    hermod_name(name) && !kept(name, config_file)
}

/// Whether `name` in `folder` (neither the accounts file's folder nor the platform's data
/// folder) is a stale copy of a settings file an older Hermod's move made, or a temporary file
/// left there. The folder may still hold the settings of another setup (`HERMOD_CONFIG`), so
/// an accounts file or a location file goes only if it is the same as the one in use
/// (`config_file`, the location file next to it); the updater's state goes (it is downloaded
/// again).
fn stale(folder: &Path, name: &OsStr, config_file: &Path) -> bool {
    let path = folder.join(name);
    let same_as = |live: &Path| match (fs::read(&path), fs::read(live)) {
        (Ok(copy), Ok(live)) => copy == live,
        _ => false,
    };
    if name == "accounts.toml" {
        same_as(config_file)
    } else if name == LOCATION_FILE {
        same_as(&StorageLocation::file(config_file))
    } else {
        settings_name(name) || temporary(folder, name)
    }
}

/// Whether `name` in `folder` is a temporary file an atomic write that broke off left: a
/// plain file named as Hermod's (`tempfile`: `.tmp` and six letters or digits) or the
/// updater's (`.updater.json.tmp`) are.
fn temporary(folder: &Path, name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let hermods = name.strip_prefix(".tmp").is_some_and(|rest| {
        rest.len() == 6 && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
    });
    (hermods || name == ".updater.json.tmp")
        && fs::symlink_metadata(folder.join(name.as_ref())).is_ok_and(|metadata| metadata.is_file())
}

fn hermod_name(name: &OsStr) -> bool {
    HERMOD_NAMES.iter().any(|own| name == *own)
}

/// Whether `name`, at the top of a data directory, is a settings file a move leaves alone:
/// the accounts file `config_file` (by its name), the location file or the updater's state.
fn kept(name: &OsStr, config_file: &Path) -> bool {
    settings_name(name) || config_file.file_name() == Some(name)
}

fn settings_name(name: &OsStr) -> bool {
    SETTINGS_NAMES.iter().any(|setting| name == *setting)
}

/// Whether `a` and `b` are the same folder, links resolved where they exist.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Takes the store lock of `data_dir` (made if missing), so no other Hermod process works
/// there while it is held. Refused if one does; a lock the file system cannot take fails as
/// that.
fn ensure_unused(data_dir: &Path) -> Result<hermod_store::DataDirLock, Error> {
    hermod_store::DataDirLock::take(data_dir).map_err(|error| match error {
        hermod_store::Error::InUse(_) => refusal(
            data_dir,
            "another Hermod process uses this folder; close it first",
        ),
        other => other.into(),
    })
}

/// Removes the file or folder `path`.
fn remove_path(path: &Path) -> Result<(), Error> {
    let removed = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    removed.map_err(|error| refusal(path, error))
}

/// Names `request.to` in the location file (nothing if it is the platform's data directory).
/// After a copy (`copied`), the data in use is the old copy; otherwise the old copy stays
/// as it was, unless it is the folder taken now.
fn switch(request: &MoveRequest<'_>, copied: bool) -> Result<(), Error> {
    let mut location = StorageLocation::load(request.config_file)?;
    location.data_dir =
        (!same_folder(request.to, request.default_data_dir)).then(|| request.to.to_owned());
    if copied {
        location.previous = Some(request.from.to_owned());
    } else if location
        .previous
        .as_deref()
        .is_some_and(|previous| same_folder(previous, request.to))
    {
        location.previous = None;
    }
    location.save(request.config_file)
}

/// The deepest folder of `path` (or itself) that exists.
fn existing_ancestor(path: &Path) -> Result<PathBuf, Error> {
    path.ancestors()
        .find(|ancestor| ancestor.is_dir())
        .map(Path::to_owned)
        .ok_or_else(|| refusal(path, "no such folder"))
}

/// Fails if `target` (whose deepest existing folder is `place`) is `current`, inside it or
/// around it, links resolved.
fn check_apart(current: &Path, target: &Path, place: &Path) -> Result<(), Error> {
    let current = fs::canonicalize(current).map_err(|error| refusal(current, error))?;
    let rest = target.strip_prefix(place).unwrap_or(Path::new(""));
    let target_real = fs::canonicalize(place)
        .map_err(|error| refusal(place, error))?
        .join(rest);
    if target_real == current {
        Err(refusal(target, "Hermod's data is there already"))
    } else if target_real.starts_with(&current) {
        Err(refusal(
            target,
            "the folder is inside the current data folder",
        ))
    } else if current.starts_with(&target_real) {
        Err(refusal(target, "the current data folder is inside it"))
    } else {
        Ok(())
    }
}

/// The names in `folder`, without system files; none if it is not there.
fn names(folder: &Path) -> Result<Vec<OsString>, Error> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(refusal(folder, error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let name = entry.map_err(|error| refusal(folder, error))?.file_name();
        if !SYSTEM_FILES.iter().any(|system| name == *system) {
            names.push(name);
        }
    }
    Ok(names)
}

fn contents(folder: &Path) -> Result<Contents, Error> {
    // A lock file alone is no data (a store's first step, or this move's own lock); the
    // settings files and temporary files are no reason to refuse the platform's folder.
    let mut names = names(folder)?;
    names.retain(|name| name != LOCK_FILE && !settings_name(name) && !temporary(folder, name));
    Ok(if names.is_empty() {
        Contents::Empty
    } else if names.iter().any(|name| name == UNFINISHED) {
        Contents::Unfinished
    } else if hermod_store::holds_store(folder) {
        Contents::Store
    } else {
        Contents::Other
    })
}

/// The folders and files of Hermod's mail data in a data directory (paths relative to it):
/// only [`HERMOD_NAMES`] at its top, without what is not copied, system files and temporary
/// files (written atomically, they come and go).
#[derive(Debug, Default)]
struct Listing {
    folders: Vec<PathBuf>,
    files: Vec<(PathBuf, u64)>,
}

impl Listing {
    fn bytes(&self) -> u64 {
        self.files.iter().map(|(_, size)| size).sum()
    }

    /// The names at the top of the data directory.
    fn top_names(&self) -> BTreeSet<OsString> {
        self.folders
            .iter()
            .chain(self.files.iter().map(|(file, _)| file))
            .filter_map(|path| path.components().next())
            .map(|first| first.as_os_str().to_owned())
            .collect()
    }
}

fn skipped(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    NOT_COPIED.contains(&name.as_ref())
        || SYSTEM_FILES.contains(&name.as_ref())
        || name == UNFINISHED
        || name.starts_with(".tmp")
}

fn list(root: &Path) -> Result<Listing, Error> {
    let mut listing = Listing::default();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let folder = root.join(&relative);
        for entry in fs::read_dir(&folder).map_err(|error| refusal(&folder, error))? {
            let entry = entry.map_err(|error| refusal(&folder, error))?;
            let name = entry.file_name();
            let top = relative.as_os_str().is_empty();
            if skipped(&name) || (top && !hermod_name(&name)) {
                continue;
            }
            let path = relative.join(entry.file_name());
            let kind = entry.file_type().map_err(|error| refusal(&folder, error))?;
            if kind.is_dir() {
                listing.folders.push(path.clone());
                pending.push(path);
            } else if kind.is_file() {
                let size = entry
                    .metadata()
                    .map_err(|error| refusal(&folder, error))?
                    .len();
                listing.files.push((path, size));
            } else {
                return Err(refusal(&root.join(path), "not a plain file or folder"));
            }
        }
    }
    // Parents before their children.
    listing.folders.sort();
    Ok(listing)
}

/// Makes `to` and marks it unfinished, the mark naming everything the copy may write there.
/// What a copy that broke off wrote (named in its mark) and, when `replace`d, the Hermod data
/// there are removed after the mark is on disk; a folder with any other file is refused before
/// anything is removed.
/// The settings files there (`config_file` by its name, see [`kept`]) are never removed.
fn prepare(
    to: &Path,
    listing: &Listing,
    replace: bool,
    config_file: &Path,
) -> Result<hermod_store::DataDirLock, Error> {
    make_folder(to)?;
    // Before anything there is looked at or removed.
    let lock = ensure_unused(to)?;
    let mark = to.join(UNFINISHED);
    let mut ours: BTreeSet<OsString> = HERMOD_NAMES.iter().map(OsString::from).collect();
    ours.extend(listing.top_names());
    match contents(to)? {
        Contents::Empty => {}
        // A mark by an older Hermod may name the settings files it copied too.
        Contents::Unfinished => ours.extend(
            marked(&mark)?
                .into_iter()
                .filter(|name| !kept(name, config_file)),
        ),
        Contents::Store if replace => {}
        Contents::Store => return Err(refusal(to, "the folder holds Hermod data already")),
        Contents::Other => return Err(refusal(to, "the folder is not empty")),
    }
    let present: Vec<OsString> = names(to)?
        .into_iter()
        .filter(|name| {
            name != UNFINISHED
                && name != LOCK_FILE
                && !kept(name, config_file)
                && !temporary(to, name)
        })
        .collect();
    if let Some(stranger) = present.iter().find(|name| !ours.contains(*name)) {
        return Err(refusal(
            to,
            format!(
                "the folder holds {}, which Hermod did not write; move it away first",
                stranger.to_string_lossy()
            ),
        ));
    }
    let manifest: Vec<String> = ours
        .iter()
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    write_atomically(&mark, manifest.join("\n").as_bytes())?;
    for name in &present {
        remove_path(&to.join(name))?;
    }
    sync_folder(to)?;
    Ok(lock)
}

/// The names an earlier copy's mark says it may have written: plain names in the folder,
/// never a path or `..` (a mark changed by hand cannot reach outside it).
fn marked(mark: &Path) -> Result<Vec<OsString>, Error> {
    let text = fs::read_to_string(mark).map_err(|error| refusal(mark, error))?;
    Ok(text
        .lines()
        .filter(|line| plain_name(line))
        .map(OsString::from)
        .collect())
}

fn plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':'])
}

/// Makes `to` for the user alone; its missing parents get the usual permissions. The new
/// folders' entries are synced to disk.
fn make_folder(to: &Path) -> Result<(), Error> {
    let existing = existing_ancestor(to)?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|error| refusal(parent, error))?;
    }
    hermod_store::private_dir(to).map_err(|error| refusal(to, error))?;
    for made in to.ancestors().skip(1) {
        if !made.starts_with(&existing) {
            break;
        }
        sync_folder(made)?;
    }
    Ok(())
}

fn copy(
    listing: &Listing,
    request: &MoveRequest<'_>,
    progress: &mut dyn FnMut(u64, u64) -> Result<(), Error>,
) -> Result<(), Error> {
    for folder in &listing.folders {
        let made = request.to.join(folder);
        hermod_store::private_dir(&made).map_err(|error| refusal(&made, error))?;
    }
    let total = listing.bytes();
    let mut copied = 0_u64;
    for (file, size) in &listing.files {
        let target = request.to.join(file);
        copy_file(&request.from.join(file), &target).map_err(|error| refusal(&target, error))?;
        copied = copied.saturating_add(*size);
        progress(copied, total)?;
    }
    // The new names are only durable once their folders are on disk too.
    for folder in &listing.folders {
        sync_folder(&request.to.join(folder))?;
    }
    sync_folder(request.to)
}

/// Copies one file into a new one for the user alone and syncs it to disk. The new file is
/// opened for writing, which Windows needs to flush it, and gets its mode when it is made, so
/// file systems without modes (FAT) take it too.
fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = fs::File::open(from)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut target = options.open(to)?;
    io::copy(&mut source, &mut target)?;
    target.sync_all()
}

/// The copy has every file with its size and nothing else, and its store opens.
fn verify(listing: &Listing, to: &Path, lock: &hermod_store::DataDirLock) -> Result<(), Error> {
    for (file, size) in &listing.files {
        let path = to.join(file);
        let found = fs::metadata(&path).map_err(|error| refusal(&path, error))?;
        if found.len() != *size {
            return Err(refusal(&path, "the copy differs from the original"));
        }
    }
    let copied = list(to)?;
    if copied.files.len() != listing.files.len() || copied.folders != listing.folders {
        return Err(refusal(to, "the copy has other files than the original"));
    }
    drop(hermod_store::Store::open_locked(to, lock.clone())?);
    Ok(())
}

/// Removes the mark of a checked copy.
fn finish(to: &Path) -> Result<(), Error> {
    let mark = to.join(UNFINISHED);
    fs::remove_file(&mark).map_err(|error| refusal(&mark, error))?;
    sync_folder(to)
}

/// Syncs the folder's entries to disk. Windows has no folder handles to sync; NTFS journals
/// its changes itself.
#[cfg_attr(
    not(unix),
    expect(clippy::unnecessary_wraps, reason = "only Unix syncs folders")
)]
fn sync_folder(folder: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    fs::File::open(folder)
        .and_then(|handle| handle.sync_all())
        .map_err(|error| refusal(folder, error))?;
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

fn refusal(path: &Path, reason: impl std::fmt::Display) -> Error {
    Error::Config {
        path: path.to_owned(),
        reason: reason.to_string(),
    }
}

#[cfg(test)]
mod tests;
