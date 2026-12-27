//! Folder management: creating, renaming (also into another parent) and deleting mailboxes.
//!
//! The store changes at once, so the sidebar shows the change offline too; for IMAP accounts
//! the change is queued like any other ([`Operation::CreateMailbox`] and its siblings) and
//! replayed in order. A rename keeps the mailbox id, so messages and the changes queued for
//! them stay with it. Until a queued rename reaches the server, its server name is the one
//! before the rename: [`server_name`] undoes the renames still queued, and every command the
//! replay sends uses it. A delete takes the folders inside along, the deepest first. A queued
//! delete hides the mailbox at once; the messages of every folder it deletes are moved to
//! Trash (or deleted for good without one) first, in the same batch. While folder changes are
//! queued, the sync removes no mailbox and maps server names to stored ones ([`local_name`]).
//!
//! INBOX and mailboxes with a special use (RFC 6154: Sent, Trash, ...) are neither renamed
//! nor deleted, nor is a mailbox that holds one of them. POP3 accounts have local folders only:
//! their changes are done at once and never queued.

use crate::actor::ActorContext;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::operations::{MailboxRole, Operation, Queueing};
use crate::store_handle::StoreHandle;
use hermod_core::{AccountId, MailboxId, MessageId};
use hermod_imap::{ImapSession, UidSet};
use hermod_store::{Store, StoredMailbox};
use std::collections::HashSet;

pub(crate) const CREATE_MAILBOX: &str = "create-mailbox";
pub(crate) const RENAME_MAILBOX: &str = "rename-mailbox";
pub(crate) const DELETE_MAILBOX: &str = "delete-mailbox";
const FOLDER_KINDS: [&str; 3] = [CREATE_MAILBOX, RENAME_MAILBOX, DELETE_MAILBOX];

/// The delimiter of local (POP3) folders.
pub(crate) const LOCAL_DELIMITER: char = '/';

/// Messages a folder delete moves to Trash at most in one go; more is refused (the user
/// empties the folder first) rather than queueing an unbounded batch.
const MAX_MESSAGES_TO_MOVE: usize = 100_000;

/// The target of a folder change in the queue.
pub(crate) fn mailbox_key(mailbox: MailboxId) -> String {
    format!("mailbox:{}", mailbox.0)
}

/// A folder change the user asked for.
#[derive(Debug, Clone)]
enum Change {
    Create {
        parent: Option<MailboxId>,
        name: String,
    },
    Rename {
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: String,
    },
    Delete {
        mailbox: MailboxId,
    },
}

impl<C: Connector> Engine<C> {
    /// Creates a folder named `name` (as typed; encoded for the server here) in `parent`, or
    /// at the top without one. Returns the new mailbox.
    pub async fn create_mailbox(
        &self,
        account: &AccountId,
        parent: Option<MailboxId>,
        name: &str,
    ) -> Result<MailboxId, Error> {
        let change = Change::Create {
            parent,
            name: name.to_owned(),
        };
        let created = self.change_folder(account, change).await?;
        created.ok_or_else(|| Error::Folder("the folder was not created".to_owned()))
    }

    /// Renames the folder to `name` (as typed) and puts it into `parent` (None: the top);
    /// folders inside it move along.
    pub async fn rename_mailbox(
        &self,
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: &str,
    ) -> Result<(), Error> {
        let account = self.mailbox_account(mailbox).await?;
        let before = self.mailbox_names(&account).await?;
        let change = Change::Rename {
            mailbox,
            parent,
            name: name.to_owned(),
        };
        self.change_folder(&account, change).await?;
        self.follow_renamed_folders(&account, before).await
    }

    /// Deletes the folder and the folders inside it (the deepest first): the messages of each
    /// go to Trash first (or are deleted for good if the account has none), then the folders.
    /// Refused if one of them is the Inbox or a special folder.
    pub async fn delete_mailbox(&self, mailbox: MailboxId) -> Result<(), Error> {
        let account = self.mailbox_account(mailbox).await?;
        self.change_folder(&account, Change::Delete { mailbox })
            .await
            .map(drop)
    }

