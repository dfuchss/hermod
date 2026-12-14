//! Importing a tree of `.eml` files (as `MailStore` Home exports a mailbox) into the local folders
//! of a POP3 account, and exporting a folder with the folders inside it as such a tree.
//!
//! Import: every directory becomes a local folder of the account, nested as the directories
//! are (a folder may hold mail and folders at once); every `.eml` file in it is one message,
//! marked read and listed by its `Date` (the file's modification time without one). The picked
//! directory itself becomes a folder at the top of the account or inside a chosen folder; a
//! folder of the same name there is used, so a second run fills the same folders.
//!
//! - A reader thread walks the tree (never following links) and reads, checks and indexes one
//!   file at a time, handing the prepared messages over a short channel: memory holds a few
//!   dozen messages, never the tree. Before that, a first walk only adds up the sizes of the
//!   files, for the progress in bytes.
//! - The messages are stored in batches ([`BATCH_MESSAGES`]): the blobs synced, then one
//!   transaction synced (POP3 mail exists nowhere else). The UI reads on connections of its
//!   own, so it never waits for a batch.
//! - Duplicates: a message is left out if its account holds the same mail anywhere (any folder,
//!   downloaded or imported earlier, also by an import that was cancelled or broke off), or this
//!   import had it before. The same mail is the same bytes once the line ends are CRLF and
//!   Hermod's [`IMPORTED`] field is set aside; since the `Message-ID` is part of those bytes,
//!   this is the same Message-ID and the same content, and the content alone without one. The
//!   store finds it by the blob index ([`hermod_store::NewLocalMail::known_as`]): the hash of
//!   the message as it would be stored, and of its bytes as POP3 would have stored them (CRLF,
//!   and LF). So a run that was cancelled or crashed is resumed by running it again.
//! - A file that is not mail, too large, or that the parser cannot read is left out and
//!   listed; the import goes on.
//!
//! Export: the folder becomes a directory named after it, each folder inside it a directory
//! inside that, and each message an `.eml` file of the bytes as stored (encrypted mail stays
//! encrypted) whose modification time is the message's date. It is written into a hidden
//! directory first and renamed into place at the end, so a cancelled or failed export leaves
//! nothing behind. Messages stored by their header only are left out and named, as in an mbox
//! export.

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::folders::{LOCAL_DELIMITER, local_folder_name, subtree};
use crate::import::{IMPORTED, LIMIT, Run, TransferControl, issue_at, looks_like_mail};
use crate::pop::LocalMessage;
use hermod_core::{AccountId, Flags, MailboxId};
use hermod_protocol::{ExportReport, ImportIssueKind, ImportReport, TransferProgress};
use hermod_store::NewLocalMail;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use walkdir::{DirEntry, WalkDir};

/// Messages stored in one transaction at most.
const BATCH_MESSAGES: usize = 200;

/// Bytes of messages stored in one transaction at most.
const BATCH_BYTES: usize = 16 * 1024 * 1024;

/// Items waiting for the store at most.
const CHANNEL: usize = 8;

/// The bytes of prepared messages held at once at most (waiting and in the batch), in KiB:
/// messages are up to [`LIMIT`] each, so a count alone would not bound the memory.
const BUDGET_KIB: usize = 64 * 1024;

/// The most one message takes of [`BUDGET_KIB`]: what a batch below [`BATCH_BYTES`] (16 MiB)
/// leaves free, so the reader never waits for room only a batch could make.
const MESSAGE_KIB: u32 = 48 * 1024;

/// The deepest directory an import reads (the tree's top is 0).
const MAX_DEPTH: usize = 64;

/// Messages read from the store at a time by an export.
const PAGE: usize = 200;

/// How often an export reports progress at most.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);

/// What the reader thread hands over, in the tree's order: a directory before what is in it.
enum Item {
    /// The size of all `.eml` files of the tree.
    Total(u64),
    /// A directory, numbered from 0 in this order; `parent` is the number of the one it is in
    /// (None: the picked directory).
    Folder { parent: Option<usize>, name: String },
    Mail {
        folder: usize,
        file: String,
        mail: Box<Prepared>,
        /// Bytes of all files handled so far.
        position: u64,
    },
    Issue {
        file: String,
        kind: ImportIssueKind,
        reason: String,
        position: u64,
    },
}

