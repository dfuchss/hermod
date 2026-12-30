//! Exporting a mailbox to an mbox file (mboxrd) and a message to an `.eml` file.
//!
//! Messages go out as they are stored, only without the field an import put on top
//! ([`without_imported`]): encrypted mail stays encrypted (nothing is decrypted here). The file is written next to its destination as a new file readable by the user only
//! (mode 0600: mail is private), synced, then renamed over the destination, so a cancelled or
//! failed export leaves nothing behind and never a half-written file. The mailbox is read a
//! page at a time and each message is written before the next is read.
//!
//! A message stored by its header only is left out and the report names it: one too large to
//! download by itself ([`crate::manual`]), and one the download options or Free space keep
//! without its body ([`crate::bodies`]; a folder export does not download those bodies one by
//! one). Which those are the store says, never the message's text. Once downloaded, a message
//! is exported like any other, unless it is too large to read into memory
//! ([`hermod_store::MAX_WHOLE_READ`]): left out and named too (saved alone, it is streamed).

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::import::{TransferControl, without_imported};
use hermod_core::{MailboxId, MessageId};
use hermod_protocol::{ExportReport, TransferProgress};
use hermod_store::ExportedMessage;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;

/// Messages read from the store at a time.
const PAGE: usize = 200;

/// How often progress is reported at most.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);

type Output = BufWriter<NamedTempFile>;

impl<C: Connector> Engine<C> {
    /// Writes every message listed in `mailbox` to the mbox file `path` (see the module
    /// documentation); progress counts messages.
    pub async fn export_mailbox(
        &self,
        mailbox: MailboxId,
        path: PathBuf,
        control: TransferControl,
    ) -> Result<ExportReport, Error> {
        let total = self.mailbox_size(mailbox).await?;
        let target = path.clone();
        let mut output = blocking(move || private_file(&target)).await?;
        let mut progress = TransferProgress {
            total,
            ..TransferProgress::default()
        };
        let mut told = Instant::now();
        let mut skipped = Skipped::default();
        let mut after = None;
        loop {
            let page = self
                .store
                .read(move |store| store.messages_to_export(mailbox, after, PAGE))
                .await?;
            let Some(last) = page.last() else { break };
            after = Some(last.id);
            for message in page {
                if control.cancelled() {
                    return Ok(ExportReport {
                        messages: progress.messages,
                        cancelled: true,
                        ..ExportReport::default()
                    });
                }
                let subject = message.subject.clone();
                let (written, was_written) = self.export_one(output, message).await?;
                output = written;
                if was_written {
                    progress.messages += 1;
                } else {
                    skipped.add(subject);
                }
                progress.done += 1;
                if told.elapsed() >= PROGRESS_INTERVAL {
                    control.report(progress);
                    told = Instant::now();
                }
            }
        }
        blocking(move || finish(output, &path)).await?;
        control.report(progress);
        Ok(ExportReport {
            messages: progress.messages,
            skipped: skipped.count,
            skipped_subjects: skipped.subjects,
            cancelled: false,
        })
    }

    /// Writes the stored message to the `.eml` file `path` (mode 0600), byte for byte but for
    /// the field an import put on top; one too large to read into memory (never an imported
    /// one, their size is limited) is streamed.
    pub async fn save_message(&self, message: MessageId, path: PathBuf) -> Result<(), Error> {
        let raw = match self.raw_message(message).await {
            Ok(raw) => raw,
            Err(Error::NotDownloaded(_)) => {
                return Err(Error::Transfer(
                    "this message is not downloaded yet (too large), so it cannot be saved; \
                     download it first"
                        .to_owned(),
                ));
            }
            Err(Error::TooLargeToOpen(_)) => {
                let file = self
                    .store
                    .read(move |store| store.message_file(message))
                    .await?;
                return copy_private(path, file).await;
            }
            Err(error) => return Err(error),
        };
        write_private(path, without_imported(&raw).to_vec()).await
    }

    /// The stored message as bytes for a source view, and whether they are only part of it:
    /// the start of one too large to read into memory, the stand-in of one not downloaded.
    pub async fn message_source(&self, message: MessageId) -> Result<(Vec<u8>, bool), Error> {
        match self.raw_message(message).await {
            Ok(raw) => Ok((raw, false)),
            Err(Error::NotDownloaded(_) | Error::TooLargeToOpen(_)) => {
                Ok((self.readable_raw(message).await?, true))
            }
            Err(error) => Err(error),
        }
    }

    /// How many messages `mailbox` lists.
    async fn mailbox_size(&self, mailbox: MailboxId) -> Result<u64, Error> {
        self.store
            .try_read(move |store| {
                let Some((account, _)) = store.mailbox(mailbox)? else {
                    return Err(Error::UnknownMailbox {
                        account: String::new(),
                        mailbox: format!("#{}", mailbox.0),
                    });
                };
                Ok(store
                    .mailboxes(&account)?
                    .into_iter()
                    .find(|stored| stored.id == mailbox)
                    .map_or(0, |stored| stored.message_count))
            })
            .await
    }

