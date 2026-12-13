//! Client-side mail rules (`[[rule]]` in the accounts file): an ordered list of conditions and
//! actions, run on new mail in an INBOX (IMAP and POP3, after the sync stored it and before it
//! is announced, so mail a rule moves away or marks read is no news) and on demand on a folder.
//!
//! Actions go through the op queue (see `apply.rs`), so they work offline and replay like the
//! user's own changes. No rule runs twice on a message (see `applied.rs`). A rule whose folder
//! is deleted is turned off with its reason (`problem`) and an [`EngineEvent::RuleDisabled`];
//! the accounts file learns it at the next save, which the settings screen's list triggers.

mod applied;
mod apply;
mod matching;
mod validate;

use crate::actor::ActorContext;
use crate::connector::Connector;
use crate::engine::{ActionId, Engine};
use crate::error::Error;
use crate::sync::Synced;
use hermod_core::{AccountId, MailboxId, MessageId};
use hermod_protocol::{EngineEvent, MailRule, RuleRun};
use hermod_store::Store;
use matching::CompiledRule;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

/// The memory of the mail the rules handled, in the data directory.
pub(crate) const APPLIED_FILE: &str = "rules-applied.json";

/// How many messages of a folder are read at a time for a run on demand.
const PAGE: usize = 500;

/// How many runs on demand are kept for an undo.
const UNDOABLE_RUNS: usize = 32;

/// The rules and their memory, shared by the engine and the account actors.
pub(crate) struct RuleBook {
    rules: RwLock<Vec<MailRule>>,
    /// The engine turned a rule off (or dropped an account from one): the accounts file is
    /// behind until the next save.
    unsaved: AtomicBool,
    applied: Mutex<applied::Applied>,
    /// What runs on demand remembered, by their action, while they can be undone.
    undoable: Mutex<HashMap<i64, Vec<(String, String)>>>,
}

impl RuleBook {
    /// `applied`: the memory's file; None keeps it in memory.
    /// Rules remembering what they handled in `applied`; nothing is written while `paused`
    /// (the data directory is being moved).
    pub(crate) fn new(applied: Option<PathBuf>, paused: crate::relocation::Pause) -> Self {
        Self {
            rules: RwLock::default(),
            unsaved: AtomicBool::new(false),
            applied: Mutex::new(applied::Applied::new(applied).pausing(paused)),
            undoable: Mutex::default(),
        }
    }

    pub(crate) fn snapshot(&self) -> Vec<MailRule> {
        self.rules
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces the rules; returns the old ones.
    fn replace(&self, rules: Vec<MailRule>) -> Vec<MailRule> {
        std::mem::replace(
            &mut *self.rules.write().unwrap_or_else(PoisonError::into_inner),
            rules,
        )
    }

    /// Messages got other bytes (see [`applied::Applied::carry_over`]); saved at once.
    pub(crate) fn carry_over(&self, renamed: &[(String, String)]) {
        let mut applied = self.applied();
        if applied.carry_over(renamed) {
            // A memory that could not be written only means a rule may run again.
            let _ = applied.save();
        }
    }

    fn applied(&self) -> MutexGuard<'_, applied::Applied> {
        self.applied.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps what the run `action` remembered, to forget it should the run be undone.
    fn keep_for_undo(&self, action: i64, remembered: Vec<(String, String)>) {
        let mut undoable = self.undoable.lock().unwrap_or_else(PoisonError::into_inner);
        // Only the newest runs can still be undone.
        if undoable.len() >= UNDOABLE_RUNS {
            undoable.clear();
        }
        undoable.insert(action, remembered);
    }

    /// The run `action` was undone: its rules may run on that mail again.
    pub(crate) fn undone(&self, action: i64) {
        let remembered = self
            .undoable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&action);
        let Some(remembered) = remembered else {
            return;
        };
        let mut applied = self.applied();
        for (rule, hash) in &remembered {
            applied.remove(rule, hash);
        }
        // At worst the rules leave this mail alone later.
        let _ = applied.save();
    }

    /// Keeps on a rule only the problem the engine gave it: the settings screen sends it back
    /// as it got it, and no other text belongs there.
    fn known_problems(&self, mut rules: Vec<MailRule>) -> Vec<MailRule> {
        let current = self.snapshot();
        for rule in rules.iter_mut().filter(|rule| rule.problem.is_some()) {
            rule.problem = current
                .iter()
                .find(|known| known.id == rule.id)
                .and_then(|known| known.problem.clone());
        }
        rules
    }

    /// Turns the rule off, with the reason.
    fn disable(&self, id: &str, reason: &str) {
        let mut rules = self.rules.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(rule) = rules.iter_mut().find(|rule| rule.id == id) {
            rule.enabled = false;
            rule.problem = Some(reason.to_owned());
            self.unsaved.store(true, Ordering::SeqCst);
        }
    }