/// A message read, checked and indexed, to be stored.
struct Prepared {
    message: LocalMessage,
    /// The hashes the account would hold it under ([`NewLocalMail::known_as`]); the first is
    /// the hash of its bytes with CRLF line ends, without [`IMPORTED`]: the same mail.
    known_as: Vec<String>,
    size: usize,
    /// Its share of the memory budget, given back when it is stored or dropped.
    #[expect(dead_code, reason = "held, never read: dropping it gives the room back")]
    budget: Option<OwnedSemaphorePermit>,
}

/// The memory budget of an import ([`BUDGET_KIB`]), which the reader thread waits for.
#[derive(Clone)]
struct Budget {
    permits: Arc<Semaphore>,
    runtime: tokio::runtime::Handle,
}

impl Budget {
    /// Waits for room for a message of `size` bytes; None once the import stopped.
    fn take(&self, size: usize) -> Option<OwnedSemaphorePermit> {
        let kib = u32::try_from(size / 1024 + 1).map_or(MESSAGE_KIB, |kib| kib.min(MESSAGE_KIB));
        self.runtime
            .block_on(Arc::clone(&self.permits).acquire_many_owned(kib))
            .ok()
    }
}

/// A message waiting for its batch.
struct Pending {
    mailbox: MailboxId,
    file: String,
    mail: Box<Prepared>,
}

impl<C: Connector> Engine<C> {
    /// Imports the `.eml` tree in the directory `root` into the POP3 account `account`: the
    /// directory becomes a folder inside `parent` (None: at the top), see the module
    /// documentation. Store failures stop it; problems with single files are in the report.
    /// What was imported stays when it is cancelled, and a second run adds only the rest.
    pub async fn import_eml_tree(
        &self,
        account: &AccountId,
        parent: Option<MailboxId>,
        root: PathBuf,
        control: TransferControl,
    ) -> Result<ImportReport, Error> {
        if self.account(account)?.pop3().is_none() {
            return Err(Error::Transfer(
                "a folder tree is imported into a POP3 account only, whose folders are on \
                 this computer"
                    .to_owned(),
            ));
        }
        if !root.is_dir() {
            return Err(Error::Transfer(format!(
                "{} is not a folder",
                root.display()
            )));
        }
        let (names, parent_name) = self.tree_target(account, parent).await?;
        let (sender, mut receiver) = mpsc::channel(CHANNEL);
        let cancel = Arc::clone(&control.cancel);
        let budget = Budget {
            permits: Arc::new(Semaphore::new(BUDGET_KIB)),
            runtime: tokio::runtime::Handle::current(),
        };
        let permits = Arc::clone(&budget.permits);
        let reading =
            tokio::task::spawn_blocking(move || read_tree(&root, &sender, &cancel, &budget));
        let mut tree = TreeImport {
            account: account.clone(),
            run: Run::new(HashSet::new(), 0),
            names,
            parent_name,
            folders: Vec::new(),
            seen: HashSet::new(),
            pending: Vec::new(),
            pending_bytes: 0,
        };
        let mut result = Ok(());
        while let Some(item) = receiver.recv().await {
            result = self.import_tree_item(&mut tree, item).await;
            tree.run.tell(&control, false);
            if result.is_err() || control.cancelled() {
                break;
            }
        }
        drop(receiver);
        // A reader waiting for room stops.
        permits.close();
        let _ = reading.await;
        if result.is_ok() {
            result = self.store_pending(&mut tree).await;
        }
        if let Err(error) = result {
            // Batches stored before stay: the report says what they were.
            if tree.run.report.imported == 0 {
                return Err(error);
            }
            tree.run.report.error = Some(error.to_string());
        }
        tree.run.report.cancelled = control.cancelled();
        tree.run.tell(&control, true);
        Ok(tree.run.report)
    }

    /// The account's folders by name, and the name of the folder `parent` of the account.
    async fn tree_target(
        &self,
        account: &AccountId,
        parent: Option<MailboxId>,
    ) -> Result<(HashMap<String, MailboxId>, Option<String>), Error> {
        let id = account.clone();
        self.store
            .try_run(move |store| {
                let names: HashMap<String, MailboxId> = store
                    .mailboxes(&id)?
                    .into_iter()
                    .map(|mailbox| (mailbox.name, mailbox.id))
                    .collect();
                let parent_name = match parent {
                    None => None,
                    Some(parent) => match store.mailbox(parent)? {
                        Some((owner, name)) if owner == id => Some(name),
                        _ => return Err(Error::Folder("this folder no longer exists".to_owned())),
                    },
                };
                Ok((names, parent_name))
            })
            .await
    }

