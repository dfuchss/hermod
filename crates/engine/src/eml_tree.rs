//! Importing a tree of `.eml` files (as `MailStore` Home exports a mailbox) into the local folders
//! of a POP3 account, and exporting a folder with the folders inside it as such a tree.
//!
//! Import: every directory becomes a local folder of the account, nested as the directories
//! are (a folder may hold mail and folders at once); every `.eml` file in it is one message,
//! marked read and listed by its `Date`; without a usable one by `MailStore`'s
//! `X-MailStore-Date`, else the date of its topmost `Received` field, else the file's
//! modification time ([`undated_date`]: a fresh export's files are all of today). The picked
//! directory itself becomes a folder at the top of the account or inside a chosen folder; a
//! folder of the same name there is used, so a second run fills the same folders. A directory
//! `X.sbd` (as Thunderbird keeps the folders inside `X`) is the folder `X`.
//!
//! A whole mailbox (as Thunderbird or `MailStore` export one) is merged instead: imported at the
//! top of the account (no chosen folder), a picked directory that directly holds an `Inbox`
//! directory ([`Known::Inbox`] names it, also localized) becomes no folder of its own. Its
//! `Inbox` (and mail directly in it) goes into the account's Inbox, the folders inside that
//! below the Inbox; its Sent, Drafts, Trash, Junk and Archive directories (by the names of
//! [`known`]) into the account's folders of that role when it has one, else into a folder of
//! their own name at the top; every other directory into a folder at the top. A tree imported
//! into a chosen folder is never merged: the user put it there.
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
//! - A copy kept by another mail program is the same mail as the one Hermod downloaded when it
//!   differs only in what that program adds ([`client_copies`]): Thunderbird's own header
//!   fields (`X-Mozilla-Status`, `X-Mozilla-Status2`, `X-Mozilla-Keys`, also `X-Account-Key`
//!   and `X-UIDL`) and its `>From ` escapes in the body. Those forms are only looked up, never
//!   stored: an imported message keeps its bytes.
//! - A copy exported by `MailStore` (also of mail Thunderbird kept) has more fields added and
//!   its body encoded anew, so its bytes match no form of the stored mail. It is the same mail
//!   as a message of the account with the same non-empty Message-ID when it has every header
//!   field of that message with the same value ([`has_fields_of`]: unfolded values, names in
//!   any case, each name's fields in order); the fields programs add are set aside on both
//!   sides ([`added_field`]: `X-Mozilla-*`, `X-Account-Key`, `X-UIDL`, `X-MailStore-*` and
//!   Hermod's [`IMPORTED`]), the bodies are not compared. The account's Message-IDs are read
//!   once per run; only a message whose Message-ID has stored messages reads their header.
//!   The same Message-ID with any other value of a field both have (`Subject`, `Date`, ...)
//!   is other mail. Within one run, two files with the same Message-ID are the same mail when
//!   their fields, the added ones set aside on both, and their bodies are the same
//!   ([`same_mail_key`]: one export encodes a mail the same way each time, so this finds the
//!   same mail exported into two folders); otherwise both are imported.
//! - An mbox envelope line (`From ` and a date) at the top of a file is not part of the
//!   message and is left out.
//! - A file that is not mail, too large, or that the parser cannot read is left out and
//!   listed; the import goes on.
//!
//! Export: the folder becomes a directory named after it, each folder inside it a directory
//! inside that, and each message an `.eml` file of the bytes as stored, without Hermod's
//! [`IMPORTED`] (encrypted mail stays encrypted), whose modification time is the message's
//! date. It is written into a hidden directory first and renamed into place at the end, so a
//! cancelled or failed export leaves nothing behind. Messages stored by their header only are
//! left out and named, as in an mbox export.

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::folders::{LOCAL_DELIMITER, local_folder_name, subtree};
use crate::import::{
    IMPORTED, LIMIT, Run, TransferControl, issue_at, looks_like_mail, without_imported,
};
use crate::operations::MailboxRole;
use crate::pop::LocalMessage;
use hermod_core::{AccountId, Flags, MailboxId};
use hermod_mime::mail_parser::DateTime;
use hermod_protocol::{ExportReport, ImportIssueKind, ImportReport, TransferProgress};
use hermod_store::NewLocalMail;
use std::collections::{BTreeMap, HashMap, HashSet};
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
    /// Its Message-ID (without angle brackets), if it has a non-empty one.
    message_id: Option<String>,
    /// Its header fields as [`compared_fields`] gives them; empty without a Message-ID.
    fields: Vec<Field>,
    /// The key of the same mail within one import ([`same_mail_key`]); None without a
    /// Message-ID.
    same_mail: Option<String>,
    size: usize,
    /// Its share of the memory budget, given back when it is stored or dropped.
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

/// The reader thread of an import ([`read_tree`]) and its memory budget.
struct TreeReader {
    permits: Arc<Semaphore>,
    reading: tokio::task::JoinHandle<()>,
}