    async fn mailbox_account(&self, mailbox: MailboxId) -> Result<AccountId, Error> {
        self.store
            .run(move |store| store.mailbox(mailbox))
            .await?
            .map(|(account, _)| account)
            .ok_or_else(|| Error::Folder("this folder no longer exists".to_owned()))
    }

    /// Checks and applies a change in one store task (local folders at once, IMAP folders
    /// also queued), then asks the account to replay it.
    async fn change_folder(
        &self,
        account: &AccountId,
        change: Change,
    ) -> Result<Option<MailboxId>, Error> {
        let config = self.account(account)?;
        let local = config.pop3().is_some();
        let id = config.id.clone();
        let created = self
            .store
            .try_run(move |store| {
                let folders = Folders::read(store, &id, local)?;
                folders.apply(store, &change)
            })
            .await?;
        if !local {
            self.replay_soon(account).await?;
        }
        Ok(created)
    }

    /// The account's mailboxes, without those a queued delete removes.
    pub(crate) async fn visible_mailboxes(
        &self,
        account: &AccountId,
    ) -> Result<Vec<StoredMailbox>, Error> {
        let account = account.clone();
        self.store
            .try_read(move |store| {
                let deleted = pending_deletes(store, &account)?;
                let mut mailboxes = store.mailboxes(&account)?;
                mailboxes.retain(|mailbox| !deleted.contains(&mailbox.id));
                Ok(mailboxes)
            })
            .await
    }
}

/// The mailboxes of an account as a folder change sees them.
struct Folders {
    account: AccountId,
    /// POP3: local folders, nothing is queued.
    local: bool,
    mailboxes: Vec<StoredMailbox>,
    /// Deleted by a queued change: hidden, and no longer changed.
    deleted: HashSet<MailboxId>,
    /// The account's hierarchy delimiter, if it has one.
    delimiter: Option<char>,
}

impl Folders {
    fn read(store: &Store, account: &AccountId, local: bool) -> Result<Self, Error> {
        let mailboxes = store.mailboxes(account)?;
        let delimiter = if local {
            Some(LOCAL_DELIMITER)
        } else {
            account_delimiter(&mailboxes)
        };
        Ok(Self {
            account: account.clone(),
            local,
            deleted: pending_deletes(store, account)?,
            mailboxes,
            delimiter,
        })
    }

    fn apply(&self, store: &mut Store, change: &Change) -> Result<Option<MailboxId>, Error> {
        match change {
            Change::Create { parent, name } => self.create(store, *parent, name).map(Some),
            Change::Rename {
                mailbox,
                parent,
                name,
            } => self.rename(store, *mailbox, *parent, name).map(|()| None),
            Change::Delete { mailbox } => self.delete(store, *mailbox).map(|()| None),
        }
    }

    fn create(
        &self,
        store: &mut Store,
        parent: Option<MailboxId>,
        name: &str,
    ) -> Result<MailboxId, Error> {
        let full = self.full_name(parent, name)?;
        self.check_free(&full)?;
        store.atomically(|store| {
            let mailbox = store.create_mailbox(&self.account, &full, self.delimiter)?;
            if !self.local {
                let batch = store.new_batch()?;
                Operation::CreateMailbox { mailbox }.enqueue(store, &self.account, batch, 0)?;
            }
            Ok(mailbox)
        })
    }

    fn rename(
        &self,
        store: &mut Store,
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: &str,
    ) -> Result<(), Error> {
        let current = self.changeable(mailbox, "renamed")?;
        if let Some(parent) = parent
            && (parent == mailbox || self.is_inside(self.find(parent)?, current))
        {
            return Err(Error::Folder(
                "a folder cannot move into itself or a folder inside it".to_owned(),
            ));
        }
        let full = self.full_name(parent, name)?;
        if full == current.name {
            return Ok(());
        }
        self.check_free(&full)?;
        store.atomically(|store| {
            store.rename_mailboxes(&self.account, &current.name, &full, self.delimiter)?;
            if !self.local {
                let batch = store.new_batch()?;
                Operation::RenameMailbox {
                    mailbox,
                    from: current.name.clone(),
                    to: full.clone(),
                    delimiter: self.delimiter,
                }
                .enqueue(store, &self.account, batch, 0)?;
            }
            Ok(())
        })
    }