    async fn import_tree_item(&self, tree: &mut TreeImport, item: Item) -> Result<(), Error> {
        match item {
            Item::Total(total) => tree.run.progress.total = total,
            Item::Folder { parent, name } => self.tree_folder(tree, parent, &name).await?,
            Item::Mail {
                folder,
                file,
                mail,
                position,
            } => {
                tree.run.position = position;
                tree.run.progress.messages += 1;
                let Some((mailbox, _)) = tree.folders.get(folder) else {
                    return Err(Error::Transfer(
                        "the import lost track of its folders".to_owned(),
                    ));
                };
                let mailbox = *mailbox;
                self.tree_mail(tree, mailbox, file, mail).await?;
            }
            Item::Issue {
                file,
                kind,
                reason,
                position,
            } => {
                tree.run.position = position;
                if kind != ImportIssueKind::Skipped {
                    tree.run.progress.messages += 1;
                }
                tree.run
                    .issue(issue_at((file.as_str(), 0), None, kind, reason));
            }
        }
        Ok(())
    }

    /// Finds or creates the folder of a directory (`parent`: the number of the one it is in).
    async fn tree_folder(
        &self,
        tree: &mut TreeImport,
        parent: Option<usize>,
        name: &str,
    ) -> Result<(), Error> {
        let parent_name = match parent {
            Some(parent) => tree.folders.get(parent).map(|(_, name)| name.clone()),
            None => tree.parent_name.clone(),
        };
        let full = local_folder_name(parent_name.as_deref(), name);
        let mailbox = if let Some(mailbox) = tree.names.get(&full) {
            *mailbox
        } else {
            let (account, name) = (tree.account.clone(), full.clone());
            let created = self
                .store
                .run(move |store| store.create_mailbox(&account, &name, Some(LOCAL_DELIMITER)))
                .await?;
            tree.names.insert(full.clone(), created);
            tree.run.report.folders += 1;
            created
        };
        tree.folders.push((mailbox, full));
        Ok(())
    }

    /// Queues a mail for its batch unless this import had it; stores a full batch.
    async fn tree_mail(
        &self,
        tree: &mut TreeImport,
        mailbox: MailboxId,
        file: String,
        mail: Box<Prepared>,
    ) -> Result<(), Error> {
        let key = mail.known_as.first().cloned().unwrap_or_default();
        if !tree.seen.insert(key) {
            let subject = mail.message.subject();
            let reason = "this import has the same mail already";
            tree.run.issue(issue_at(
                (file.as_str(), 0),
                subject,
                ImportIssueKind::Duplicate,
                reason,
            ));
            return Ok(());
        }
        tree.pending_bytes += mail.size;
        tree.pending.push(Pending {
            mailbox,
            file,
            mail,
        });
        if tree.pending.len() >= BATCH_MESSAGES || tree.pending_bytes >= BATCH_BYTES {
            self.store_pending(tree).await?;
        }
        Ok(())
    }

