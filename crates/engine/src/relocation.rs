//! Where the data directory is, and moving it (Settings > Storage).
//!
//! A data directory chosen by the user is named in the location file, `storage.toml` next to
//! the accounts file. It cannot live in the data directory itself, and the settings export
//! does not carry it (it writes only the accounts file's settings). `HERMOD_DATA_DIR` (and the
//! CLI's `--data-dir`) win over it; without either, the platform's data directory is used
//! (see [`crate::Paths::resolve`]).
//!
//! A move never loses mail. The caller stops the engine and holds its store
//! ([`crate::Engine::while_frozen`]). [`move_data_dir`] then marks the target as unfinished,
//! copies every file (each synced to disk), checks the copy (the same files with the same
//! sizes, and the store opens, which checks its `application_id` and schema), removes the
//! mark, and only then names the new place in the location file, written atomically. A crash
//! before that leaves the location file naming the old, untouched copy; after it, the new and
//! complete one. A half copy keeps its mark, so it is never taken for Hermod data, and the next
//! move into that folder starts over. The old copy stays until the user removes it
//! ([`remove_previous`]).

use crate::config::write_atomically;
use crate::error::Error;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The location file, next to the accounts file.
pub const LOCATION_FILE: &str = "storage.toml";

/// Free space a copy leaves at least, beyond the data itself.
pub const SPACE_MARGIN: u64 = hermod_store::DOWNLOAD_SPACE_MARGIN;

/// The mark of a copy that is not finished and checked yet.
const UNFINISHED: &str = ".hermod-unfinished";

/// Files of a data directory that are not copied: the process lock and SQLite's shared
/// memory, both made again when the store opens.
const NOT_COPIED: [&str; 2] = ["hermod.lock", "index.sqlite-shm"];

/// Files the system leaves in folders it shows; a folder with only these counts as empty.
const SYSTEM_FILES: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

/// The first line of the location file.
const HEADER: &str = "# Where Hermod keeps its mail data, as chosen in Settings > Storage.\n";

/// What the location file says.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    /// It holds Hermod data already: it can be used as it is, but not copied into.
    pub existing: bool,
    /// What a copy of the current data takes, in bytes.
    pub required: u64,
    /// The free space where the folder is, in bytes.
    pub free: u64,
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
    if !existing && free < required.saturating_add(SPACE_MARGIN) {
        return Err(refusal(
            target,
            format!(
                "not enough free space: the mail data needs {} MB, {} MB are free there",
                required.saturating_add(SPACE_MARGIN).div_ceil(1_000_000),
                free / 1_000_000
            ),
        ));
    }
    Ok(MoveTarget {
        path: target.to_owned(),
        existing,
        required,
        free,
    })
}

/// Copies the data into `request.to` (an empty folder, or one with a copy that broke off),
/// checks the copy and then names it in the location file. The caller holds the store
/// ([`crate::Engine::while_frozen`]). `progress` hears the bytes copied and in all after each
/// file; an error from it stops the copy (the location file is left as it was).
pub fn move_data_dir(
    request: &MoveRequest<'_>,
    progress: &mut dyn FnMut(u64, u64) -> Result<(), Error>,
) -> Result<(), Error> {
    inspect_target(request.from, request.to).and_then(|target| {
        if target.existing {
            Err(refusal(request.to, "the folder holds Hermod data already"))
        } else {
            Ok(())
        }
    })?;
    let listing = list(request.from)?;
    prepare(request.to)?;
    copy(&listing, request, progress)?;
    verify(&listing, request.to)?;
    finish(request.to)?;
    switch(request)
}

/// Names `request.to`, which holds Hermod data already, in the location file, after
/// checking that its store opens; the data in use is left as it is.
pub fn use_existing(request: &MoveRequest<'_>) -> Result<(), Error> {
    let target = inspect_target(request.from, request.to)?;
    if !target.existing {
        return Err(refusal(request.to, "the folder holds no Hermod data"));
    }
    drop(hermod_store::Store::open(request.to)?);
    switch(request)
}