    /// Deletes the folder and every folder inside it, deepest first: the messages of each go
    /// to Trash (or are deleted for good without one), then the folder itself.
    fn delete(&self, store: &mut Store, mailbox: MailboxId) -> Result<(), Error> {
        let current = self.changeable(mailbox, "deleted")?;
        let doomed = self.deepest_first(current);
        let mut contents: Vec<(MailboxId, Vec<MessageId>)> = Vec::with_capacity(doomed.len());
        let mut total = 0;
        for folder in doomed {
            let messages: Vec<MessageId> = store
                .list_messages(folder.id, 0, MAX_MESSAGES_TO_MOVE - total + 1)?
                .into_iter()
                .map(|message| message.id)
                .collect();
            total += messages.len();
            if total > MAX_MESSAGES_TO_MOVE {
                return Err(Error::Folder(
                    "this folder holds too many messages to delete it at once; move some first"
                        .to_owned(),
                ));
            }
            contents.push((folder.id, messages));
        }
        if self.local {
            for (folder, messages) in contents {
                for message in messages {
                    crate::pop::delete_message(store, message)?;
                }
                store.remove_mailbox(folder)?;
            }
            return Ok(());
        }
        let has_trash = MailboxRole::Trash.find(store, &self.account)?.is_some();
        store.atomically(|store| {
            let batch = store.new_batch()?;
            let queueing = Queueing {
                batch,
                not_before: 0,
            };
            // All mail out first, then the folders: a refused delete (new mail on the server)
            // leaves the folders above it in place too (see [`replay_delete`]).
            for (_, messages) in &contents {
                for message in messages {
                    crate::operations::delete_message(store, *message, queueing)?;
                }
            }
            for (folder, messages) in contents {
                let trashed = if has_trash { messages } else { Vec::new() };
                Operation::DeleteMailbox {
                    mailbox: folder,
                    trashed,
                }
                .enqueue(store, &self.account, batch, 0)?;
            }
            Ok(())
        })
    }

    /// The folders inside `outer` (at any depth), the deepest first, then `outer` itself: a
    /// folder's name is longer than that of every folder it is inside.
    fn deepest_first<'a>(&'a self, outer: &'a StoredMailbox) -> Vec<&'a StoredMailbox> {
        let mut doomed: Vec<&StoredMailbox> = self.inside(outer).collect();
        doomed.sort_by(|a, b| {
            b.name
                .len()
                .cmp(&a.name.len())
                .then_with(|| a.name.cmp(&b.name))
        });
        doomed.push(outer);
        doomed
    }

    fn find(&self, mailbox: MailboxId) -> Result<&StoredMailbox, Error> {
        self.mailboxes
            .iter()
            .find(|known| known.id == mailbox && !self.deleted.contains(&known.id))
            .ok_or_else(|| Error::Folder("this folder no longer exists".to_owned()))
    }

    /// The mailbox, if the user may rename or delete it.
    fn changeable(&self, mailbox: MailboxId, verb: &str) -> Result<&StoredMailbox, Error> {
        let current = self.find(mailbox)?;
        let shown = hermod_imap::display_mailbox_name(&current.name);
        if current.name.eq_ignore_ascii_case("INBOX") {
            return Err(Error::Folder(format!("the Inbox cannot be {verb}")));
        }
        if current.special_use.is_some() {
            return Err(Error::Folder(format!(
                "“{shown}” is the account's {} folder and cannot be {verb}",
                role_name(current.special_use.as_deref())
            )));
        }
        if self
            .inside(current)
            .any(|inner| inner.special_use.is_some())
        {
            return Err(Error::Folder(format!(
                "“{shown}” holds one of the account's special folders and cannot be {verb}"
            )));
        }
        Ok(current)
    }

