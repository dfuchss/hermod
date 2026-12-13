//! Content-addressed storage of raw RFC 822 messages: `<root>/ab/cdef…` named by the BLAKE3 hash.

use crate::Error;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The hash a blob of `bytes` is stored under (BLAKE3, lowercase hex).
#[must_use]
pub fn blob_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub(crate) struct BlobStore {
    root: PathBuf,
}

/// The largest blob read into memory whole: the largest message Hermod downloads by itself
/// (POP3, 256 MiB). Mail downloaded by hand may be larger (up to 2 GiB); such a blob is read by
/// its start or streamed.
pub const MAX_WHOLE_READ: u64 = 256 * 1024 * 1024;

/// The free space a download by hand must leave on the disk beyond the message itself (for
/// the index, the journal and everything else on the disk).
pub const DOWNLOAD_SPACE_MARGIN: u64 = 128 * 1024 * 1024;

/// The directory of downloads in progress, inside the blob directory (no shard is named so).
const DOWNLOADS: &str = "downloads";

impl BlobStore {
    /// Opens the blob store in `root`, created (private) if missing.
    pub(crate) fn open(root: PathBuf) -> Result<Self, Error> {
        crate::private::create_dir(&root).map_err(io_error(&root))?;
        Ok(Self { root })
    }

    /// The blob store in `root` as it is (nothing created): for reading blobs while the
    /// schema is migrated.
    pub(crate) fn at(root: PathBuf) -> Self {
        Self { root }
    }

    /// A new file for a message being downloaded, in the blob directory (so it becomes a blob
    /// by a rename, [`BlobStore::write_from_file`]); private to the user, removed when dropped.
    /// One a crash leaves behind is removed by the next sweep.
    /// It is for a message of `size` bytes: the disk must have room for it and
    /// [`DOWNLOAD_SPACE_MARGIN`], else [`Error::NotEnoughSpace`].
    pub(crate) fn download_file(&self, size: u64) -> Result<tempfile::NamedTempFile, Error> {
        let directory = self.root.join(DOWNLOADS);
        crate::private::create_dir(&directory).map_err(io_error(&directory))?;
        let free = fs4::available_space(&directory).map_err(io_error(&directory))?;
        let needed = size.saturating_add(DOWNLOAD_SPACE_MARGIN);
        if free < needed {
            return Err(Error::NotEnoughSpace { needed, free });
        }
        tempfile::NamedTempFile::new_in(&directory).map_err(io_error(&directory))
    }

    /// Stores the bytes of `file` (from [`BlobStore::download_file`]) as a blob without reading
    /// them into memory: hashed as they are read, then renamed into place (or dropped if the
    /// blob exists). `durable` as [`BlobStore::write_durable`]. Returns the hash and the size.
    pub(crate) fn write_from_file(
        &self,
        file: tempfile::NamedTempFile,
        durable: bool,
    ) -> Result<(String, u64), Error> {
        let mut reader = file.reopen().map_err(io_error(file.path()))?;
        let mut hasher = blake3::Hasher::new();
        let size = io::copy(&mut reader, &mut hasher).map_err(io_error(file.path()))?;
        let hash = hasher.finalize().to_hex().to_string();
        let (shard_dir, path) = self.locate(&hash)?;
        if !durable && path.exists() {
            return Ok((hash, size));
        }
        crate::private::create_dir(&shard_dir).map_err(io_error(&shard_dir))?;
        if durable {
            file.as_file().sync_all().map_err(io_error(file.path()))?;
        }
        file.persist(&path)
            .map_err(|persist_error| io_error(&path)(persist_error.error))?;
        if durable {
            sync_directory(&shard_dir)?;
            sync_directory(&self.root)?;
        }
        Ok((hash, size))
    }

    /// Tightens the blob store and its shard directories to the user ([`crate::private`]).
    pub(crate) fn make_private(&self) -> Result<(), Error> {
        let root = &self.root;
        crate::private::dir(root).map_err(io_error(root))?;
        for entry in fs::read_dir(root).map_err(io_error(root))? {
            let path = entry.map_err(io_error(root))?.path();
            if path.is_dir() {
                crate::private::dir(&path).map_err(io_error(&path))?;
            }
        }
        Ok(())
    }

    /// Stores `bytes` unless a blob with the same hash exists; returns the hex hash.
    ///
    /// Written to a temp file in the target directory, then renamed into place (atomically on
    /// Windows too). Not synced to disk: every blob so far is server mail that can be fetched
    /// again, and a per-file sync limits inserts to a few hundred messages per second. After a
    /// power loss a blob may be truncated; [`BlobStore::read`] detects that by its hash.
    /// Local-only data (POP3 mail, local Sent copies) goes through [`BlobStore::write_durable`].
    pub(crate) fn write(&self, bytes: &[u8]) -> Result<String, Error> {
        let hash = blake3::hash(bytes).to_hex().to_string();
        let (_, path) = self.locate(&hash)?;
        if path.exists() {
            return Ok(hash);
        }
        self.write_file(&hash, bytes)?;
        Ok(hash)
    }

