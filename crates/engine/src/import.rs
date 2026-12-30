//! Importing mail from `.eml` and mbox files into a mailbox.
//!
//! A reader thread streams the files ([`hermod_mime::MboxReader`]; an `.eml` file is one
//! message) and hands one message at a time over a short channel, so memory holds a few
//! messages at most, each within [`MAX_MESSAGE_BYTES`] (the limit of synced mail). Every message
//! is untrusted input: it must look like mail, is indexed like synced mail (never decrypted),
//! and moves no Autocrypt state (its sender's keys are only ever learnt from Hermod's own DKIM
//! check when it is read, as for any mail).
//!
//! - Local mailboxes (POP3 accounts) store each message at once, durably.
//! - IMAP mailboxes queue an [`Operation::Import`] per message, whose bytes are a durable blob
//!   the queue keeps (see `hermod_store::imported_blob_target`); the replay APPENDs it with its
//!   flags and date, and the next sync downloads it. Before the APPEND the operation is marked
//!   sent with the mailbox's UIDVALIDITY and UIDNEXT: a retry (the answer was lost) first looks
//!   for the Message-ID from that UIDNEXT on and does not APPEND a second copy.
//!
//! A message whose Message-ID the mailbox (or the import) has already is a duplicate and left
//! out; one that `X-Status` or Thunderbird marks deleted is skipped.
//!
//! No receiving server adds its `Authentication-Results` to imported mail, so a field the file
//! put at the top would pass for the own server's. Each message gets one of Hermod's own on top
//! ([`IMPORTED`]), whose authserv-id no account trusts; an export leaves it out again
//! ([`without_imported`]).

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::operations::Operation;
use crate::pop::LocalMessage;
use hermod_core::{AccountId, Flags, MailboxId, Uid, UidValidity};
use hermod_imap::{ImapSession, MAX_MESSAGE_BYTES};
use hermod_mime::{MboxMessage, MboxReader};
use hermod_protocol::{ImportIssue, ImportIssueKind, ImportReport, TransferProgress};
use hermod_store::Batch;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// The `kind` of queued imports.
pub(crate) const IMPORT: &str = "import";

/// The largest message an import takes: with [`IMPORTED`] on top, no larger than synced mail
/// may be (a larger one would come back from the server as a stand-in).
#[expect(
    clippy::cast_possible_truncation,
    reason = "64 MiB fits the address space of every platform Hermod runs on"
)]
pub(crate) const LIMIT: usize = MAX_MESSAGE_BYTES as usize - IMPORTED.len();

/// How often progress is reported at most.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);

/// The field put on top of every imported message: it says no server checked it, and its
/// authserv-id (a reserved `.invalid` name) is no account's own server.
pub(crate) const IMPORTED: &[u8] = b"Authentication-Results: import.hermod.invalid; none\r\n";

/// The longest subject an issue repeats.
const MAX_SUBJECT_CHARS: usize = 200;

/// A queued import ([`Operation::Import`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ImportedMessage {
    pub(crate) mailbox: MailboxId,
    /// The blob with the message's bytes.
    pub(crate) blob: String,
    pub(crate) flags: Vec<String>,
    /// Unix seconds, for the APPEND's INTERNALDATE.
    pub(crate) internal_date: i64,
    /// Without angle brackets; how a retry finds an earlier APPEND.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) message_id: Option<String>,
    /// The APPEND was sent before, into the mailbox as it was then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sent: Option<SentAppend>,
}

/// The mailbox's state when an APPEND was sent: only a message from `uid_next` on can be it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SentAppend {
    pub(crate) uid_validity: Option<UidValidity>,
    pub(crate) uid_next: Option<Uid>,
}

/// Follows and stops an import or export: progress goes to the callback, and
/// [`TransferControl::cancel`] stops it after the current message.
#[derive(Clone)]
pub struct TransferControl {
    pub(crate) cancel: Arc<AtomicBool>,
    progress: Arc<dyn Fn(TransferProgress) + Send + Sync>,
}

impl TransferControl {
    pub fn new(progress: impl Fn(TransferProgress) + Send + Sync + 'static) -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(progress),
        }
    }

    /// Stops the transfer after the message it is at.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn report(&self, progress: TransferProgress) {
        (self.progress)(progress);
    }
}

impl std::fmt::Debug for TransferControl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TransferControl")
            .field("cancelled", &self.cancelled())
            .finish_non_exhaustive()
    }
}