    /// Stores the waiting messages in one batch; those the account holds are duplicates.
    async fn store_pending(&self, tree: &mut TreeImport) -> Result<(), Error> {
        if tree.pending.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut tree.pending);
        tree.pending_bytes = 0;
        let account = tree.account.clone();
        let named: Vec<(String, Option<String>)> = pending
            .iter()
            .map(|waiting| (waiting.file.clone(), waiting.mail.message.subject()))
            .collect();
        let stored = self
            .store
            .run(move |store| {
                let mails: Vec<NewLocalMail<'_>> = pending
                    .iter()
                    .map(|waiting| NewLocalMail {
                        mailbox: waiting.mailbox,
                        message: waiting.mail.message.as_new_message(),
                        known_as: &waiting.mail.known_as,
                    })
                    .collect();
                store.insert_new_local_mail(&account, &mails)
            })
            .await?;
        for ((file, subject), id) in named.into_iter().zip(stored) {
            if id.is_some() {
                tree.run.report.imported += 1;
            } else {
                let reason = "the account has this mail already";
                tree.run.issue(issue_at(
                    (file.as_str(), 0),
                    subject,
                    ImportIssueKind::Duplicate,
                    reason,
                ));
            }
        }
        Ok(())
    }

    /// Writes `mailbox` and the folders inside it as an `.eml` tree into the directory
    /// `directory` (see the module documentation); progress counts messages.
    pub async fn export_eml_tree(
        &self,
        mailbox: MailboxId,
        directory: PathBuf,
        control: TransferControl,
    ) -> Result<ExportReport, Error> {
        let account = self.mailbox_owner(mailbox).await?;
        let local = self.account(&account)?.pop3().is_some();
        let mailboxes = self.visible_mailboxes(&account).await?;
        let tree = subtree(&mailboxes, mailbox, local).ok_or_else(|| Error::UnknownMailbox {
            account: account.to_string(),
            mailbox: format!("#{}", mailbox.0),
        })?;
        let progress = TransferProgress {
            total: tree.iter().map(|(folder, _)| folder.message_count).sum(),
            ..TransferProgress::default()
        };
        let target = directory.clone();
        let staging = blocking(move || staging_directory(&target)).await?;
        let mut places = Places::default();
        let mut export = TreeExport {
            control,
            progress,
            skipped: crate::export::Skipped::default(),
            told: Instant::now(),
        };
        for (folder, path) in &tree {
            let place = places.directory(staging.path(), path)?;
            if !self
                .export_tree_folder(&mut export, folder.id, &place)
                .await?
            {
                return Ok(ExportReport {
                    messages: export.progress.messages,
                    cancelled: true,
                    ..ExportReport::default()
                });
            }
        }
        let TreeExport {
            control,
            progress,
            skipped,
            ..
        } = export;
        let root_name = tree
            .first()
            .and_then(|(_, path)| path.first())
            .map_or_else(|| "Folder".to_owned(), |leaf| file_name_of(leaf));
        blocking(move || put_in_place(staging, &directory, &root_name)).await?;
        control.report(progress);
        Ok(ExportReport {
            messages: progress.messages,
            skipped: skipped.count,
            skipped_subjects: skipped.subjects,
            cancelled: false,
        })
    }

    /// Writes the messages of one folder into `place`; false if the export was cancelled.
    async fn export_tree_folder(
        &self,
        export: &mut TreeExport,
        mailbox: MailboxId,
        place: &Path,
    ) -> Result<bool, Error> {
        let mut number = 0_u32;
        let mut after = None;
        loop {
            let page = self
                .store
                .read(move |store| store.messages_to_export(mailbox, after, PAGE))
                .await?;
            let Some(last) = page.last() else {
                return Ok(true);
            };
            after = Some(last.id);
            for message in page {
                if export.control.cancelled() {
                    return Ok(false);
                }
                export.progress.done += 1;
                let Some(raw) = self.stored_whole(message.id).await? else {
                    export.skipped.add(message.subject);
                    continue;
                };
                number += 1;
                let file = place.join(format!("{number:06}.eml"));
                let date = message.internal_date;
                blocking(move || write_eml(&file, &raw, date)).await?;
                export.progress.messages += 1;
                if export.told.elapsed() >= PROGRESS_INTERVAL {
                    export.control.report(export.progress);
                    export.told = Instant::now();
                }
            }
        }
    }

    async fn mailbox_owner(&self, mailbox: MailboxId) -> Result<AccountId, Error> {
        self.store
            .read(move |store| store.mailbox(mailbox))
            .await?
            .map(|(account, _)| account)
            .ok_or_else(|| Error::UnknownMailbox {
                account: String::new(),
                mailbox: format!("#{}", mailbox.0),
            })
    }
}

/// The state of one tree export.
struct TreeExport {
    control: TransferControl,
    progress: TransferProgress,
    skipped: crate::export::Skipped,
    told: Instant,
}

/// The state of one tree import.
struct TreeImport {
    account: AccountId,
    run: Run,
    /// The account's folders by name, also those this import created.
    names: HashMap<String, MailboxId>,
    /// The folder the tree goes into; None: the top of the account.
    parent_name: Option<String>,
    /// The folder of each directory, by its number, with its name.
    folders: Vec<(MailboxId, String)>,
    /// The mail this import had, by its first hash.
    seen: HashSet<String>,
    pending: Vec<Pending>,
    pending_bytes: usize,
}

// -- the reader thread --