impl TreeReader {
    /// Starts reading the tree `root`; the items arrive on the receiver.
    fn start(root: PathBuf, control: &TransferControl) -> (mpsc::Receiver<Item>, Self) {
        let (sender, receiver) = mpsc::channel(CHANNEL);
        let cancel = Arc::clone(&control.cancel);
        let budget = Budget {
            permits: Arc::new(Semaphore::new(BUDGET_KIB)),
            runtime: tokio::runtime::Handle::current(),
        };
        let permits = Arc::clone(&budget.permits);
        let reading =
            tokio::task::spawn_blocking(move || read_tree(&root, &sender, &cancel, &budget));
        (receiver, Self { permits, reading })
    }

    /// Waits for the reader to end, once its receiver is dropped: a reader waiting for room
    /// stops.
    async fn stop(self) {
        self.permits.close();
        let _ = self.reading.await;
    }
}

/// The report of an import that ended with `result` (batches stored before an error stay:
/// the report says what they were; an error before any is the result).
fn finish_tree_import(
    mut tree: TreeImport,
    result: Result<(), Error>,
    control: &TransferControl,
) -> Result<ImportReport, Error> {
    if let Err(error) = result {
        if tree.run.report.imported == 0 {
            return Err(error);
        }
        tree.run.report.error = Some(error.to_string());
    }
    tree.run.report.cancelled = control.cancelled();
    tree.run.tell(control, true);
    Ok(tree.run.report)
}

/// A message waiting for its batch.
struct Pending {
    mailbox: MailboxId,
    file: String,
    mail: Box<Prepared>,
}

impl<C: Connector> Engine<C> {
    /// Imports the `.eml` tree in the directory `root` into the POP3 account `account`: the
    /// directory becomes a folder inside `parent` (None: at the top, where a whole mailbox
    /// merges into the account's folders instead), see the module documentation. Store
    /// failures stop it; problems with single files are in the report. What was imported stays
    /// when it is cancelled, and a second run adds only the rest.
    pub async fn import_eml_tree(
        &self,
        account: &AccountId,
        parent: Option<MailboxId>,
        root: PathBuf,
        control: TransferControl,
    ) -> Result<ImportReport, Error> {
        let mut tree = self.tree_import(account, parent, &root).await?;
        let (mut receiver, reader) = TreeReader::start(root, &control);
        let mut result = Ok(());
        while let Some(item) = receiver.recv().await {
            result = self.import_tree_item(&mut tree, item).await;
            tree.run.tell(&control, false);
            if result.is_err() || control.cancelled() {
                break;
            }
        }
        drop(receiver);
        reader.stop().await;
        if result.is_ok() {
            result = self.store_pending(&mut tree).await;
        }
        finish_tree_import(tree, result, &control)
    }

    /// The state of a new import of the tree `root` into `account` (see
    /// [`Engine::import_eml_tree`]), once the account takes it and `root` is a directory.
    async fn tree_import(
        &self,
        account: &AccountId,
        parent: Option<MailboxId>,
        root: &Path,
    ) -> Result<TreeImport, Error> {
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
        let merge = if parent.is_none() {
            let picked = root.to_owned();
            blocking(move || Ok(is_whole_mailbox(&picked))).await?
        } else {
            false
        };
        let (names, parent_name, roles) = self.tree_target(account, parent, merge).await?;
        let id = account.clone();
        let by_message_id = self
            .store
            .read(move |store| store.blobs_by_message_id(&id))
            .await?;
        let mut run = Run::new(HashSet::new(), 0);
        run.report.merged = merge;
        Ok(TreeImport {
            account: account.clone(),
            run,
            names,
            parent_name,
            merge: merge.then_some(roles),
            folders: Vec::new(),
            seen: HashSet::new(),
            seen_headers: HashSet::new(),
            by_message_id,
            pending: Vec::new(),
            pending_bytes: 0,
        })
    }