/// What the reader thread hands over.
enum Item {
    Message {
        file: Arc<str>,
        message: MboxMessage,
        /// Bytes of all files read so far.
        position: u64,
    },
    FileFailed {
        file: Arc<str>,
        reason: String,
    },
}

/// Where an import goes.
struct Target {
    account: AccountId,
    mailbox: MailboxId,
    /// A local mailbox (POP3 account): stored at once, no server.
    local: bool,
    /// Queued imports share it.
    batch: Batch,
}

impl<C: Connector> Engine<C> {
    /// Imports the messages of `files` (mbox files, or `.eml` files of one message each) into
    /// `mailbox`, in file order. Store failures stop it; problems with single messages (too
    /// large, not mail, duplicates) are in the report. Already imported messages stay when it
    /// is cancelled.
    pub async fn import_files(
        &self,
        mailbox: MailboxId,
        files: Vec<PathBuf>,
        control: TransferControl,
    ) -> Result<ImportReport, Error> {
        let (target, known) = self.import_target(mailbox).await?;
        let total = files
            .iter()
            .filter_map(|file| std::fs::metadata(file).ok())
            .map(|metadata| metadata.len())
            .sum();
        let (sender, mut receiver) = mpsc::channel(2);
        let cancel = Arc::clone(&control.cancel);
        let reading = tokio::task::spawn_blocking(move || read_files(&files, &sender, &cancel));
        let mut run = Run::new(known, total);
        while let Some(item) = receiver.recv().await {
            self.import_item(&target, &mut run, item).await?;
            run.tell(&control, false);
            if control.cancelled() {
                break;
            }
        }
        drop(receiver);
        let _ = reading.await;
        // The reader may have stopped before the first message.
        run.report.cancelled = control.cancelled();
        run.tell(&control, true);
        if !target.local && run.report.imported > 0 {
            run.report.uploading = true;
            // Unlike other queued changes, imported mail is not in view until synced back.
            self.sync_soon(&target.account).await?;
        }
        Ok(run.report)
    }

    /// The mailbox's account and kind, and the Message-IDs it holds or an import queued for it
    /// (not stored before the server has it and a sync downloads it).
    async fn import_target(&self, mailbox: MailboxId) -> Result<(Target, HashSet<String>), Error> {
        let local_accounts = self.local_accounts();
        self.store
            .try_run(move |store| {
                let Some((account, _)) = store.mailbox(mailbox)? else {
                    return Err(Error::UnknownMailbox {
                        account: String::new(),
                        mailbox: format!("#{}", mailbox.0),
                    });
                };
                let mut known = store.message_ids_in(mailbox)?;
                for queued in store.account_operations(&account)? {
                    if queued.kind != IMPORT {
                        continue;
                    }
                    if let Ok(Operation::Import(imported)) = Operation::parse(&queued)
                        && imported.mailbox == mailbox
                    {
                        known.extend(imported.message_id);
                    }
                }
                let target = Target {
                    local: local_accounts.contains(&account),
                    account,
                    mailbox,
                    batch: store.new_batch()?,
                };
                Ok((target, known))
            })
            .await
    }

    async fn import_item(&self, target: &Target, run: &mut Run, item: Item) -> Result<(), Error> {
        let (file, message) = match item {
            Item::FileFailed { file, reason } => {
                run.issue(issue_at((&file, 0), None, ImportIssueKind::Failed, reason));
                return Ok(());
            }
            Item::Message {
                file,
                message,
                position,
            } => {
                run.position = position;
                (file, message)
            }
        };
        run.progress.messages += 1;
        let Some(checked) = run.check(&file, &message) else {
            return Ok(());
        };
        self.store_import(target, checked).await?;
        run.report.imported += 1;
        Ok(())
    }

    /// Stores a local message, or queues the APPEND of an IMAP one.
    async fn store_import(&self, target: &Target, message: Checked) -> Result<(), Error> {
        let (account, mailbox, batch) = (target.account.clone(), target.mailbox, target.batch);
        if target.local {
            return self
                .store
                .run(move |store| {
                    let local = LocalMessage::new(message.bytes, message.flags, message.date);
                    store.insert_local_message(mailbox, &local.as_new_message())
                })
                .await
                .map(drop);
        }
        self.store
            .try_run(move |store| {
                let blob = store.write_durable_blob(&message.bytes)?;
                let imported = ImportedMessage {
                    mailbox,
                    blob: blob.hash().to_owned(),
                    flags: message.flags.iter().map(str::to_owned).collect(),
                    internal_date: message.date,
                    message_id: message.message_id,
                    sent: None,
                };
                Operation::Import(Box::new(imported)).enqueue(store, &account, batch, 0)
            })
            .await
            .map(drop)
    }
}