    /// The mailboxes inside `outer` (at any depth).
    fn inside<'a>(&'a self, outer: &'a StoredMailbox) -> impl Iterator<Item = &'a StoredMailbox> {
        self.mailboxes
            .iter()
            .filter(move |inner| !self.deleted.contains(&inner.id) && self.is_inside(inner, outer))
    }

    fn is_inside(&self, inner: &StoredMailbox, outer: &StoredMailbox) -> bool {
        let delimiter = outer
            .delimiter
            .as_deref()
            .and_then(|text| text.chars().next())
            .or(self.delimiter);
        delimiter.is_some_and(|delimiter| {
            inner
                .name
                .strip_prefix(outer.name.as_str())
                .is_some_and(|rest| rest.starts_with(delimiter))
        })
    }

    /// The server name of `name` (as typed) in `parent`.
    fn full_name(&self, parent: Option<MailboxId>, name: &str) -> Result<String, Error> {
        let leaf = valid_leaf(name, self.delimiter)?;
        let Some(parent) = parent else {
            if leaf.eq_ignore_ascii_case("INBOX") {
                return Err(Error::Folder("there is an Inbox already".to_owned()));
            }
            return Ok(hermod_imap::encode_mailbox_name(leaf));
        };
        let parent = self.find(parent)?;
        let delimiter = self.delimiter.ok_or_else(|| {
            Error::Folder("this server keeps no folders inside other folders".to_owned())
        })?;
        Ok(format!(
            "{}{delimiter}{}",
            parent.name,
            hermod_imap::encode_mailbox_name(leaf)
        ))
    }

    fn check_free(&self, name: &str) -> Result<(), Error> {
        if self.mailboxes.iter().any(|known| known.name == name) {
            return Err(Error::Folder(format!(
                "there is a folder “{}” already",
                hermod_imap::display_mailbox_name(name)
            )));
        }
        Ok(())
    }
}