    /// Like [`BlobStore::write`], but replaces an existing (possibly damaged) blob.
    pub(crate) fn write_replacing(&self, bytes: &[u8]) -> Result<String, Error> {
        let hash = blake3::hash(bytes).to_hex().to_string();
        self.write_file(&hash, bytes)?;
        Ok(hash)
    }

    /// Like [`BlobStore::write`], but the blob is on disk when this returns (file and directory
    /// synced): for mail that may exist nowhere else, such as POP3 mail about to be deleted on
    /// the server. An existing blob is checked against its hash and synced, or rewritten.
    pub(crate) fn write_durable(&self, bytes: &[u8]) -> Result<String, Error> {
        let mut hashes = self.write_durable_all(&[bytes])?;
        hashes
            .pop()
            .ok_or_else(|| Error::MissingBlob(String::new()))
    }

    /// [`BlobStore::write_durable`] for several blobs at once (their hashes in order): each
    /// file is synced, each shard directory and the root once at the end.
    pub(crate) fn write_durable_all(&self, all: &[&[u8]]) -> Result<Vec<String>, Error> {
        let mut shards = std::collections::BTreeSet::new();
        let mut hashes = Vec::with_capacity(all.len());
        for bytes in all {
            let hash = blob_hash(bytes);
            let (shard_dir, path) = self.locate(&hash)?;
            if self.read(&hash).is_ok() {
                open_for_sync(&path)
                    .and_then(|file| file.sync_all())
                    .map_err(io_error(&path))?;
            } else {
                self.write_file_synced(&hash, bytes)?;
            }
            shards.insert(shard_dir);
            hashes.push(hash);
        }
        for shard_dir in &shards {
            sync_directory(shard_dir)?;
        }
        if !shards.is_empty() {
            // A shard directory may be new: its entry in the root must be on disk too.
            sync_directory(&self.root)?;
        }
        Ok(hashes)
    }

    /// Writes and syncs a blob before it is renamed into place.
    fn write_file_synced(&self, hash: &str, bytes: &[u8]) -> Result<(), Error> {
        let (shard_dir, path) = self.locate(hash)?;
        crate::private::create_dir(&shard_dir).map_err(io_error(&shard_dir))?;
        let mut temp_file =
            tempfile::NamedTempFile::new_in(&shard_dir).map_err(io_error(&shard_dir))?;
        temp_file
            .write_all(bytes)
            .and_then(|()| temp_file.as_file().sync_all())
            .map_err(io_error(temp_file.path()))?;
        temp_file
            .persist(&path)
            .map_err(|persist_error| io_error(&path)(persist_error.error))?;
        Ok(())
    }

    fn write_file(&self, hash: &str, bytes: &[u8]) -> Result<(), Error> {
        let (shard_dir, path) = self.locate(hash)?;
        crate::private::create_dir(&shard_dir).map_err(io_error(&shard_dir))?;
        let mut temp_file =
            tempfile::NamedTempFile::new_in(&shard_dir).map_err(io_error(&shard_dir))?;
        temp_file
            .write_all(bytes)
            .map_err(io_error(temp_file.path()))?;
        temp_file
            .persist(&path)
            .map_err(|persist_error| io_error(&path)(persist_error.error))?;
        Ok(())
    }