/// Walks the tree, first for its size, then for its files, until done, cancelled or the import
/// stopped (the receiver is gone).
fn read_tree(root: &Path, sender: &mpsc::Sender<Item>, cancel: &AtomicBool, budget: &Budget) {
    let total = walker(root)
        .into_iter()
        .take_while(|_| !cancel.load(Ordering::Relaxed))
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && is_eml(entry))
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum();
    if cancel.load(Ordering::Relaxed) || sender.blocking_send(Item::Total(total)).is_err() {
        return;
    }
    let mut folders: HashMap<PathBuf, usize> = HashMap::new();
    let mut position = 0;
    let mut entries = walker(root).into_iter();
    while let Some(entry) = entries.next() {
        if cancel.load(Ordering::Relaxed) || budget.permits.is_closed() {
            return;
        }
        let item = match entry {
            Err(error) => {
                let file = error.path().map_or_default(|path| relative(root, path));
                Item::Issue {
                    file,
                    kind: ImportIssueKind::Failed,
                    reason: format!("could not be read: {}", io_reason(&error)),
                    position,
                }
            }
            Ok(entry) if entry.depth() > MAX_DEPTH => {
                if entry.file_type().is_dir() {
                    entries.skip_current_dir();
                }
                Item::Issue {
                    file: relative(root, entry.path()),
                    kind: ImportIssueKind::Failed,
                    reason: format!("more than {MAX_DEPTH} folders deep"),
                    position,
                }
            }
            Ok(entry) => match tree_item(root, &entry, &mut folders, (&mut position, budget)) {
                Some(item) => item,
                None => continue,
            },
        };
        if sender.blocking_send(item).is_err() {
            return;
        }
    }
}

/// The walk of a tree: links are not followed; in each directory its files come first, then
/// its directories, each by name.
fn walker(root: &Path) -> WalkDir {
    WalkDir::new(root)
        .follow_links(false)
        .max_depth(MAX_DEPTH + 1)
        .sort_by(|a, b| {
            let directory = |entry: &DirEntry| entry.file_type().is_dir();
            (directory(a), a.file_name()).cmp(&(directory(b), b.file_name()))
        })
}

/// What one entry of the tree is for the import; None for one that is passed by silently.
fn tree_item(
    root: &Path,
    entry: &DirEntry,
    folders: &mut HashMap<PathBuf, usize>,
    (position, budget): (&mut u64, &Budget),
) -> Option<Item> {
    let file = relative(root, entry.path());
    let kind = entry.file_type();
    if kind.is_dir() {
        return Some(folder_item(entry, folders));
    }
    let name = entry.file_name().to_string_lossy();
    if name.starts_with('.')
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
    {
        return None;
    }
    let skipped = |reason: &str| Item::Issue {
        file: file.clone(),
        kind: ImportIssueKind::Skipped,
        reason: reason.to_owned(),
        position: *position,
    };
    if kind.is_symlink() {
        return Some(skipped("a link; links are not followed"));
    }
    if !kind.is_file() || !is_eml(entry) {
        return Some(skipped("not an .eml file"));
    }
    let Some(folder) = entry
        .path()
        .parent()
        .and_then(|parent| folders.get(parent))
        .copied()
    else {
        return Some(skipped("outside the picked folder"));
    };
    let metadata = entry.metadata().ok();
    *position += metadata.as_ref().map_or(0, std::fs::Metadata::len);
    Some(
        match prepare(entry.path(), modified_at(metadata.as_ref())) {
            Ok(mut mail) => {
                mail.budget = Some(budget.take(mail.size)?);
                Item::Mail {
                    folder,
                    file,
                    mail: Box::new(mail),
                    position: *position,
                }
            }
            Err(reason) => Item::Issue {
                file,
                kind: ImportIssueKind::Failed,
                reason,
                position: *position,
            },
        },
    )
}

/// A directory, numbered in the order they come.
fn folder_item(entry: &DirEntry, folders: &mut HashMap<PathBuf, usize>) -> Item {
    let parent = if entry.depth() == 0 {
        None
    } else {
        entry
            .path()
            .parent()
            .and_then(|parent| folders.get(parent))
            .copied()
    };
    let number = folders.len();
    folders.insert(entry.path().to_owned(), number);
    let name = entry.file_name().to_string_lossy().into_owned();
    Item::Folder { parent, name }
}