/// The name of the local (POP3) folder for the directory `leaf` inside the folder named
/// `parent` (None: at the top), as an import of a folder tree creates or finds it: what a
/// folder name cannot hold (the delimiter, IMAP's LIST wildcards, control characters) becomes
/// `_`, and an `Inbox` at the top is the Inbox.
pub(crate) fn local_folder_name(parent: Option<&str>, leaf: &str) -> String {
    let cleaned: String = leaf
        .trim()
        .chars()
        .map(|character| {
            if character == LOCAL_DELIMITER
                || matches!(character, '%' | '*')
                || character.is_control()
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    let cleaned = if cleaned.is_empty() {
        "_".to_owned()
    } else {
        cleaned
    };
    match parent {
        None if cleaned.eq_ignore_ascii_case("INBOX") => "INBOX".to_owned(),
        None => hermod_imap::encode_mailbox_name(&cleaned),
        Some(parent) => format!(
            "{parent}{LOCAL_DELIMITER}{}",
            hermod_imap::encode_mailbox_name(&cleaned)
        ),
    }
}

/// `root` and the mailboxes inside it (at any depth) among the account's `mailboxes`, each
/// with its decoded path from `root` on (`root`'s own last name part first), parents before
/// their children. `local`: a POP3 account, whose folders nest by `/`.
pub(crate) fn subtree(
    mailboxes: &[StoredMailbox],
    root: MailboxId,
    local: bool,
) -> Option<Vec<(StoredMailbox, Vec<String>)>> {
    let outer = mailboxes.iter().find(|mailbox| mailbox.id == root)?;
    let delimiter = if local {
        Some(LOCAL_DELIMITER)
    } else {
        outer
            .delimiter
            .as_deref()
            .and_then(|text| text.chars().next())
            .or_else(|| account_delimiter(mailboxes))
    };
    let leaf = delimiter
        .and_then(|delimiter| outer.name.rsplit(delimiter).next())
        .unwrap_or(&outer.name);
    let leaf = if outer.name.eq_ignore_ascii_case("INBOX") {
        "Inbox".to_owned()
    } else {
        hermod_imap::display_mailbox_name(leaf)
    };
    let mut found: Vec<(StoredMailbox, Vec<String>)> = mailboxes
        .iter()
        .filter_map(|mailbox| {
            if mailbox.id == root {
                return Some((mailbox.clone(), vec![leaf.clone()]));
            }
            let delimiter = delimiter?;
            let rest = mailbox
                .name
                .strip_prefix(outer.name.as_str())?
                .strip_prefix(delimiter)?;
            let parts = std::iter::once(leaf.clone())
                .chain(rest.split(delimiter).map(hermod_imap::display_mailbox_name))
                .collect();
            Some((mailbox.clone(), parts))
        })
        .collect();
    found.sort_by(|a, b| a.1.cmp(&b.1));
    Some(found)
}

/// The typed name of one folder level, trimmed; refused if empty, with control characters,
/// the delimiter or IMAP's LIST wildcards in it.
fn valid_leaf(name: &str, delimiter: Option<char>) -> Result<&str, Error> {
    let leaf = name.trim();
    if leaf.is_empty() {
        return Err(Error::Folder("give the folder a name".to_owned()));
    }
    if leaf.chars().any(char::is_control) || leaf.contains(['%', '*']) {
        return Err(Error::Folder(
            "a folder name cannot contain %, * or control characters".to_owned(),
        ));
    }
    if let Some(delimiter) = delimiter
        && leaf.contains(delimiter)
    {
        return Err(Error::Folder(format!(
            "a folder name cannot contain “{delimiter}”; pick the parent folder instead"
        )));
    }
    Ok(leaf)
}

fn role_name(special_use: Option<&str>) -> &'static str {
    match special_use.map(str::to_ascii_lowercase).as_deref() {
        Some("\\sent") => "Sent",
        Some("\\drafts") => "Drafts",
        Some("\\trash") => "Trash",
        Some("\\junk") => "Junk",
        Some("\\archive") => "Archive",
        Some("\\all") => "All Mail",
        Some("\\flagged") => "Flagged",
        Some("\\important") => "Important",
        _ => "special",
    }
}

/// The hierarchy delimiter the server uses, as LIST reported it for the account's mailboxes.
fn account_delimiter(mailboxes: &[StoredMailbox]) -> Option<char> {
    mailboxes
        .iter()
        .find_map(|mailbox| mailbox.delimiter.as_deref()?.chars().next())
}

/// The mailboxes a queued delete removes.
pub(crate) fn pending_deletes(
    store: &Store,
    account: &AccountId,
) -> Result<HashSet<MailboxId>, Error> {
    let mut deleted = HashSet::new();
    for queued in store.operations_of_kinds(account, &[DELETE_MAILBOX])? {
        if let Ok(Operation::DeleteMailbox { mailbox, .. }) = Operation::parse(&queued) {
            deleted.insert(mailbox);
        }
    }
    Ok(deleted)
}

/// The name the server knows a mailbox by, given its stored `name`: the queued renames that
/// have not reached the server are undone, newest first.
pub(crate) fn server_name(
    store: &Store,
    account: &AccountId,
    name: &str,
) -> Result<String, hermod_store::Error> {
    let renames = queued_renames(store, account)?;
    Ok(renames
        .iter()
        .rev()
        .fold(name.to_owned(), |name, rename| rename.undo(&name)))
}

/// The stored name of the mailbox the server lists as `name`: the queued renames applied,
/// oldest first. The sync uses it, so a renamed folder keeps its row (and id) while its rename
/// waits in the queue.
pub(crate) fn local_name(
    store: &Store,
    account: &AccountId,
    name: &str,
) -> Result<String, hermod_store::Error> {
    let renames = queued_renames(store, account)?;
    Ok(renames
        .iter()
        .fold(name.to_owned(), |name, rename| rename.apply(&name)))
}

/// The listed mailboxes without those a queued rename shadows: while `A` → `B` waits, the
/// server's `A` syncs into the renamed row, so a `B` the server has too (another client's) must
/// not sync into it as well. Once the rename is replayed (or refused) it syncs as usual.
pub(crate) async fn without_shadowed(
    store: &StoreHandle,
    account: &AccountId,
    mut listed: Vec<hermod_imap::MailboxInfo>,
) -> Result<Vec<hermod_imap::MailboxInfo>, Error> {
    let account = account.clone();
    let renames = store
        .run(move |store| queued_renames(store, &account))
        .await?;
    listed.retain(|mailbox| !is_shadowed(&renames, &mailbox.name));
    Ok(listed)
}

/// Whether the server's mailbox `name` maps onto a stored name that belongs to another server
/// mailbox while `renames` wait: mapping it there and back does not give `name` again.
fn is_shadowed(renames: &[Rename], name: &str) -> bool {
    let local = renames
        .iter()
        .fold(name.to_owned(), |name, rename| rename.apply(&name));
    let server = renames
        .iter()
        .rev()
        .fold(local, |name, rename| rename.undo(&name));
    server != name
}

/// A queued rename.
struct Rename {
    from: String,
    to: String,
    delimiter: Option<char>,
}

impl Rename {
    fn apply(&self, name: &str) -> String {
        inner_rest(name, &self.from, self.delimiter)
            .map_or_else(|| name.to_owned(), |rest| format!("{}{rest}", self.to))
    }

    fn undo(&self, name: &str) -> String {
        inner_rest(name, &self.to, self.delimiter)
            .map_or_else(|| name.to_owned(), |rest| format!("{}{rest}", self.from))
    }
}

fn queued_renames(store: &Store, account: &AccountId) -> Result<Vec<Rename>, hermod_store::Error> {
    Ok(store
        .operations_of_kinds(account, &[RENAME_MAILBOX])?
        .iter()
        .filter_map(|queued| match Operation::parse(queued) {
            Ok(Operation::RenameMailbox {
                from,
                to,
                delimiter,
                ..
            }) => Some(Rename {
                from,
                to,
                delimiter,
            }),
            _ => None,
        })
        .collect())
}

/// What follows `outer` in `name` if `name` is `outer` or a mailbox inside it.
fn inner_rest<'a>(name: &'a str, outer: &str, delimiter: Option<char>) -> Option<&'a str> {
    let rest = name.strip_prefix(outer)?;
    (rest.is_empty() || delimiter.is_some_and(|delimiter| rest.starts_with(delimiter)))
        .then_some(rest)
}