    /// Appends one message to the mbox file (false if it is stored by its header only, or too
    /// large to read into memory, and was left out).
    /// A message whose stored copy is missing or damaged
    /// (it is fetched again when opened) stops the export rather than leave it out unnoticed.
    async fn export_one(
        &self,
        mut output: Output,
        message: ExportedMessage,
    ) -> Result<(Output, bool), Error> {
        let Some(raw) = self.stored_whole(message.id).await? else {
            return Ok((output, false));
        };
        let sender = message
            .from
            .as_deref()
            .map_or_else(String::new, sender_address);
        let flags: Vec<String> = message.flags.iter().map(str::to_owned).collect();
        blocking(move || {
            hermod_mime::write_mbox_message(
                &mut output,
                &sender,
                message.internal_date,
                &flags,
                without_imported(&raw),
            )
            .map_err(|error| {
                Error::Transfer(format!("the export could not be written: {error}"))
            })?;
            Ok((output, true))
        })
        .await
    }
}

/// The messages an export left out.
#[derive(Default)]
pub(crate) struct Skipped {
    pub(crate) count: u32,
    pub(crate) subjects: Vec<String>,
}

impl Skipped {
    pub(crate) fn add(&mut self, subject: Option<String>) {
        self.count += 1;
        if self.subjects.len() < ExportReport::MAX_SKIPPED {
            self.subjects
                .push(subject.unwrap_or_else(|| "(no subject)".to_owned()));
        }
    }
}

/// The address of a `From` field (`Name <a@b>` or `a@b`); empty if there is none.
fn sender_address(from: &str) -> String {
    let first = from.split(',').next().unwrap_or_default();
    let address = match (first.rfind('<'), first.rfind('>')) {
        (Some(open), Some(close)) if open < close => &first[open + 1..close],
        _ => first,
    };
    if address.contains('@') {
        address.trim().to_owned()
    } else {
        String::new()
    }
}

/// Writes `data` to `path` like an export: a private file renamed over it.
pub(crate) async fn write_private(path: PathBuf, data: Vec<u8>) -> Result<(), Error> {
    blocking(move || {
        let mut output = private_file(&path)?;
        output
            .write_all(&data)
            .map_err(|error| cannot_write(&path, &error))?;
        finish(output, &path)
    })
    .await
}

/// Copies `source` to the file `path` (mode 0600) as [`write_private`], a piece at a time.
async fn copy_private(path: PathBuf, mut source: std::fs::File) -> Result<(), Error> {
    blocking(move || {
        let mut output = private_file(&path)?;
        std::io::copy(&mut source, &mut output).map_err(|error| cannot_write(&path, &error))?;
        finish(output, &path)
    })
    .await
}

/// A new temporary file next to `path`, readable and writable by the user only.
fn private_file(path: &Path) -> Result<Output, Error> {
    let directory = match path.parent() {
        Some(directory) if !directory.as_os_str().is_empty() => directory,
        _ => Path::new("."),
    };
    let file = tempfile::Builder::new()
        .prefix(".hermod-export-")
        .tempfile_in(directory)
        .map_err(|error| cannot_write(path, &error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|error| cannot_write(path, &error))?;
    }
    Ok(BufWriter::with_capacity(256 * 1024, file))
}

/// Syncs the file and renames it over `path` (replacing a file there, never writing into it
/// or following a symbolic link).
fn finish(output: Output, path: &Path) -> Result<(), Error> {
    let file = output
        .into_inner()
        .map_err(|error| cannot_write(path, error.error()))?;
    file.as_file()
        .sync_all()
        .map_err(|error| cannot_write(path, &error))?;
    file.persist(path)
        .map_err(|error| cannot_write(path, &error.error))?;
    Ok(())
}

fn cannot_write(path: &Path, error: &std::io::Error) -> Error {
    Error::Transfer(format!("{} could not be written: {error}", path.display()))
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Error::StoreTask(error.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sender_is_the_first_address() {
        assert_eq!(sender_address("Ada <ada@example.org>"), "ada@example.org");
        assert_eq!(sender_address("bob@example.org, c@d"), "bob@example.org");
        assert_eq!(sender_address("undisclosed"), "");
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private_and_replace_a_link_rather_than_follow_it() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        std::fs::write(&elsewhere, "untouched").unwrap();
        let path = directory.path().join("out.mbox");
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        let mut output = private_file(&path).unwrap();
        output.write_all(b"mail").unwrap();
        finish(output, &path).unwrap();
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"untouched");
        assert_eq!(std::fs::read(&path).unwrap(), b"mail");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
