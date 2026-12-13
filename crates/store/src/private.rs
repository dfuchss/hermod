//! Files and directories of the store are the user's alone: on Unix directories are made
//! `0700` and files `0600`, and existing ones are tightened when the store opens (a store from
//! before this rule, or one copied with other permissions). Elsewhere the user's profile
//! folder already keeps them private. A file system without Unix permissions (FAT, exFAT)
//! refuses modes; there the mount options decide, and Hermod goes on.

use std::io;
use std::path::Path;

/// Directories of the store: only the user may list or enter them.
#[cfg(unix)]
const DIRECTORY_MODE: u32 = 0o700;
/// Files of the store: only the user may read or write them.
#[cfg(unix)]
const FILE_MODE: u32 = 0o600;

/// Makes the directory `path` (and missing parents) if it is not there, private.
pub(crate) fn create_dir(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, DIRECTORY_MODE);
    builder.create(path)
}

/// Makes the directory `path` like [`create_dir`] and tightens it if it was there.
pub(crate) fn dir(path: &Path) -> io::Result<()> {
    create_dir(path)?;
    tighten(path, true)
}

/// Opens (or creates) the file `path` for writing without truncating it, private.
pub(crate) fn open_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, FILE_MODE);
    let file = options.open(path)?;
    tighten(path, false)?;
    Ok(file)
}

/// Tightens the file `path` if it exists.
pub(crate) fn tighten_file(path: &Path) -> io::Result<()> {
    match tighten(path, false) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// What a refused mode change of `path` means.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum Refused {
    /// The file system has no Unix modes (FAT, exFAT, some network shares; their mount
    /// options decide who can read it): refused although the path is the user's own.
    WithoutModes,
    /// The path belongs to another user.
    OtherUser,
    /// Something else, or the owner cannot be read: the error stands as it is.
    Other,
}

#[cfg(unix)]
fn refused(path: &Path, error: &io::Error) -> Refused {
    use std::os::unix::fs::MetadataExt;
    match error.kind() {
        io::ErrorKind::Unsupported => Refused::WithoutModes,
        io::ErrorKind::PermissionDenied => match std::fs::metadata(path) {
            Ok(metadata) if metadata.uid() == rustix::process::getuid().as_raw() => {
                Refused::WithoutModes
            }
            Ok(_) => Refused::OtherUser,
            Err(_) => Refused::Other,
        },
        _ => Refused::Other,
    }
}

/// Restricts `path` (a directory if `directory`) to the user.
#[cfg_attr(
    not(unix),
    expect(clippy::unnecessary_wraps, reason = "only Unix has modes to set")
)]
fn tighten(path: &Path, directory: bool) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if directory { DIRECTORY_MODE } else { FILE_MODE };
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
            Err(error) => match refused(path, &error) {
                Refused::WithoutModes => Ok(()),
                Refused::OtherUser => Err(io::Error::new(
                    error.kind(),
                    format!(
                        "{} belongs to another user, so Hermod cannot make it private to you",
                        path.display()
                    ),
                )),
                Refused::Other => Err(error),
            },
            Ok(()) => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, directory);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A refused mode change counts as "no modes here" only for the user's own path; a path
    /// whose owner cannot be read keeps its error.
    #[test]
    fn only_an_own_path_is_taken_for_a_file_system_without_modes() {
        let directory = tempfile::TempDir::new().unwrap();
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert_eq!(refused(directory.path(), &denied), Refused::WithoutModes);
        let missing = directory.path().join("missing");
        assert_eq!(refused(&missing, &denied), Refused::Other);
        let unsupported = io::Error::from(io::ErrorKind::Unsupported);
        assert_eq!(
            refused(directory.path(), &unsupported),
            Refused::WithoutModes
        );
        let other = io::Error::from(io::ErrorKind::NotFound);
        assert_eq!(refused(directory.path(), &other), Refused::Other);
        // The root folder is root's; only a test run as root owns it.
        if !rustix::process::getuid().is_root() {
            assert_eq!(refused(Path::new("/"), &denied), Refused::OtherUser);
        }
    }
}