/// Whether folder changes of the account wait in the queue. They are not on the server yet,
/// so its mailbox list would undo them (a created folder deleted): meanwhile the sync removes
/// no mailbox. (A renamed folder is synced under its server name into its row, see
/// [`local_name`].)
pub(crate) async fn folder_changes_pending(
    store: &StoreHandle,
    account: &AccountId,
) -> Result<bool, Error> {
    let account = account.clone();
    store
        .run(move |store| {
            Ok(!store
                .operations_of_kinds(&account, &FOLDER_KINDS)?
                .is_empty())
        })
        .await
}

/// Replays a queued create. A folder that exists on the server already counts as created.
pub(crate) async fn replay_create<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    mailbox: MailboxId,
) -> Result<(), Error> {
    let Some(name) = crate::replay::mailbox_name(context, mailbox).await? else {
        return Ok(());
    };
    let Err(error) = session.create_mailbox(&name).await else {
        return Ok(());
    };
    let error = Error::from(error);
    if !error.is_transient() && listed(session, &name).await? {
        return Ok(());
    }
    Err(error)
}

/// Replays a queued rename (`from` and `to` are the server names when it was queued, which
/// the earlier replayed changes made true again).
pub(crate) async fn replay_rename<C: Connector>(
    session: &mut C::Session,
    from: &str,
    to: &str,
) -> Result<(), Error> {
    let Err(error) = session.rename_mailbox(from, to).await else {
        return Ok(());
    };
    let error = Error::from(error);
    // Done already (e.g. the connection broke after the server answered).
    if !error.is_transient() && listed(session, to).await? && !listed(session, from).await? {
        return Ok(());
    }
    Err(error)
}