/// A file's modification time in Unix seconds; now if unknown.
fn modified_at(metadata: Option<&std::fs::Metadata>) -> i64 {
    metadata
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(SystemTime::UNIX_EPOCH).ok())
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .unwrap_or_else(crate::sync::unix_now)
}

fn is_eml(entry: &DirEntry) -> bool {
    Path::new(entry.file_name())
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("eml"))
}

/// The path of `path` inside the tree, with `/` between its parts.
fn relative(root: &Path, path: &Path) -> String {
    let inside = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<String> = inside
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() {
        root.file_name()
            .map_or_default(|name| name.to_string_lossy().into_owned())
    } else {
        parts.join("/")
    }
}

fn io_reason(error: &walkdir::Error) -> String {
    error
        .io_error()
        .map_or_else(|| error.to_string(), ToString::to_string)
}

/// Reads, checks and indexes one `.eml` file (dated `modified` without a `Date`); else why not.
fn prepare(path: &Path, modified: i64) -> Result<Prepared, String> {
    let mut bytes = Vec::new();
    let limit = u64::try_from(LIMIT).unwrap_or(u64::MAX);
    std::fs::File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("could not be read: {error}"))?;
    if bytes.len() > LIMIT {
        return Err(format!(
            "larger than {} MB, the most Hermod stores of one message",
            LIMIT / 1_000_000
        ));
    }
    let crlf = hermod_mime::to_crlf(&bytes);
    // A message Hermod exported after importing it has the field already.
    let content = crlf.strip_prefix(IMPORTED).unwrap_or(&crlf[..]);
    if !looks_like_mail(content) {
        return Err("not a mail message (no header fields)".to_owned());
    }
    let stored = [IMPORTED, content].concat();
    let known_as = vec![
        hermod_store::blob_hash(content),
        hermod_store::blob_hash(&stored),
        hermod_store::blob_hash(&to_lf(content)),
    ];
    let size = stored.len();
    let seen: Flags = ["\\Seen"].into_iter().collect();
    // Hermod's parsers expect any input, but a panic on one odd file must not end the import.
    let message = std::panic::catch_unwind(move || LocalMessage::new(stored, seen, modified))
        .map_err(|_| "could not be read as mail".to_owned())?;
    Ok(Prepared {
        message,
        known_as,
        size,
        budget: None,
    })
}

/// The bytes with LF line ends.
fn to_lf(crlf: &[u8]) -> Vec<u8> {
    let mut lf = Vec::with_capacity(crlf.len());
    let mut rest = crlf;
    while let Some(at) = rest.windows(2).position(|pair| pair == b"\r\n") {
        lf.extend_from_slice(&rest[..at]);
        lf.push(b'\n');
        rest = &rest[at + 2..];
    }
    lf.extend_from_slice(rest);
    lf
}

// -- writing the export --

/// The directories of an export so far, by their folder's path.
#[derive(Default)]
struct Places {
    made: HashMap<Vec<String>, PathBuf>,
    /// The names taken in each directory, in lower case (file systems that ignore case).
    taken: HashMap<PathBuf, HashSet<String>>,
}

impl Places {
    /// The directory of the folder `path` below `staging` (the root is `staging` itself),
    /// made with those it is in.
    fn directory(&mut self, staging: &Path, path: &[String]) -> Result<PathBuf, Error> {
        if path.len() <= 1 {
            return Ok(staging.to_owned());
        }
        if let Some(made) = self.made.get(path) {
            return Ok(made.clone());
        }
        let Some((leaf, outer)) = path.split_last() else {
            return Ok(staging.to_owned());
        };
        let parent = self.directory(staging, outer)?;
        let taken = self.taken.entry(parent.clone()).or_default();
        let base = file_name_of(leaf);
        let mut name = base.clone();
        let mut number = 1;
        while !taken.insert(name.to_lowercase()) {
            number += 1;
            name = format!("{base} ({number})");
        }
        let made = parent.join(name);
        private_dir(&made).map_err(|error| cannot_write(&made, &error))?;
        self.made.insert(path.to_vec(), made.clone());
        Ok(made)
    }
}

