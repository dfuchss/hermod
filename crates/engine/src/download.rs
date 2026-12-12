//! The download options of the IMAP accounts (`[[download]]` in the accounts file): which
//! folders sync, and which bodies come with the mail (the rest is stored by its header, see
//! [`crate::bodies`]). They are shared with the actors, which read them when a sync starts, so
//! a change takes effect with the next sync.

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::{AccountId, MailboxId};
use hermod_protocol::{DownloadOptions, FolderDownload};
use std::collections::{HashMap, HashSet};
use std::sync::{PoisonError, RwLock};

/// The download options of every account, as the settings screen changes them.
#[derive(Debug, Default)]
pub(crate) struct DownloadBook {
    options: RwLock<Vec<DownloadOptions>>,
}

impl DownloadBook {
    /// Every entry, for the accounts file.
    pub(crate) fn snapshot(&self) -> Vec<DownloadOptions> {
        self.options
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The options of `account` (the defaults without an entry).
    pub(crate) fn of(&self, account: &AccountId) -> DownloadOptions {
        let id = account.to_string();
        self.options
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|options| options.account == id)
            .cloned()
            .unwrap_or_else(|| DownloadOptions {
                account: id,
                ..DownloadOptions::default()
            })
    }

    /// Replaces the entry of `options.account` (an entry with the defaults is dropped);
    /// returns every entry as it was.
    fn replace(&self, options: DownloadOptions) -> Vec<DownloadOptions> {
        let mut entries = self.options.write().unwrap_or_else(PoisonError::into_inner);
        let old = entries.clone();
        entries.retain(|entry| entry.account != options.account);
        if !options.is_default() {
            entries.push(options);
        }
        old
    }

    /// Gives the folder options of `account` the new names of renamed folders (`renamed`:
    /// old and new name); returns every entry as it was if any changed.
    fn rename_folders(
        &self,
        account: &AccountId,
        renamed: &HashMap<String, String>,
    ) -> Option<Vec<DownloadOptions>> {
        let id = account.to_string();
        let mut entries = self.options.write().unwrap_or_else(PoisonError::into_inner);
        let old = entries.clone();
        let mut changed = false;
        let folders = entries
            .iter_mut()
            .filter(|entry| entry.account == id)
            .flat_map(|entry| entry.folders.iter_mut());
        for folder in folders {
            if let Some(name) = renamed.get(&folder.name) {
                folder.name.clone_from(name);
                changed = true;
            }
        }
        changed.then_some(old)
    }

    fn restore(&self, entries: Vec<DownloadOptions>) {
        *self.options.write().unwrap_or_else(PoisonError::into_inner) = entries;
    }

    /// Drops the entry of a removed account.
    pub(crate) fn forget(&self, account: &AccountId) {
        let id = account.to_string();
        self.options
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|entry| entry.account != id);
    }
}

impl<C: Connector> Engine<C> {
    /// Takes the download options of the accounts file (`[[download]]`). Entries of accounts
    /// the engine does not have stay in the file but are not used.
    #[must_use]
    pub fn with_downloads(self, downloads: Vec<DownloadOptions>) -> Self {
        self.downloads.restore(downloads);
        self
    }

    /// The download options of an IMAP account (POP3 accounts download everything: their
    /// server keeps nothing Hermod could fetch later).
    pub fn download_options(&self, account: &AccountId) -> Result<DownloadOptions, Error> {
        let config = self.account(account)?;
        if config.pop3().is_some() {
            return Err(Error::NotImapAccount(account.to_string()));
        }
        Ok(self.downloads.of(account))
    }

    /// Replaces the download options of an IMAP account and saves them. They take effect with
    /// the next sync: folders no longer synced keep their stored mail; a policy that allows
    /// more downloads the missing bodies, newest first, a batch at a time.
    pub async fn set_download_options(&self, options: DownloadOptions) -> Result<(), Error> {
        let account = AccountId::new(options.account.as_str())
            .map_err(|_| Error::UnknownAccount(options.account.clone()))?;
        self.download_options(&account)?;
        let options = checked(options)?;
        let old = self.downloads.replace(options);
        let saved = self.save_config().await;
        if saved.is_err() {
            self.downloads.restore(old);
        }
        saved
    }

    /// The ids and names of the account's stored mailboxes.
    pub(crate) async fn mailbox_names(
        &self,
        account: &AccountId,
    ) -> Result<Vec<(MailboxId, String)>, Error> {
        let account = account.clone();
        let mailboxes = self
            .store
            .read(move |store| store.mailboxes(&account))
            .await?;
        Ok(mailboxes
            .into_iter()
            .map(|mailbox| (mailbox.id, mailbox.name))
            .collect())
    }