/// Replays a queued delete, then drops the mailbox here. One the server no longer has counts
/// as deleted. One that received mail since the delete was queued (its messages were moved
/// out before, in the same batch) is refused: DELETE would destroy that mail. So is one that
/// still holds a folder (whose own delete, queued before, was refused): the folders inside a
/// deleted one are deleted first.
pub(crate) async fn replay_delete<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    mailbox: MailboxId,
) -> Result<(), Error> {
    let held = context
        .store
        .try_run(move |store| stored_inside(store, mailbox))
        .await?;
    if let Some((outer, inner)) = held {
        return Err(Error::Folder(format!(
            "“{}” still holds “{}”, so it was not deleted",
            hermod_imap::display_mailbox_name(&outer),
            hermod_imap::display_mailbox_name(&inner)
        )));
    }
    let name = crate::replay::mailbox_name(context, mailbox).await?;
    if let Some(name) = &name
        && holds_mail(session, name).await?
    {
        return Err(Error::Folder(format!(
            "“{}” received new mail on the server, so it was not deleted",
            hermod_imap::display_mailbox_name(name)
        )));
    }
    if let Some(name) = name
        && let Err(error) = session.delete_mailbox(&name).await
    {
        let error = Error::from(error);
        // Gone on the server already counts as deleted.
        if error.is_transient() || listed(session, &name).await? {
            return Err(error);
        }
    }
    context
        .store
        .run(move |store| store.remove_mailbox(mailbox))
        .await
}

/// The stored name of the mailbox and of a stored mailbox inside it, if there is one.
fn stored_inside(store: &Store, mailbox: MailboxId) -> Result<Option<(String, String)>, Error> {
    let Some((account, name)) = store.mailbox(mailbox)? else {
        return Ok(None);
    };
    let mailboxes = store.mailboxes(&account)?;
    let delimiter = mailboxes
        .iter()
        .find(|known| known.id == mailbox)
        .and_then(|known| known.delimiter.as_deref()?.chars().next())
        .or_else(|| account_delimiter(&mailboxes));
    Ok(mailboxes
        .into_iter()
        .find(|known| {
            inner_rest(&known.name, &name, delimiter).is_some_and(|rest| !rest.is_empty())
        })
        .map(|inner| (name, inner.name)))
}

/// Whether the mailbox holds messages not marked `\Deleted` (moves without UIDPLUS leave
/// those). A mailbox that cannot be selected holds none here: DELETE decides about it. INBOX is
/// selected again afterwards, so the mailbox is not deleted while selected.
async fn holds_mail(session: &mut impl ImapSession, name: &str) -> Result<bool, Error> {
    let status = match session.select(name).await {
        Ok(status) => status,
        Err(error) => {
            let error = Error::from(error);
            return if error.is_transient() {
                Err(error)
            } else {
                Ok(false)
            };
        }
    };
    let holds = status.message_count > 0
        && session
            .fetch_flags(&UidSet::all(), None)
            .await?
            .messages
            .iter()
            .any(|message| !message.flags.contains("\\Deleted"));
    session.select("INBOX").await?;
    Ok(holds)
}

async fn listed(session: &mut impl ImapSession, name: &str) -> Result<bool, Error> {
    Ok(session
        .list_mailboxes()
        .await?
        .iter()
        .any(|mailbox| mailbox.name == name))
}