    /// Turns off every enabled rule whose folder is gone; their names and the reason.
    fn check_folders(&self, store: &Store) -> Result<Vec<(String, String)>, Error> {
        let mut disabled = Vec::new();
        for rule in self.snapshot().into_iter().filter(|rule| rule.enabled) {
            if let Some(reason) = missing_folder(store, &rule)? {
                self.disable(&rule.id, &reason);
                disabled.push((rule.name, reason));
            }
        }
        Ok(disabled)
    }

    /// The enabled rules for mail of `account`, compiled, in order. A rule whose folder is
    /// gone is turned off (and added to `disabled`); one whose folder is in another account
    /// (edited by hand) is left out.
    fn ready_rules(
        &self,
        store: &Store,
        account: &AccountId,
        disabled: &mut Vec<(String, String)>,
    ) -> Result<Vec<CompiledRule>, Error> {
        let mut ready = Vec::new();
        let candidates = self
            .snapshot()
            .into_iter()
            .filter(|rule| rule.enabled && rule.applies_to(account.as_str()));
        for rule in candidates {
            if let Some(reason) = missing_folder(store, &rule)? {
                self.disable(&rule.id, &reason);
                disabled.push((rule.name, reason));
                continue;
            }
            let elsewhere = rule.folders().any(|folder| {
                !matches!(folder_owner(store, MailboxId(folder)), Ok(Some(owner)) if &owner == account)
            });
            if elsewhere {
                continue;
            }
            match CompiledRule::new(rule.clone()) {
                Ok(compiled) => ready.push(compiled),
                Err(reason) => {
                    self.disable(&rule.id, &reason);
                    disabled.push((rule.name, reason));
                }
            }
        }
        Ok(ready)
    }
}

/// Why the rule cannot run: a folder it moves or copies to is gone.
fn missing_folder(store: &Store, rule: &MailRule) -> Result<Option<String>, Error> {
    for folder in rule.folders() {
        if folder_owner(store, MailboxId(folder))?.is_none() {
            return Ok(Some(
                "Its folder was deleted, so the rule was turned off. Choose another folder to \
                 turn it on again."
                    .to_owned(),
            ));
        }
    }
    Ok(None)
}

/// The account of a stored folder; None if there is none, or its delete is queued.
pub(crate) fn folder_owner(store: &Store, folder: MailboxId) -> Result<Option<AccountId>, Error> {
    let Some((account, _)) = store.mailbox(folder)? else {
        return Ok(None);
    };
    if crate::folders::pending_deletes(store, &account)?.contains(&folder) {
        return Ok(None);
    }
    Ok(Some(account))
}

/// Every message listed in the folder, newest first.
fn folder_messages(store: &Store, folder: MailboxId) -> Result<Vec<MessageId>, Error> {
    let mut messages = Vec::new();
    loop {
        let page = store.list_messages(folder, messages.len(), PAGE)?;
        let full = page.len() == PAGE;
        messages.extend(page.into_iter().map(|summary| summary.id));
        if !full {
            return Ok(messages);
        }
    }
}

impl<C: Connector> Engine<C> {
    /// Takes the rules of the accounts file (`[[rule]]`), as they are: they were checked when
    /// saved (a hand-edited rule that cannot run is turned off when it would). A hand-written
    /// rule without a usable id gets one, saved with the next save.
    #[must_use]
    pub fn with_rules(self, mut rules: Vec<MailRule>) -> Self {
        if validate::give_ids(&mut rules) {
            self.rules.unsaved.store(true, Ordering::SeqCst);
        }
        self.rules.replace(rules);
        self
    }

    /// The rules, in the order they run. A rule whose folder was deleted is turned off now
    /// (and saved so).
    pub async fn mail_rules(&self) -> Result<Vec<MailRule>, Error> {
        let book = Arc::clone(&self.rules);
        let disabled = self
            .store
            .try_read(move |store| book.check_folders(store))
            .await?;
        self.rules_disabled(disabled);
        self.save_rules_if_changed().await?;
        Ok(self.rules.snapshot())
    }