    /// The account's folders by name, the name of the folder `parent` of the account, and for
    /// a `merge` the names of the account's folders of each role (made first if it has none:
    /// an account that was never fetched).
    async fn tree_target(
        &self,
        account: &AccountId,
        parent: Option<MailboxId>,
        merge: bool,
    ) -> Result<(HashMap<String, MailboxId>, Option<String>, Roles), Error> {
        let id = account.clone();
        self.store
            .try_run(move |store| {
                let mut roles = Vec::new();
                if merge {
                    crate::pop::create_local_mailboxes(store, &id)?;
                    for role in ROLES {
                        if let Some(mailbox) = role.find(store, &id)? {
                            roles.push((role, mailbox.name));
                        }
                    }
                }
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
                Ok((names, parent_name, roles))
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
        let name = folder_of_sbd(name);
        let full = match (parent, &tree.merge) {
            // A whole mailbox: the picked directory is the Inbox, those in it the account's.
            (None, Some(_)) => "INBOX".to_owned(),
            (Some(0), Some(roles)) => merged_folder_name(roles, name),
            (Some(parent), _) => {
                let parent_name = tree.folders.get(parent).map(|(_, name)| name.as_str());
                local_folder_name(parent_name, name)
            }
            (None, None) => local_folder_name(tree.parent_name.as_deref(), name),
        };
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

    /// Queues a mail for its batch unless this import had it or the account holds a copy of
    /// it another program changed; stores a full batch.
    async fn tree_mail(
        &self,
        tree: &mut TreeImport,
        mailbox: MailboxId,
        file: String,
        mail: Box<Prepared>,
    ) -> Result<(), Error> {
        let duplicate = if tree.has_seen(&mail) {
            Some("this import has the same mail already")
        } else if let Some(hashes) = tree.copy_candidates(&mail) {
            self.holds_copy(hashes, mail.fields.clone())
                .await?
                .then_some("the account has this mail already, with other header fields added")
        } else {
            None
        };
        if let Some(reason) = duplicate {
            let subject = mail.message.subject();
            tree.run.issue(issue_at(
                (file.as_str(), 0),
                subject,
                ImportIssueKind::Duplicate,
                reason,
            ));
            return Ok(());
        }
        tree.seen.extend(mail.known_as.iter().cloned());
        tree.seen_headers.extend(mail.same_mail.iter().cloned());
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

    /// Whether one of the blobs `hashes` is a copy of a mail of the header `fields`
    /// ([`compared_fields`]) by [`has_fields_of`]. A blob that cannot be read is none.
    async fn holds_copy(&self, hashes: Vec<String>, fields: Vec<Field>) -> Result<bool, Error> {
        self.store
            .read(move |store| {
                Ok(hashes.iter().any(|hash| {
                    store
                        .blob(hash)
                        .is_ok_and(|stored| has_fields_of(&fields, &compared_fields(&stored)))
                }))
            })
            .await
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
                blocking(move || write_eml(&file, without_imported(&raw), date)).await?;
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
    /// A whole mailbox merged into the account: the names of its folders of each role.
    merge: Option<Roles>,
    /// The folder of each directory, by its number, with its name.
    folders: Vec<(MailboxId, String)>,
    /// The mail this import had, by all its hashes.
    seen: HashSet<String>,
    /// The mail with a Message-ID this import had, by [`same_mail_key`].
    seen_headers: HashSet<String>,
    /// The blobs of the account's messages by their Message-ID, as the import started
    /// ([`hermod_store::Store::blobs_by_message_id`]).
    by_message_id: HashMap<String, Vec<String>>,
    pending: Vec<Pending>,
    pending_bytes: usize,
}

impl TreeImport {
    /// Whether this import had `mail` already: the same bytes in any of its forms (two copies
    /// another program marked differently are the same mail), or the same Message-ID, header
    /// fields and body ([`same_mail_key`]).
    fn has_seen(&self, mail: &Prepared) -> bool {
        mail.known_as.iter().any(|hash| self.seen.contains(hash))
            || mail
                .same_mail
                .as_ref()
                .is_some_and(|key| self.seen_headers.contains(key))
    }

    /// The blobs of the account's messages of the Message-ID of `mail` to compare it with
    /// ([`has_fields_of`]); None without any, or when one is stored under a hash of `mail`
    /// (the store finds that one by itself).
    fn copy_candidates(&self, mail: &Prepared) -> Option<Vec<String>> {
        let candidates = self.by_message_id.get(mail.message_id.as_deref()?)?;
        if candidates.iter().any(|hash| mail.known_as.contains(hash)) {
            return None;
        }
        Some(candidates.clone())
    }
}

// -- whole mailboxes --

/// The names of the account's folders of each role it has.
type Roles = Vec<(MailboxRole, String)>;

/// The roles whose directories a merged mailbox puts into the account's folders.
const ROLES: [MailboxRole; 5] = [
    MailboxRole::Sent,
    MailboxRole::Drafts,
    MailboxRole::Trash,
    MailboxRole::Junk,
    MailboxRole::Archive,
];

/// What a directory directly in a whole mailbox is by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Known {
    Inbox,
    Role(MailboxRole),
}

/// The well-known folder a directory's name says (any case, English and German, as mail
/// programs and Thunderbird exports name them); None for any other name.
fn known(name: &str) -> Option<Known> {
    let name = folder_of_sbd(name).trim().to_lowercase();
    let role = match name.as_str() {
        "inbox" | "posteingang" => return Some(Known::Inbox),
        "sent"
        | "sent items"
        | "sent messages"
        | "sent mail"
        | "gesendet"
        | "gesendete objekte"
        | "gesendete elemente"
        | "gesendete nachrichten" => MailboxRole::Sent,
        "drafts" | "draft" | "entwürfe" | "entwurf" => MailboxRole::Drafts,
        "trash"
        | "deleted"
        | "deleted items"
        | "deleted messages"
        | "bin"
        | "papierkorb"
        | "gelöscht"
        | "gelöschte objekte"
        | "gelöschte elemente" => MailboxRole::Trash,
        "junk" | "spam" | "junk e-mail" | "junk email" | "junk-e-mail" | "bulk mail" => {
            MailboxRole::Junk
        }
        "archive" | "archives" | "archiv" => MailboxRole::Archive,
        _ => return None,
    };
    Some(Known::Role(role))
}

/// The role of a folder called `name` in most mail programs, as [`known`] tells it.
pub(crate) fn known_role(name: &str) -> Option<MailboxRole> {
    match known(name) {
        Some(Known::Role(role)) => Some(role),
        Some(Known::Inbox) | None => None,
    }
}

/// Whether the directory `root` is a whole mailbox: it directly holds an `Inbox` directory.
fn is_whole_mailbox(root: &Path) -> bool {
    std::fs::read_dir(root).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|entry| {
            // A link is not followed, so it is no folder of the tree.
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                && known(&entry.file_name().to_string_lossy()) == Some(Known::Inbox)
        })
    })
}

/// The folder a directory directly in a merged mailbox goes into: the Inbox, the account's
/// folder of its role, else a folder of its name at the top.
fn merged_folder_name(roles: &Roles, name: &str) -> String {
    match known(name) {
        Some(Known::Inbox) => "INBOX".to_owned(),
        Some(Known::Role(role)) => roles
            .iter()
            .find(|(known, _)| *known == role)
            .map_or_else(|| local_folder_name(None, name), |(_, full)| full.clone()),
        None => local_folder_name(None, name),
    }
}

/// The folder a directory is: `X.sbd` (Thunderbird's directory of the folders inside `X`)
/// is `X`.
fn folder_of_sbd(name: &str) -> &str {
    name.len()
        .checked_sub(4)
        .filter(|&at| at > 0 && name.is_char_boundary(at))
        .filter(|&at| name[at..].eq_ignore_ascii_case(".sbd"))
        .map_or(name, |at| &name[..at])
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
    *position += metadata.as_ref().map_or(0, walkdir::Metadata::len);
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
fn modified_at(metadata: Option<&walkdir::Metadata>) -> i64 {
    metadata
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(SystemTime::UNIX_EPOCH).ok())
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .unwrap_or_else(hermod_protocol::unix_now)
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

/// Reads, checks and indexes one `.eml` file (modified at `modified`); else why not.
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
    let crlf = without_envelope(&crlf);
    // An older Hermod left the field in what it exported.
    let content = without_imported(crlf);
    if !looks_like_mail(content) {
        return Err("not a mail message (no header fields)".to_owned());
    }
    let stored = [IMPORTED, content].concat();
    let known_as = known_as(content, &stored);
    let size = stored.len();
    let seen: Flags = ["\\Seen"].into_iter().collect();
    // Listed by this without a usable `Date`.
    let dated = undated_date(content, modified);
    // Hermod's parsers expect any input, but a panic on one odd file must not end the import.
    let message = std::panic::catch_unwind(move || LocalMessage::new(stored, seen, dated))
        .map_err(|_| "could not be read as mail".to_owned())?;
    let message_id = message
        .message_id()
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    let fields = if message_id.is_some() {
        compared_fields(content)
    } else {
        Vec::new()
    };
    let same_mail = message_id.as_ref().map(|_| same_mail_key(&fields, content));
    Ok(Prepared {
        message,
        known_as,
        message_id,
        fields,
        same_mail,
        size,
        budget: None,
    })
}

/// The hashes the account would hold the message `content` (CRLF, without [`IMPORTED`])
/// under, `stored` (with it) being how an import stores it ([`Prepared::known_as`]).
fn known_as(content: &[u8], stored: &[u8]) -> Vec<String> {
    let mut known_as = vec![
        hermod_store::blob_hash(content),
        hermod_store::blob_hash(stored),
        hermod_store::blob_hash(&to_lf(content)),
    ];
    for copy in client_copies(content) {
        for hash in [
            hermod_store::blob_hash(&copy),
            hermod_store::blob_hash(&to_lf(&copy)),
        ] {
            if !known_as.contains(&hash) {
                known_as.push(hash);
            }
        }
    }
    known_as
}

/// Header fields Thunderbird adds to the mail it keeps.
const MOZILLA_FIELDS: [&str; 3] = ["X-Mozilla-Status", "X-Mozilla-Status2", "X-Mozilla-Keys"];

/// Header fields Thunderbird adds to mail it downloads by POP3 (some servers add them too).
const POP_FIELDS: [&str; 2] = ["X-Account-Key", "X-UIDL"];

/// The authserv-id of [`IMPORTED`].
const IMPORT_AUTHSERV: &[u8] = b"import.hermod.invalid";

/// A header field as two copies of a mail are compared by: its name in lowercase and its value
/// unfolded, each run of white space one space, trimmed.
type Field = (String, Vec<u8>);

/// The header fields of a message (CRLF or LF) in order ([`Field`]).
fn header_fields(message: &[u8]) -> Vec<Field> {
    let mut fields: Vec<Field> = Vec::new();
    for line in message.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        match line.first() {
            None => break,
            Some(b' ' | b'\t') => {
                if let Some((_, value)) = fields.last_mut() {
                    value.push(b' ');
                    value.extend_from_slice(line);
                }
            }
            Some(_) => {
                if let Some(colon) = line.iter().position(|&byte| byte == b':') {
                    let name = String::from_utf8_lossy(line[..colon].trim_ascii());
                    fields.push((name.to_ascii_lowercase(), line[colon + 1..].to_vec()));
                }
            }
        }
    }
    for (_, value) in &mut fields {
        *value = squeezed(value);
    }
    fields
}