/// Takes a refused folder change back here: a created folder goes, a renamed one gets its old
/// name back. A deleted one shows again by itself once its change is dropped; the messages
/// the delete moved to Trash are moved back.
pub(crate) fn revert(store: &Store, operation: &Operation) {
    // Best effort: the row may be gone, or the old name taken meanwhile.
    match operation {
        Operation::CreateMailbox { mailbox } => {
            let _ = store.remove_mailbox(*mailbox);
        }
        Operation::RenameMailbox {
            mailbox,
            from,
            to,
            delimiter,
        } => {
            if let Ok(Some((account, current))) = store.mailbox(*mailbox)
                && let Some(rest) = inner_rest(&current, to, *delimiter)
            {
                let outer = &current[..current.len() - rest.len()];
                let _ = store.rename_mailboxes(&account, outer, from, *delimiter);
            }
        }
        Operation::DeleteMailbox { mailbox, trashed } => {
            let _ = restore_trashed(store, *mailbox, trashed);
        }
        _ => {}
    }
}

/// Moves the messages a refused folder delete moved to Trash back into the folder (queued like
/// any move). Those no longer listed in Trash (moved on or deleted since) stay where they are.
fn restore_trashed(store: &Store, mailbox: MailboxId, trashed: &[MessageId]) -> Result<(), Error> {
    let Some((account, _)) = store.mailbox(mailbox)? else {
        return Ok(());
    };
    let Some(trash) = MailboxRole::Trash.find(store, &account)? else {
        return Ok(());
    };
    store.atomically(|store| {
        let queueing = Queueing {
            batch: store.new_batch()?,
            not_before: 0,
        };
        for message in trashed {
            let in_trash = store.message_state(*message).is_ok_and(|state| {
                state.pending_mailbox.is_none() && state.location.mailbox == trash.id
            });
            if in_trash {
                crate::operations::move_message(store, *message, mailbox, queueing)?;
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_are_checked() {
        assert_eq!(valid_leaf("  Projects ", Some('/')).unwrap(), "Projects");
        for bad in ["", "  ", "a/b", "a*", "50%", "a\nb"] {
            assert!(valid_leaf(bad, Some('/')).is_err(), "{bad:?}");
        }
        assert_eq!(valid_leaf("a/b", Some('.')).unwrap(), "a/b");
    }

    #[test]
    fn queued_renames_map_server_and_stored_names() {
        let renames = [
            Rename {
                from: "A".to_owned(),
                to: "B".to_owned(),
                delimiter: Some('/'),
            },
            Rename {
                from: "B/x".to_owned(),
                to: "C".to_owned(),
                delimiter: Some('/'),
            },
        ];
        let local = |name: &str| {
            renames
                .iter()
                .fold(name.to_owned(), |name, r| r.apply(&name))
        };
        let server = |name: &str| {
            renames
                .iter()
                .rev()
                .fold(name.to_owned(), |name, r| r.undo(&name))
        };
        assert_eq!(local("A/x/y"), "C/y");
        assert_eq!(server("C/y"), "A/x/y");
        assert_eq!(local("A"), "B");
        assert_eq!(server("B"), "A");
        assert_eq!(local("AB"), "AB");
        assert_eq!(server("Other"), "Other");
    }

    #[test]
    fn a_server_folder_named_like_a_pending_rename_target_is_shadowed() {
        let renames = [Rename {
            from: "A".to_owned(),
            to: "B".to_owned(),
            delimiter: Some('/'),
        }];
        assert!(is_shadowed(&renames, "B"));
        assert!(is_shadowed(&renames, "B/x"));
        assert!(!is_shadowed(&renames, "A"));
        assert!(!is_shadowed(&renames, "A/x"));
        assert!(!is_shadowed(&renames, "BC"));
        assert!(!is_shadowed(&[], "B"));
    }

    #[test]
    fn inner_names_follow_their_outer_folder() {
        assert_eq!(inner_rest("A/b/c", "A", Some('/')), Some("/b/c"));
        assert_eq!(inner_rest("A", "A", Some('/')), Some(""));
        assert_eq!(inner_rest("AB", "A", Some('/')), None);
        assert_eq!(inner_rest("A/b", "A", None), None);
    }
}