/// A message that passed the checks.
struct Checked {
    bytes: Vec<u8>,
    flags: Flags,
    date: i64,
    message_id: Option<String>,
}

/// The state of one import.
pub(crate) struct Run {
    pub(crate) report: ImportReport,
    known: HashSet<String>,
    pub(crate) progress: TransferProgress,
    pub(crate) position: u64,
    told: Option<Instant>,
}

impl Run {
    pub(crate) fn new(known: HashSet<String>, total: u64) -> Self {
        Self {
            report: ImportReport::default(),
            known,
            progress: TransferProgress {
                total,
                ..TransferProgress::default()
            },
            position: 0,
            told: None,
        }
    }

    /// Reports progress now and then (`last`: now).
    pub(crate) fn tell(&mut self, control: &TransferControl, last: bool) {
        if !last
            && self
                .told
                .is_some_and(|told| told.elapsed() < PROGRESS_INTERVAL)
        {
            return;
        }
        self.told = Some(Instant::now());
        self.progress.done = if last {
            self.progress.total
        } else {
            self.position.min(self.progress.total)
        };
        control.report(self.progress);
    }

    /// The message if it is to be imported; else its issue is recorded.
    fn check(&mut self, file: &str, message: &MboxMessage) -> Option<Checked> {
        let index = u32::try_from(message.index).unwrap_or(u32::MAX);
        if message.too_large {
            let reason = format!(
                "larger than {} MB, the most Hermod stores of one message",
                LIMIT / 1_000_000
            );
            self.issue(issue_at(
                (file, index),
                None,
                ImportIssueKind::Failed,
                reason,
            ));
            return None;
        }
        if !looks_like_mail(&message.bytes) {
            let reason = "not a mail message (no header fields)";
            self.issue(issue_at(
                (file, index),
                None,
                ImportIssueKind::Failed,
                reason,
            ));
            return None;
        }
        let envelope = hermod_mime::envelope_of(&message.bytes);
        let marks = hermod_mime::mbox_flags(&message.bytes);
        let subject = envelope.subject.clone();
        if marks.deleted {
            let reason = "marked deleted in the file";
            self.issue(issue_at(
                (file, index),
                subject,
                ImportIssueKind::Skipped,
                reason,
            ));
            return None;
        }
        if let Some(id) = &envelope.message_id
            && !self.known.insert(id.clone())
        {
            let reason = "the folder has this message already";
            self.issue(issue_at(
                (file, index),
                subject,
                ImportIssueKind::Duplicate,
                reason,
            ));
            return None;
        }
        Some(Checked {
            date: message
                .internal_date
                .or(envelope.date)
                .unwrap_or_else(hermod_protocol::unix_now),
            flags: marks.flags.into_iter().collect(),
            message_id: envelope.message_id,
            bytes: marked(&message.bytes),
        })
    }

    pub(crate) fn issue(&mut self, issue: ImportIssue) {
        let count = match issue.kind {
            ImportIssueKind::Duplicate => &mut self.report.duplicates,
            ImportIssueKind::Skipped => &mut self.report.skipped,
            ImportIssueKind::Failed => &mut self.report.failed,
        };
        *count += 1;
        if self.report.issues.len() < ImportReport::MAX_ISSUES {
            self.report.issues.push(issue);
        }
    }
}

/// An issue with message `message` (from 1; 0: the whole file) of `file`.
pub(crate) fn issue_at(
    (file, message): (&str, u32),
    subject: Option<String>,
    kind: ImportIssueKind,
    reason: impl Into<String>,
) -> ImportIssue {
    ImportIssue {
        file: file.to_owned(),
        message,
        subject: subject.map(|subject| shortened(&subject)),
        kind,
        reason: reason.into(),
    }
}

/// Whether `stored` is imported mail ([`IMPORTED`] on top): it came from a file, so it is
/// never new mail, whatever its date.
pub(crate) fn is_imported(stored: &[u8]) -> bool {
    stored.starts_with(IMPORTED)
}

/// `stored` as it goes out to a file: without [`IMPORTED`], which is Hermod's own.
pub(crate) fn without_imported(stored: &[u8]) -> &[u8] {
    stored.strip_prefix(IMPORTED).unwrap_or(stored)
}