/// The bytes with each run of white space one space, trimmed.
fn squeezed(value: &[u8]) -> Vec<u8> {
    let mut squeezed = Vec::with_capacity(value.len());
    for word in value
        .split(u8::is_ascii_whitespace)
        .filter(|word| !word.is_empty())
    {
        if !squeezed.is_empty() {
            squeezed.push(b' ');
        }
        squeezed.extend_from_slice(word);
    }
    squeezed
}

/// Whether a header field is one that another program adds to a mail it keeps or exports:
/// Thunderbird's ([`MOZILLA_FIELDS`], any other `X-Mozilla-` field, and [`POP_FIELDS`]),
/// `MailStore`'s (`X-MailStore-`), and Hermod's own [`IMPORTED`].
fn added_field((name, value): &Field) -> bool {
    let import = || {
        value
            .split(|&byte| byte == b';' || byte.is_ascii_whitespace())
            .next()
            .is_some_and(|id| id.eq_ignore_ascii_case(IMPORT_AUTHSERV))
    };
    name.starts_with("x-mozilla-")
        || name.starts_with("x-mailstore-")
        || POP_FIELDS
            .iter()
            .any(|field| field.eq_ignore_ascii_case(name))
        || (name == "authentication-results" && import())
}

/// The header fields of a message (CRLF or LF) that every copy of it has: its
/// [`header_fields`] without those another program adds ([`added_field`]).
fn compared_fields(message: &[u8]) -> Vec<Field> {
    let mut fields = header_fields(message);
    fields.retain(|field| !added_field(field));
    fields
}