    /// Reads a blob and checks it against its hash. A missing or damaged blob gives
    /// [`Error::MissingBlob`], so the caller can fetch the message again.
    /// One larger than [`MAX_WHOLE_READ`] is [`Error::TooLargeToRead`].
    pub(crate) fn read(&self, hash: &str) -> Result<Vec<u8>, Error> {
        let (_, path) = self.locate(hash)?;
        let mut file = self.open_blob(hash)?;
        let size = file.metadata().map_err(io_error(&path))?.len();
        if size > MAX_WHOLE_READ {
            return Err(Error::TooLargeToRead(hash.to_owned()));
        }
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or_default());
        file.read_to_end(&mut bytes).map_err(io_error(&path))?;
        if blake3::hash(&bytes).to_hex().as_str() != hash {
            return Err(Error::MissingBlob(hash.to_owned()));
        }
        Ok(bytes)
    }

    /// At most the first `max` bytes of a blob, not checked against its hash.
    pub(crate) fn read_start(&self, hash: &str, max: u64) -> Result<Vec<u8>, Error> {
        let (_, path) = self.locate(hash)?;
        let mut start = Vec::new();
        self.open_blob(hash)?
            .take(max)
            .read_to_end(&mut start)
            .map_err(io_error(&path))?;
        Ok(start)
    }

    /// Whether a blob ends in `suffix`, reading only that end; false if it is missing.
    pub(crate) fn ends_with(&self, hash: &str, suffix: &[u8]) -> Result<bool, Error> {
        let (_, path) = self.locate(hash)?;
        let mut file = match self.open_blob(hash) {
            Ok(file) => file,
            Err(Error::MissingBlob(_)) => return Ok(false),
            Err(error) => return Err(error),
        };
        let size = file.metadata().map_err(io_error(&path))?.len();
        let Some(from) = size.checked_sub(suffix.len() as u64) else {
            return Ok(false);
        };
        let mut end = Vec::with_capacity(suffix.len());
        file.seek(SeekFrom::Start(from))
            .and_then(|_| file.read_to_end(&mut end))
            .map_err(io_error(&path))?;
        Ok(end == suffix)
    }

    /// A blob opened for reading; [`Error::MissingBlob`] if it is not there.
    pub(crate) fn open_blob(&self, hash: &str) -> Result<fs::File, Error> {
        let (_, path) = self.locate(hash)?;
        match fs::File::open(&path) {
            Ok(file) => Ok(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Err(Error::MissingBlob(hash.to_owned()))
            }
            Err(error) => Err(io_error(&path)(error)),
        }
    }

    /// Deletes one blob; a missing one is fine. Returns whether there was one.
    pub(crate) fn remove(&self, hash: &str) -> Result<bool, Error> {
        let (_, path) = self.locate(hash)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(io_error(&path)(error)),
        }
    }

    /// Deletes every file under the root that is not a referenced blob (also crash leftovers of
    /// temp files). Must not run while another store instance writes blobs.
    pub(crate) fn remove_unreferenced(&self, referenced: &HashSet<String>) -> Result<usize, Error> {
        let mut removed = 0;
        for shard in fs::read_dir(&self.root).map_err(io_error(&self.root))? {
            let shard = shard.map_err(io_error(&self.root))?;
            if !shard.path().is_dir() {
                continue;
            }
            let shard_name = shard.file_name().to_string_lossy().into_owned();
            for blob in fs::read_dir(shard.path()).map_err(io_error(&shard.path()))? {
                let blob = blob.map_err(io_error(&shard.path()))?;
                let hash = format!("{shard_name}{}", blob.file_name().to_string_lossy());
                if !referenced.contains(&hash) {
                    fs::remove_file(blob.path()).map_err(io_error(&blob.path()))?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    /// Shard directory and file path of a blob.
    fn locate(&self, hash: &str) -> Result<(PathBuf, PathBuf), Error> {
        let (shard, rest) = hash
            .split_at_checked(2)
            .filter(|_| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| Error::InvalidBlobHash(hash.to_owned()))?;
        let shard_dir = self.root.join(shard);
        let path = shard_dir.join(rest);
        Ok((shard_dir, path))
    }
}

/// Makes a rename in `directory` durable. Windows has no directory handles to sync; NTFS
/// journals the rename itself.
#[cfg_attr(
    not(unix),
    expect(clippy::unnecessary_wraps, reason = "fails only on Unix")
)]
fn sync_directory(directory: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    fs::File::open(directory)
        .and_then(|handle| handle.sync_all())
        .map_err(io_error(directory))?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

/// Opens an existing file to sync it. Unix syncs through any descriptor; Windows flushes a
/// file only through a handle that may write to it (`FlushFileBuffers`), else access denied.
fn open_for_sync(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(not(unix))]
    options.write(true);
    options.open(path)
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> Error {
    let path = path.to_owned();
    move |source| Error::Io { path, source }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A blob above [`MAX_WHOLE_READ`] is never read whole: only its start, its end or a
    /// stream of it.
    #[test]
    fn a_huge_blob_is_read_by_its_start_only() {
        let directory = tempfile::TempDir::new().unwrap();
        let blobs = BlobStore::open(directory.path().join("blobs")).unwrap();
        let hash = blake3::hash(b"huge").to_hex().to_string();
        let (shard, path) = blobs.locate(&hash).unwrap();
        fs::create_dir_all(shard).unwrap();
        let file = fs::File::create(&path).unwrap();
        // Sparse: no disk space taken.
        file.set_len(MAX_WHOLE_READ + 1).unwrap();
        assert!(matches!(blobs.read(&hash), Err(Error::TooLargeToRead(_))));
        assert_eq!(blobs.read_start(&hash, 3).unwrap(), [0, 0, 0]);
        assert!(blobs.ends_with(&hash, &[0, 0]).unwrap());
        assert!(!blobs.ends_with(&hash, b"x").unwrap());
        let missing = blake3::hash(b"none").to_hex().to_string();
        assert!(!blobs.ends_with(&missing, b"x").unwrap());
        assert!(matches!(
            blobs.read_start(&missing, 3),
            Err(Error::MissingBlob(_))
        ));
    }
}