/// Removes the copy the last move left behind and forgets it; returns where it was. Refused
/// for the data directory in use (`running`) or one around or inside it, one the location
/// file names, one another process uses, and a folder that holds no Hermod data.
pub fn remove_previous(config_file: &Path, running: &Path) -> Result<PathBuf, Error> {
    let mut location = StorageLocation::load(config_file)?;
    let Some(previous) = location.previous.clone() else {
        return Err(refusal(
            &StorageLocation::file(config_file),
            "there is no old copy",
        ));
    };
    if previous.exists() {
        check_apart(running, &previous, &previous)
            .map_err(|_| refusal(&previous, "Hermod uses this folder now"))?;
        if location.data_dir.as_deref() == Some(previous.as_path()) {
            return Err(refusal(
                &previous,
                "Hermod uses this folder after its restart",
            ));
        }
        if !hermod_store::holds_store(&previous) {
            return Err(refusal(&previous, "the folder holds no Hermod data"));
        }
        ensure_unused(&previous)?;
        fs::remove_dir_all(&previous).map_err(|error| refusal(&previous, error))?;
    }
    location.previous = None;
    location.save(config_file)?;
    Ok(previous)
}

/// Fails unless no process holds the store lock of `data_dir`.
fn ensure_unused(data_dir: &Path) -> Result<(), Error> {
    let lock = data_dir.join("hermod.lock");
    let file = match fs::OpenOptions::new().write(true).open(&lock) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(refusal(&lock, error)),
    };
    file.try_lock().map_err(|_| {
        refusal(
            data_dir,
            "another Hermod process uses this folder; close it first",
        )
    })
}

/// Names `request.to` in the location file (nothing if it is the platform's data directory)
/// and the data in use as the old copy.
fn switch(request: &MoveRequest<'_>) -> Result<(), Error> {
    let mut location = StorageLocation::load(request.config_file)?;
    location.data_dir = (request.to != request.default_data_dir).then(|| request.to.to_owned());
    location.previous = Some(request.from.to_owned());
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

fn contents(folder: &Path) -> Result<Contents, Error> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Contents::Empty),
        Err(error) => return Err(refusal(folder, error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let name = entry.map_err(|error| refusal(folder, error))?.file_name();
        if !SYSTEM_FILES.iter().any(|system| name == *system) {
            names.push(name);
        }
    }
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

/// The folders and files of a data directory (paths relative to it), without what is not
/// copied, system files and temporary files (written atomically, they come and go).
#[derive(Debug, Default)]
struct Listing {
    folders: Vec<PathBuf>,
    files: Vec<(PathBuf, u64)>,
}

impl Listing {
    fn bytes(&self) -> u64 {
        self.files.iter().map(|(_, size)| size).sum()
    }
}

fn skipped(name: &std::ffi::OsStr) -> bool {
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
            if skipped(&entry.file_name()) {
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

/// Makes `to` (private) and marks it unfinished; a copy that broke off there is cleared.
fn prepare(to: &Path) -> Result<(), Error> {
    hermod_store::private_dir(to).map_err(|error| refusal(to, error))?;
    if contents(to)? == Contents::Unfinished {
        for entry in fs::read_dir(to).map_err(|error| refusal(to, error))? {
            let path = entry.map_err(|error| refusal(to, error))?.path();
            let removed = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            removed.map_err(|error| refusal(&path, error))?;
        }
    }
    let mark = to.join(UNFINISHED);
    fs::File::create(&mark)
        .and_then(|file| file.sync_all())
        .map_err(|error| refusal(&mark, error))?;
    sync_folder(to)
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
        fs::copy(request.from.join(file), &target)
            .and_then(|_| fs::File::open(&target)?.sync_all())
            .map_err(|error| refusal(&target, error))?;
        copied = copied.saturating_add(*size);
        progress(copied, total)?;
    }
    // The new names are only durable once their folders are on disk too.
    for folder in &listing.folders {
        sync_folder(&request.to.join(folder))?;
    }
    sync_folder(request.to)
}

/// The copy has every file with its size and nothing else, and its store opens.
fn verify(listing: &Listing, to: &Path) -> Result<(), Error> {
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
    drop(hermod_store::Store::open(to)?);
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