    /// Replaces the rules (all of them, in order) and saves them; returns them as saved, new
    /// ones with their ids. See `validate.rs` for what is refused.
    pub async fn set_mail_rules(&self, rules: Vec<MailRule>) -> Result<Vec<MailRule>, Error> {
        let accounts: Vec<AccountId> = self
            .account_configs()
            .into_iter()
            .map(|account| account.id)
            .collect();
        let rules = self
            .store
            .try_read(move |store| validate::checked(store, &accounts, rules))
            .await?;
        let rules = self.rules.known_problems(rules);
        let old = self.rules.replace(rules);
        if let Err(error) = self.save_config().await {
            self.rules.replace(old);
            return Err(error);
        }
        self.rules.unsaved.store(false, Ordering::SeqCst);
        let rules = self.rules.snapshot();
        let kept: HashSet<&str> = rules.iter().map(|rule| rule.id.as_str()).collect();
        let mut applied = self.rules.applied();
        applied.keep_rules(&kept);
        // Only forgetting: should it fail, deleted rules' entries stay a while longer.
        let _ = applied.save();
        drop(applied);
        Ok(rules)
    }

    /// Runs the rules on every message in the folder ("Run rules now"), as one action: undo
    /// takes back its moves, deletes and copies while the undo window holds them. Mail a rule
    /// already handled is left alone.
    pub async fn run_rules(&self, folder: MailboxId) -> Result<RuleRun, Error> {
        let (account, _) = self
            .store
            .read(move |store| store.mailbox(folder))
            .await?
            .ok_or_else(|| Error::UnknownMailbox {
                account: String::new(),
                mailbox: format!("#{}", folder.0),
            })?;
        let local = self.account(&account)?.pop3().is_some();
        let hold = self.hold_until();
        let book = Arc::clone(&self.rules);
        let run_account = account.clone();
        let outcome = self
            .store
            .try_run(move |store| {
                let messages = folder_messages(store, folder)?;
                let run = apply::Run {
                    account: run_account,
                    messages,
                    local,
                    hold,
                };
                apply::run(store, &book, run)
            })
            .await?;
        self.rules_disabled(outcome.disabled);
        self.save_rules_if_changed().await?;
        let action = outcome.batch.map(|batch| ActionId(batch.0));
        if let Some(action) = action {
            self.remember_local_moves(action, outcome.local_moves);
            if outcome.undoable {
                self.rules.keep_for_undo(action.0, outcome.remembered);
            }
        }
        if outcome.queued {
            self.replay_soon(&account).await?;
        }
        Ok(RuleRun {
            checked: outcome.checked,
            matched: outcome.matched,
            action: action.map(|action| action.0),
            undoable: outcome.undoable,
        })
    }

    /// Drops a removed account from the rules; a rule left without an account is turned off.
    pub(crate) fn forget_rules_of(&self, account: &AccountId) {
        let mut rules = self
            .rules
            .rules
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for rule in rules.iter_mut() {
            let Some(chosen) = &mut rule.accounts else {
                continue;
            };
            if chosen.iter().any(|known| known == account.as_str()) {
                chosen.retain(|known| known != account.as_str());
                if chosen.is_empty() {
                    rule.enabled = false;
                    rule.problem =
                        Some("Its account was removed, so the rule was turned off.".to_owned());
                }
                self.rules.unsaved.store(true, Ordering::SeqCst);
            }
        }
    }

    fn rules_disabled(&self, disabled: Vec<(String, String)>) {
        for (rule, reason) in disabled {
            // No subscriber is fine.
            let _ = self.events.send(EngineEvent::RuleDisabled { rule, reason });
        }
    }

    /// Saves the accounts file if the engine changed a rule itself.
    async fn save_rules_if_changed(&self) -> Result<(), Error> {
        if !self.rules.unsaved.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        let saved = self.save_config().await;
        if saved.is_err() {
            self.rules.unsaved.store(true, Ordering::SeqCst);
        }
        saved
    }
}

/// Runs the rules on the new mail of a sync of the actor's account, before it is announced:
/// mail a rule moved away, deleted or marked read is no news. True if changes were queued (the
/// actor replays them then). A failure leaves the mail where it arrived and is reported.
pub(crate) async fn on_arrival<C: Connector>(
    context: &ActorContext<C>,
    mut synced: Synced,
) -> (Synced, bool) {
    if synced.fresh.is_empty() {
        return (synced, false);
    }
    let book = Arc::clone(&context.rules);
    let run = apply::Run {
        account: context.account.id.clone(),
        messages: std::mem::take(&mut synced.fresh),
        local: context.account.pop3().is_some(),
        hold: 0,
    };
    match context
        .store
        .try_run(move |store| apply::run(store, &book, run))
        .await
    {
        Ok(outcome) => {
            for (rule, reason) in outcome.disabled {
                context.emit(EngineEvent::RuleDisabled { rule, reason });
            }
            synced
                .news
                .retain(|item| !outcome.quieted.contains(&MessageId(item.id)));
            (synced, outcome.queued)
        }
        Err(error) => {
            context.emit(EngineEvent::RulesFailed {
                account: context.account.id.to_string(),
                error: error.to_string(),
            });
            (synced, false)
        }
    }
}