/// A folder's name as a file name on every system: what a file name cannot hold becomes `_`,
/// and a name Windows reserves gets one in front.
fn file_name_of(folder: &str) -> String {
    let cleaned: String = folder
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other if other.is_control() => '_',
            other => other,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed.starts_with('.') {
        return format!("_{trimmed}");
    }
    // Message files are `.eml`: a folder's directory never looks like one.
    if trimmed.to_ascii_lowercase().ends_with(".eml") {
        return format!("{trimmed}_");
    }
    let upper = trimmed.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or_default();
    let reserved = matches!(stem, "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

/// A new hidden directory in `directory` to write an export into, removed when dropped.
fn staging_directory(directory: &Path) -> Result<tempfile::TempDir, Error> {
    tempfile::Builder::new()
        .prefix(".hermod-export-")
        .tempdir_in(directory)
        .map_err(|error| cannot_write(directory, &error))
}

/// Renames the written export to `name` in `directory` (with a number if that is taken).
fn put_in_place(staging: tempfile::TempDir, directory: &Path, name: &str) -> Result<(), Error> {
    let final_path = free_path(directory, name);
    let kept = staging.keep();
    std::fs::rename(&kept, &final_path).map_err(|error| {
        let _ = std::fs::remove_dir_all(&kept);
        cannot_write(&final_path, &error)
    })
}

/// `directory/name`, or `directory/name (2)` and so on if that is taken.
fn free_path(directory: &Path, name: &str) -> PathBuf {
    let mut path = directory.join(name);
    let mut number = 1;
    while path.symlink_metadata().is_ok() {
        number += 1;
        path = directory.join(format!("{name} ({number})"));
    }
    path
}

/// A new directory readable by the user only.
fn private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    std::fs::create_dir(path)
}

/// Writes a new file of `raw` (mode 0600), dated `date` (Unix seconds).
fn write_eml(path: &Path, raw: &[u8], date: i64) -> Result<(), Error> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| cannot_write(path, &error))?;
    file.write_all(raw)
        .map_err(|error| cannot_write(path, &error))?;
    if let Ok(seconds) = u64::try_from(date) {
        let _ = file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    }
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
    fn folder_names_become_file_names_everywhere() {
        assert_eq!(file_name_of("Projects"), "Projects");
        assert_eq!(file_name_of("a/b:c?"), "a_b_c_");
        assert_eq!(file_name_of("CON"), "_CON");
        assert_eq!(file_name_of("com1.txt"), "_com1.txt");
        assert_eq!(file_name_of("Notes. "), "Notes");
        assert_eq!(file_name_of(".hidden"), "_.hidden");
        assert_eq!(file_name_of(""), "_");
        assert_eq!(file_name_of("000001.EML"), "000001.EML_");
    }

    #[test]
    fn directories_become_local_folder_names() {
        assert_eq!(local_folder_name(None, "inbox"), "INBOX");
        assert_eq!(local_folder_name(Some("INBOX"), "Inbox"), "INBOX/Inbox");
        assert_eq!(local_folder_name(None, " a/b%c* "), "a_b_c_");
        let encoded = local_folder_name(Some("A"), "Grüße");
        assert_eq!(hermod_imap::display_mailbox_name(&encoded), "A/Grüße");
        assert!(encoded.is_ascii());
        assert_eq!(local_folder_name(None, ""), "_");
    }

    #[test]
    fn line_ends_become_lf() {
        assert_eq!(to_lf(b"a\r\nb\r\n\r\nc"), b"a\nb\n\nc");
        assert_eq!(to_lf(b"no end"), b"no end");
    }

    #[test]
    fn export_directories_do_not_collide() {
        let directory = tempfile::tempdir().unwrap();
        let mut places = Places::default();
        let root = directory.path();
        let path = |parts: &[&str]| -> Vec<String> {
            parts.iter().map(|part| (*part).to_owned()).collect()
        };
        assert_eq!(places.directory(root, &path(&["Top"])).unwrap(), root);
        let first = places.directory(root, &path(&["Top", "a:b"])).unwrap();
        let second = places.directory(root, &path(&["Top", "A_B"])).unwrap();
        assert_eq!(first, root.join("a_b"));
        assert_eq!(second, root.join("A_B (2)"));
        let inner = places.directory(root, &path(&["Top", "a:b", "x"])).unwrap();
        assert_eq!(inner, root.join("a_b").join("x"));
        assert!(inner.is_dir());
        let outer = root.join("a_b");
        assert_eq!(free_path(&outer, "x"), outer.join("x (2)"));
    }
}