    /// After folders of `account` were renamed here (`before`: the ids and names of its
    /// mailboxes before), their download options follow them to their new names, so a folder
    /// left out of the sync stays out. A folder renamed by another client loses its options.
    pub(crate) async fn follow_renamed_folders(
        &self,
        account: &AccountId,
        before: Vec<(MailboxId, String)>,
    ) -> Result<(), Error> {
        let after: HashMap<MailboxId, String> =
            self.mailbox_names(account).await?.into_iter().collect();
        let renamed: HashMap<String, String> = before
            .into_iter()
            .filter_map(|(id, old)| {
                let new = after.get(&id)?;
                (*new != old).then(|| (old, new.clone()))
            })
            .collect();
        let Some(old) = self.downloads.rename_folders(account, &renamed) else {
            return Ok(());
        };
        let saved = self.save_config().await;
        if saved.is_err() {
            self.downloads.restore(old);
        }
        saved
    }

    /// Syncs one folder now, also one the download options leave out (it was opened); returns
    /// once it is synced.
    pub async fn sync_folder(&self, mailbox: MailboxId) -> Result<(), Error> {
        let (account, name) = self
            .store
            .read(move |store| store.mailbox(mailbox))
            .await?
            .ok_or_else(|| Error::InvalidSettings(format!("there is no folder {}", mailbox.0)))?;
        if self.account(&account)?.pop3().is_some() {
            // Local folders: nothing to fetch.
            return Ok(());
        }
        self.sync_mailbox_named(&account, name).await
    }
}

/// `options` with its folders checked (a name, each once) and those that keep the account's
/// options dropped.
fn checked(mut options: DownloadOptions) -> Result<DownloadOptions, Error> {
    let mut seen = HashSet::new();
    for folder in &options.folders {
        if folder.name.is_empty() || folder.name.contains(['\r', '\n']) {
            return Err(Error::InvalidSettings(
                "a folder of the download options has no valid name".to_owned(),
            ));
        }
        if !seen.insert(folder.name.as_str()) {
            return Err(Error::InvalidSettings(format!(
                "the download options name the folder {} twice",
                folder.name
            )));
        }
    }
    options
        .folders
        .retain(|folder: &FolderDownload| !folder.sync || folder.policy.is_some());
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_protocol::{BodyDownload, DownloadPolicy};

    fn folder(name: &str, sync: bool) -> FolderDownload {
        FolderDownload {
            name: name.to_owned(),
            sync,
            policy: None,
        }
    }

    #[test]
    fn folders_are_named_once_and_plain_ones_are_dropped() {
        let options = DownloadOptions {
            account: "work".to_owned(),
            policy: DownloadPolicy {
                bodies: BodyDownload::Headers,
                ..DownloadPolicy::default()
            },
            folders: vec![folder("Archive", false), folder("Lists", true)],
        };
        let kept = checked(options.clone()).unwrap();
        assert_eq!(kept.folders, [folder("Archive", false)]);
        let twice = DownloadOptions {
            folders: vec![folder("Archive", false), folder("Archive", true)],
            ..options.clone()
        };
        assert!(checked(twice).is_err());
        let nameless = DownloadOptions {
            folders: vec![folder("", false)],
            ..options
        };
        assert!(checked(nameless).is_err());
    }

    #[test]
    fn the_book_keeps_only_options_that_differ() {
        let book = DownloadBook::default();
        let work = AccountId::new("work").unwrap();
        assert!(book.of(&work).is_default());
        let options = DownloadOptions {
            account: "work".to_owned(),
            folders: vec![folder("Archive", false)],
            ..DownloadOptions::default()
        };
        book.replace(options.clone());
        assert_eq!(book.of(&work), options);
        book.replace(DownloadOptions {
            account: "work".to_owned(),
            ..DownloadOptions::default()
        });
        assert_eq!(book.snapshot(), Vec::new(), "defaults are no entry");
        book.replace(options.clone());
        let renamed = HashMap::from([
            ("Archive".to_owned(), "Old".to_owned()),
            ("Old".to_owned(), "Older".to_owned()),
        ]);
        assert_eq!(book.rename_folders(&work, &renamed), Some(vec![options]));
        assert_eq!(
            book.of(&work).folders,
            [folder("Old", false)],
            "renamed once"
        );
        assert_eq!(book.rename_folders(&work, &HashMap::new()), None);
        book.forget(&work);
        assert_eq!(book.snapshot(), Vec::new(), "forgotten");
    }
}