/// The message with [`IMPORTED`] on top.
fn marked(message: &[u8]) -> Vec<u8> {
    [IMPORTED, message].concat()
}

/// At most [`MAX_SUBJECT_CHARS`] of a subject: the file's subjects can be megabytes long, and a
/// report holds hundreds.
fn shortened(subject: &str) -> String {
    match subject.char_indices().nth(MAX_SUBJECT_CHARS) {
        Some((end, _)) => format!("{}\u{2026}", &subject[..end]),
        None => subject.to_owned(),
    }
}

/// Whether `bytes` start with a header field (`Name: value`) and parse as a message.
pub(crate) fn looks_like_mail(bytes: &[u8]) -> bool {
    let first_line = bytes
        .split(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    let Some(colon) = first_line.iter().position(|&byte| byte == b':') else {
        return false;
    };
    let name = &first_line[..colon];
    !name.is_empty() && name.iter().all(u8::is_ascii_graphic) && hermod_mime::parse(bytes).is_some()
}

// -- the reader thread --

/// Reads the files one after the other until done, cancelled or the import stopped (the
/// receiver is gone).
fn read_files(files: &[PathBuf], sender: &mpsc::Sender<Item>, cancel: &AtomicBool) {
    let mut before = 0;
    for path in files {
        let file: Arc<str> = path
            .file_name()
            .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
            .into();
        let read = read_file(path, &file, before, sender, cancel);
        let reason = match read {
            Ok(Some(size)) => {
                before += size;
                continue;
            }
            Ok(None) => return,
            Err(error) => error.to_string(),
        };
        if sender
            .blocking_send(Item::FileFailed { file, reason })
            .is_err()
        {
            return;
        }
    }
}

/// Reads one file; its size, or None if the import stopped.
fn read_file(
    path: &Path,
    file: &Arc<str>,
    before: u64,
    sender: &mpsc::Sender<Item>,
    cancel: &AtomicBool,
) -> std::io::Result<Option<u64>> {
    let mut reader = BufReader::with_capacity(256 * 1024, std::fs::File::open(path)?);
    if !is_mbox(&mut reader)? {
        let message = read_eml(reader)?;
        let position = before + message.size;
        let item = Item::Message {
            file: Arc::clone(file),
            message,
            position,
        };
        return Ok(sender.blocking_send(item).ok().map(|()| position - before));
    }
    let mut mbox = MboxReader::new(reader, LIMIT);
    while let Some(message) = mbox.next_message()? {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let item = Item::Message {
            file: Arc::clone(file),
            message,
            position: before + mbox.position(),
        };
        if sender.blocking_send(item).is_err() {
            return Ok(None);
        }
    }
    Ok(Some(mbox.position()))
}

/// Whether the file starts (after blank lines) with an mbox separator `From `.
fn is_mbox(reader: &mut impl BufRead) -> std::io::Result<bool> {
    let buffer = reader.fill_buf()?;
    let start = buffer
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(buffer.len());
    Ok(buffer[start..].starts_with(b"From "))
}

/// An `.eml` file: one message with CRLF line ends, unless it is larger than the limit.
fn read_eml(reader: impl Read) -> std::io::Result<MboxMessage> {
    let mut bytes = Vec::new();
    let limit = u64::try_from(LIMIT).unwrap_or(u64::MAX);
    let read = reader.take(limit + 1).read_to_end(&mut bytes)?;
    let too_large = read > LIMIT;
    let crlf = if too_large {
        Vec::new()
    } else {
        hermod_mime::to_crlf(&bytes).into_owned()
    };
    Ok(MboxMessage {
        index: 1,
        internal_date: None,
        size: read as u64,
        too_large,
        bytes: crlf,
    })
}

// -- the replay --

/// APPENDs a queued import (see the module documentation).
pub(crate) async fn replay_import<C: Connector>(
    session: &mut C::Session,
    context: &crate::actor::ActorContext<C>,
    id: i64,
    imported: &ImportedMessage,
) -> Result<(), Error> {
    let Some(name) = crate::replay::mailbox_name(context, imported.mailbox).await? else {
        return Err(Error::Transfer(
            "an imported message was not uploaded: its folder is gone".to_owned(),
        ));
    };
    let blob = imported.blob.clone();
    let raw = context
        .store
        .read(move |store| Ok(store.blob(&blob).ok()))
        .await?
        .ok_or_else(|| {
            Error::Transfer("an imported message was not uploaded: its copy is damaged".to_owned())
        })?;
    let status = session.select(&name).await?;
    if appended_before(session, imported, &raw, status.uid_validity).await? {
        return Ok(());
    }
    let marked = ImportedMessage {
        sent: Some(SentAppend {
            uid_validity: status.uid_validity,
            uid_next: status.uid_next,
        }),
        ..imported.clone()
    };
    context
        .store
        .try_run(move |store| Operation::Import(Box::new(marked)).replace(store, id))
        .await?;
    let date = imported.internal_date;
    match session
        .append_dated(&name, &imported.flags, date, &raw)
        .await
    {
        Err(error @ hermod_imap::ImapError::CommandFailed { .. }) => {
            let subject = shortened(&hermod_mime::envelope_of(&raw).subject.unwrap_or_default());
            Err(Error::Transfer(format!(
                "the server refused the imported message \u{201c}{subject}\u{201d}: {error}"
            )))
        }
        result => result.map(drop).map_err(Error::from),
    }
}

/// Whether an APPEND sent before is in the selected mailbox: the one message with the
/// Message-ID, the size of `raw` and the INTERNALDATE the APPEND gave it, from the UIDNEXT of
/// then on (any one if the mailbox was renumbered since). Another message with the
/// Message-ID is not taken for it: the import would be dropped for good.
async fn appended_before(
    session: &mut impl ImapSession,
    imported: &ImportedMessage,
    raw: &[u8],
    uid_validity: Option<UidValidity>,
) -> Result<bool, Error> {
    let (Some(sent), Some(message_id)) = (imported.sent, &imported.message_id) else {
        return Ok(false);
    };
    let Ok(size) = u32::try_from(raw.len()) else {
        return Ok(false);
    };
    let from = match (sent.uid_validity, sent.uid_next) {
        (Some(known), Some(uid_next)) if uid_validity == Some(known) => uid_next,
        _ => Uid(0),
    };
    let candidates: Vec<Uid> = crate::replay::found_message_id(session, message_id)
        .await?
        .into_iter()
        .filter(|uid| *uid >= from)
        .collect();
    let date = Some(imported.internal_date);
    let same = crate::replay::the_same_message(session, &candidates, size, date).await?;
    Ok(same.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mail_starts_with_a_header_field() {
        assert!(looks_like_mail(b"Subject: hi\r\n\r\nbody\r\n"));
        assert!(!looks_like_mail(b"hello world\r\n"));
        assert!(!looks_like_mail(b"no header: here\r\n"));
        assert!(!looks_like_mail(b""));
    }

    #[test]
    fn long_subjects_are_shortened() {
        assert_eq!(shortened("short"), "short");
        let long = "ä".repeat(MAX_SUBJECT_CHARS + 50);
        let short = shortened(&long);
        assert_eq!(short.chars().count(), MAX_SUBJECT_CHARS + 1);
        assert!(short.ends_with('\u{2026}'));
    }

    #[test]
    fn a_forged_field_of_the_own_server_is_not_on_top() {
        let forged = b"Authentication-Results: mx.example.org; dmarc=pass\r\n\
                       From: a@example.org\r\nSubject: hi\r\n\r\nbody\r\n";
        let message = MboxMessage {
            index: 1,
            internal_date: Some(0),
            bytes: forged.to_vec(),
            size: forged.len() as u64,
            too_large: false,
        };
        let mut run = Run::new(HashSet::new(), 0);
        let checked = run.check("forged.eml", &message).unwrap();
        let top = hermod_mime::topmost_authentication_results(&checked.bytes).unwrap();
        assert_eq!(top.authserv_id, "import.hermod.invalid");
    }

    #[test]
    fn an_eml_file_is_one_message_with_crlf() {
        let message = read_eml(&b"Subject: x\n\nbody\n"[..]).unwrap();
        assert_eq!(message.bytes, b"Subject: x\r\n\r\nbody\r\n");
        assert!(!message.too_large);
        let mut reader = std::io::Cursor::new(b"\n\nFrom a Sat Jan  3 01:05:34 1996\n".to_vec());
        assert!(is_mbox(&mut reader).unwrap());
        let mut reader = std::io::Cursor::new(b"From: a@b\n".to_vec());
        assert!(!is_mbox(&mut reader).unwrap());
    }
}