/// Whether an imported mail (its [`compared_fields`]) is a copy of a stored one of the same
/// Message-ID (its [`compared_fields`]), kept or exported by another program: for each field
/// name the stored copy has, the imported one has the same values in the same order. Fields
/// only the imported one has, and the bodies, do not matter (an export may encode the body
/// anew).
fn has_fields_of(imported: &[Field], stored: &[Field]) -> bool {
    stored
        .iter()
        .all(|(name, _)| values_of(stored, name).eq(values_of(imported, name)))
}

/// The values of the fields named `name` (lowercase), in order.
fn values_of<'a>(fields: &'a [Field], name: &'a str) -> impl Iterator<Item = &'a [u8]> + 'a {
    fields
        .iter()
        .filter(move |(field, _)| field.as_str() == name)
        .map(|(_, value)| value.as_slice())
}

/// The key of a mail with a Message-ID within one import: its [`compared_fields`] (`fields`)
/// by name, each name's values in order, and the body of `content` (CRLF), hashed. Two files
/// of the same key are the same mail exported twice (into two folders, say), apart from the
/// fields a program added.
fn same_mail_key(fields: &[Field], content: &[u8]) -> String {
    let mut by_name: BTreeMap<&str, Vec<&[u8]>> = BTreeMap::new();
    for (name, value) in fields {
        by_name
            .entry(name.as_str())
            .or_default()
            .push(value.as_slice());
    }
    let body = body_of(content);
    let mut key = Vec::with_capacity(body.len() + 1024);
    for (name, values) in by_name {
        for value in values {
            key.extend_from_slice(name.as_bytes());
            key.push(b':');
            key.extend_from_slice(value);
            key.extend_from_slice(b"\r\n");
        }
    }
    key.extend_from_slice(b"\r\n");
    key.extend_from_slice(body);
    hermod_store::blob_hash(&key)
}

/// The body of a CRLF message: what follows the empty line after its header (nothing without
/// one).
fn body_of(crlf: &[u8]) -> &[u8] {
    if let Some(body) = crlf.strip_prefix(b"\r\n") {
        return body;
    }
    crlf.windows(4)
        .position(|four| four == b"\r\n\r\n")
        .map_or(&crlf[crlf.len()..], |at| &crlf[at + 4..])
}

/// The date of a message (CRLF) without a usable `Date` field, as an export's file is as new
/// as the export: `MailStore`'s `X-MailStore-Date`, else the date of the topmost `Received`
/// field (after its last `;`), else `modified` (the file's modification time). A message with
/// a usable `Date` is listed by that ([`LocalMessage`]), whatever this is.
fn undated_date(content: &[u8], modified: i64) -> i64 {
    let fields = header_fields(content);
    let first = |wanted: &str| {
        fields
            .iter()
            .find(|(name, _)| name.as_str() == wanted)
            .map(|(_, value)| value.as_slice())
    };
    let received = || {
        let value = first("received")?;
        let after = value.iter().rposition(|&byte| byte == b';')? + 1;
        field_date(&value[after..])
    };
    first("x-mailstore-date")
        .and_then(field_date)
        .or_else(received)
        .unwrap_or(modified)
}

/// The date (Unix seconds) a header field's value gives, leniently; None if it is no valid
/// date. Read are: `MailStore`'s `X-MailStore-Date` shape, 14 digits `YYYYMMDDhhmmss` without
/// a zone (taken as UTC: the field carries none, and the date is only a fallback for mail
/// without a `Date`); ISO 8601 / RFC 3339 (`2015-03-01T10:00:00Z`, also with a space for the
/// `T`, without a zone in UTC); and the RFC 5322 dates of mail.
fn field_date(value: &[u8]) -> Option<i64> {
    let text = String::from_utf8_lossy(value);
    let text = text.trim();
    let digits = text
        .as_bytes()
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let parsed = if digits == 14 && text.len() == 14 {
        let part = |range: std::ops::Range<usize>| text.get(range).unwrap_or_default();
        let iso = format!(
            "{}-{}-{}T{}:{}:{}Z",
            part(0..4),
            part(4..6),
            part(6..8),
            part(8..10),
            part(10..12),
            part(12..14)
        );
        DateTime::parse_rfc3339(&iso)
    } else if digits == 4 && text.as_bytes().get(4) == Some(&b'-') {
        let iso = match (text.get(..10), text.get(10..11), text.get(11..)) {
            (Some(day), Some(" "), Some(time)) => format!("{day}T{time}"),
            _ => text.to_owned(),
        };
        DateTime::parse_rfc3339(&iso)
    } else {
        DateTime::parse_rfc822(text)
    };
    parsed
        .filter(DateTime::is_valid)
        .map(|date| date.to_timestamp())
}

/// The message (CRLF) without an mbox envelope line (`From ` and a date) at its top.
fn without_envelope(crlf: &[u8]) -> &[u8] {
    if !crlf.starts_with(b"From ") {
        return crlf;
    }
    crlf.windows(2)
        .position(|pair| pair == b"\r\n")
        .map_or(crlf, |end| &crlf[end + 2..])
}

/// The forms the message (CRLF) had before another mail program kept it, other than itself:
/// without Thunderbird's header fields, and with its `>From ` escapes undone, each way.
fn client_copies(content: &[u8]) -> Vec<Vec<u8>> {
    let mozilla = without_fields(content, &MOZILLA_FIELDS);
    let all: Vec<&str> = MOZILLA_FIELDS.iter().chain(&POP_FIELDS).copied().collect();
    let downloaded = without_fields(content, &all);
    let mut copies: Vec<Vec<u8>> = Vec::new();
    for copy in [mozilla, downloaded] {
        let unescaped = unescape_from(&copy);
        for form in [copy, unescaped] {
            if form != content && !copies.contains(&form) {
                copies.push(form);
            }
        }
    }
    let unescaped = unescape_from(content);
    if unescaped != content && !copies.contains(&unescaped) {
        copies.push(unescaped);
    }
    copies
}

/// The lines of a CRLF message, each with its line end.
fn crlf_lines(content: &[u8]) -> impl Iterator<Item = &[u8]> {
    content.split_inclusive(|&byte| byte == b'\n')
}

/// The message (CRLF) without the header fields `names` (any case), each with its folded
/// lines; the body stays as it is.
fn without_fields(content: &[u8], names: &[&str]) -> Vec<u8> {
    let mut kept = Vec::with_capacity(content.len());
    let mut in_header = true;
    let mut dropping = false;
    for line in crlf_lines(content) {
        if in_header {
            if line == b"\r\n" {
                in_header = false;
            } else if line.starts_with(b" ") || line.starts_with(b"\t") {
                if dropping {
                    continue;
                }
            } else {
                let name = line
                    .iter()
                    .position(|&byte| byte == b':')
                    .map_or(&line[..0], |colon| &line[..colon]);
                dropping = names
                    .iter()
                    .any(|field| name.trim_ascii_end().eq_ignore_ascii_case(field.as_bytes()));
                if dropping {
                    continue;
                }
            }
        }
        kept.extend_from_slice(line);
    }
    kept
}

/// The message (CRLF) with the `>From ` escapes of an mbox undone in its body: a line of
/// `>`s and `From ` loses one `>`.
fn unescape_from(content: &[u8]) -> Vec<u8> {
    let mut unescaped = Vec::with_capacity(content.len());
    let mut in_header = true;
    for line in crlf_lines(content) {
        if in_header {
            in_header = line != b"\r\n";
        } else {
            let quotes = line.iter().take_while(|&&byte| byte == b'>').count();
            if quotes > 0 && line[quotes..].starts_with(b"From ") {
                unescaped.extend_from_slice(&line[1..]);
                continue;
            }
        }
        unescaped.extend_from_slice(line);
    }
    unescaped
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
    fn well_known_directories_are_found() {
        assert_eq!(known("INBOX"), Some(Known::Inbox));
        assert_eq!(known("Posteingang"), Some(Known::Inbox));
        assert_eq!(known("Inbox.sbd"), Some(Known::Inbox));
        assert_eq!(known("Sent Messages"), Some(Known::Role(MailboxRole::Sent)));
        assert_eq!(known("Gelöscht"), Some(Known::Role(MailboxRole::Trash)));
        assert_eq!(known("ENTWÜRFE"), Some(Known::Role(MailboxRole::Drafts)));
        assert_eq!(known("Spam"), Some(Known::Role(MailboxRole::Junk)));
        assert_eq!(known("Archives"), Some(Known::Role(MailboxRole::Archive)));
        assert_eq!(known("Projects"), None);
    }

    #[test]
    fn sbd_directories_and_merged_names() {
        assert_eq!(folder_of_sbd("Work.SBD"), "Work");
        assert_eq!(folder_of_sbd(".sbd"), ".sbd");
        assert_eq!(folder_of_sbd("Grüße"), "Grüße");
        let roles = vec![(MailboxRole::Sent, "Sent".to_owned())];
        assert_eq!(merged_folder_name(&roles, "inbox"), "INBOX");
        assert_eq!(merged_folder_name(&roles, "Gesendet"), "Sent");
        assert_eq!(merged_folder_name(&roles, "Drafts"), "Drafts");
        assert_eq!(merged_folder_name(&roles, "Projects"), "Projects");
    }

    #[test]
    fn thunderbird_copies_are_the_downloaded_mail() {
        let server = b"From: a@example.org\r\nSubject: x\r\n\r\nbody\r\n>From here\r\n";
        let thunderbird = b"X-Mozilla-Status: 0001\r\nX-Mozilla-Status2: 00000000\r\n\
            X-Mozilla-Keys:                 \r\n  folded\r\nX-Account-Key: account1\r\n\
            X-UIDL: 0001\r\nFrom: a@example.org\r\nSubject: x\r\n\r\nbody\r\n\
            >>From here\r\nX-Mozilla-Status: in the body\r\n";
        let copies = client_copies(thunderbird);
        let expected = b"From: a@example.org\r\nSubject: x\r\n\r\nbody\r\n>From here\r\n\
            X-Mozilla-Status: in the body\r\n";
        assert!(copies.iter().any(|copy| copy == expected), "{copies:?}");
        assert!(client_copies(server).iter().all(|copy| copy != server));
        assert_eq!(
            without_envelope(b"From - Tue Dec 01 10:00:00 2026\r\nFrom: a\r\n"),
            b"From: a\r\n"
        );
        assert_eq!(without_envelope(b"From: a\r\n"), b"From: a\r\n");
    }

    /// A downloaded mail as the POP3 server had it.
    const DOWNLOADED: &[u8] = b"Received: from mx.example.org by pop.example.org;\r\n\
        \tSun, 1 Mar 2015 10:00:05 +0100\r\nFrom: Ada <ada@example.org>\r\n\
        Subject: =?UTF-8?Q?Gr=C3=BC=C3=9Fe?=\r\nDate: Sun, 1 Mar 2015 10:00:00 +0100\r\n\
        Message-ID: <a@example.org>\r\nContent-Type: text/plain; charset=utf-8\r\n\
        Content-Transfer-Encoding: 8bit\r\n\r\nGr\xc3\xbc\xc3\x9fe\r\n";

    /// The same mail as Thunderbird kept and `MailStore` exported it: more fields, refolded,
    /// the body encoded anew.
    const EXPORTED: &[u8] = b"Authentication-Results: import.hermod.invalid; none\r\n\
        X-MailStore-Folder-UTF7: Inbox\r\nX-MailStore-Message-ID: 12345\r\n\
        X-MailStore-Date: 2015-03-01T09:00:10Z\r\nX-Account-Key: account1\r\nX-UIDL: 0001\r\n\
        X-Mozilla-Keys:\r\nRECEIVED: from mx.example.org by pop.example.org; \
        Sun, 1 Mar 2015 10:00:05 +0100\r\nFrom: Ada <ada@example.org>\r\n\
        Subject: =?UTF-8?Q?Gr=C3=BC=C3=9Fe?=\r\nDate: Sun, 1 Mar 2015 10:00:00 +0100\r\n\
        Message-ID: <a@example.org>\r\nContent-Type: text/plain; charset=utf-8\r\n\
        Content-Transfer-Encoding: quoted-printable\r\n\r\nGr=C3=BC=C3=9Fe\r\n";

    #[test]
    fn exported_copies_have_every_field_of_the_stored_mail() {
        let stored = compared_fields(DOWNLOADED);
        let exported = compared_fields(EXPORTED);
        assert!(
            exported.iter().all(|field| !field.0.starts_with("x-")),
            "{exported:?}"
        );
        assert_eq!(
            exported[0],
            (
                "received".to_owned(),
                b"from mx.example.org by pop.example.org; Sun, 1 Mar 2015 10:00:05 +0100".to_vec()
            )
        );
        // The encoding differs: bodies and fields only one copy has do not count.
        assert!(!has_fields_of(&exported, &stored));
        let reencoded = String::from_utf8_lossy(EXPORTED).replace(
            "Content-Transfer-Encoding: quoted-printable",
            "Content-Transfer-Encoding: 8bit",
        );
        let exported = compared_fields(reencoded.as_bytes());
        assert!(has_fields_of(&exported, &stored));
        // Another subject, or a field of the stored copy missing: other mail.
        let other = reencoded.replace("Q?Gr=C3=BC", "Q?Hi=C3=BC");
        assert!(!has_fields_of(&compared_fields(other.as_bytes()), &stored));
        let fewer = reencoded.replace("Date: Sun", "X-Date: Sun");
        assert!(!has_fields_of(&compared_fields(fewer.as_bytes()), &stored));
        // An Authentication-Results of a real server counts.
        let checked = [
            b"Authentication-Results: mx.example.org; spf=pass\r\n".as_slice(),
            DOWNLOADED,
        ]
        .concat();
        assert!(!has_fields_of(&exported, &compared_fields(&checked)));
    }

    #[test]
    fn the_same_mail_within_an_import_has_one_key() {
        let content = without_fields(EXPORTED, &["Authentication-Results"]);
        let key = |message: &[u8]| same_mail_key(&compared_fields(message), message);
        let other_folder = String::from_utf8_lossy(&content).replace(
            "X-MailStore-Folder-UTF7: Inbox",
            "X-MailStore-Folder-UTF7: Archive",
        );
        assert_eq!(key(&content), key(other_folder.as_bytes()));
        let other_body = String::from_utf8_lossy(&content).replace("=9Fe\r\n", "=9Fe!\r\n");
        assert_ne!(key(&content), key(other_body.as_bytes()));
        assert_eq!(body_of(b"A: b\r\n\r\nbody"), b"body");
        assert_eq!(body_of(b"\r\nbody"), b"body");
        assert_eq!(body_of(b"A: b\r\n"), b"");
    }

    #[test]
    fn undated_mail_is_dated_by_mailstore_then_received_then_the_file() {
        let modified = 1_234_567_890;
        // 2015-03-01 09:00:10 UTC.
        let mailstore = 1_425_200_410;
        let received: &[u8] = b"Received: from a by b; Sun, 1 Mar 2015 10:00:05 +0100 (CET)\r\n\
            Received: from c by a; Sat, 28 Feb 2015 10:00:00 +0000\r\n";
        let with_both = [
            b"X-MailStore-Date: 2015-03-01T09:00:10Z\r\n".as_slice(),
            received,
            b"From: a\r\n\r\nbody\r\n".as_slice(),
        ]
        .concat();
        assert_eq!(undated_date(&with_both, modified), mailstore);
        // MailStore's own shape: 14 digits, no zone, taken as UTC.
        let digits = [
            b"X-MailStore-Date: 20150301090010\r\n".as_slice(),
            received,
            b"\r\n".as_slice(),
        ]
        .concat();
        assert_eq!(undated_date(&digits, modified), mailstore);
        assert_eq!(field_date(b"20150302143000"), Some(1_425_306_600));
        assert_eq!(field_date(b"20151399000000"), None);
        let iso_with_space = b"X-MailStore-Date: 2015-03-01 10:00:10 +01:00\r\n\r\n";
        assert_eq!(undated_date(iso_with_space, modified), mailstore);
        let rfc = b"X-MailStore-Date: Sun, 01 Mar 2015 09:00:10 +0000\r\n\r\n";
        assert_eq!(undated_date(rfc, modified), mailstore);
        // An unreadable X-MailStore-Date: the topmost Received.
        let broken = [
            b"X-MailStore-Date: soon\r\n".as_slice(),
            received,
            b"\r\n".as_slice(),
        ]
        .concat();
        assert_eq!(undated_date(&broken, modified), 1_425_200_405);
        // A Received without a date: the file.
        let no_date = b"Received: from a by b\r\nFrom: a\r\n\r\nbody\r\n";
        assert_eq!(undated_date(no_date, modified), modified);
        assert_eq!(undated_date(b"From: a\r\n\r\nbody\r\n", modified), modified);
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
