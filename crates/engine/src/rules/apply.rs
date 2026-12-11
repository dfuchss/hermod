//! Running the rules on messages of one account: first a plan per message (what the matching
//! rules do, in order), then the plans go through the op queue as one batch, as the user's
//! own changes do: they show at once, replay on the server when it is reachable, and moves,
//! deletes and copies can be undone while the batch is held. Local mail of a POP3 account
//! changes at once, as there.

use super::RuleBook;
use super::applied::Applied;
use super::matching::{CompiledRule, Mail};
use crate::error::Error;
use crate::operations::{self, MailboxRole, Queueing};
use hermod_core::{AccountId, MailboxId, MessageId};
use hermod_protocol::RuleAction;
use hermod_store::{Batch, MessageSummary, Store};
use std::collections::HashSet;

const SEEN: &str = "\\Seen";
const FLAGGED: &str = "\\Flagged";

/// Messages of one account to run the rules on.
pub(crate) struct Run {
    pub(crate) account: AccountId,
    pub(crate) messages: Vec<MessageId>,
    /// Local mail of a POP3 account: changed at once, nothing queued.
    pub(crate) local: bool,
    /// When queued moves, deletes and copies are due (Unix milliseconds); 0: at once.
    pub(crate) hold: i64,
}

/// What a run did.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    pub(crate) checked: usize,
    pub(crate) matched: usize,
    /// The batch of the changes (the action to undo), if there were any.
    pub(crate) batch: Option<Batch>,
    /// Changes were queued for the server.
    pub(crate) queued: bool,
    /// The changes can be undone while they are held (only moves, deletes and copies).
    pub(crate) undoable: bool,
    /// Local mail moved, with where it was (for the undo).
    pub(crate) local_moves: Vec<(MessageId, MailboxId)>,
    /// Messages a rule moved away, deleted or marked read: no news.
    pub(crate) quieted: HashSet<MessageId>,
    /// Rules turned off during the run: name and why.
    pub(crate) disabled: Vec<(String, String)>,
    /// The rules that ran, by message hash (forgotten again if the run is undone).
    pub(crate) remembered: Vec<(String, String)>,
}

/// Where a message goes in the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Destination {
    Folder(MailboxId),
    Trash,
    Junk,
}

/// What the matching rules do with one message.
#[derive(Debug)]
struct Plan {
    message: MessageId,
    hash: String,
    read: bool,
    flag: bool,
    copies: Vec<MailboxId>,
    destination: Option<Destination>,
    /// The rules whose actions are in the plan (first run on this message).
    rules: Vec<String>,
}

impl Plan {
    /// Takes the rule's actions in; nothing after the message leaves its folder.
    fn take(&mut self, actions: &[RuleAction], summary: &MessageSummary) {
        for action in actions {
            if self.destination.is_some() {
                return;
            }
            match *action {
                RuleAction::MarkRead => self.read |= !summary.flags.contains(SEEN),
                RuleAction::Flag => self.flag |= !summary.flags.contains(FLAGGED),
                RuleAction::Copy { folder } => {
                    if !self.copies.contains(&MailboxId(folder)) {
                        self.copies.push(MailboxId(folder));
                    }
                }
                RuleAction::Move { folder } => {
                    self.destination = Some(Destination::Folder(MailboxId(folder)));
                }
                RuleAction::Delete => self.destination = Some(Destination::Trash),
                RuleAction::Junk => self.destination = Some(Destination::Junk),
            }
        }
    }

    fn changes_anything(&self) -> bool {
        self.read || self.flag || !self.copies.is_empty() || self.destination.is_some()
    }
}

/// Runs the rules of the book on the messages.
pub(crate) fn run(store: &mut Store, book: &RuleBook, run: Run) -> Result<Outcome, Error> {
    let mut outcome = Outcome::default();
    let rules = book.ready_rules(store, &run.account, &mut outcome.disabled)?;
    if rules.is_empty() {
        return Ok(outcome);
    }
    let needs_headers = rules.iter().any(CompiledRule::needs_headers);
    let mut applied = book.applied();
    let mut plans = Vec::new();
    for message in run.messages {
        // Gone meanwhile (expunged, say): nothing to do.
        let Ok(summary) = store.message_summary(message) else {
            continue;
        };
        outcome.checked += 1;
        let mail = mail_of(store, &summary, needs_headers);
        if let Some(plan) = decide(store, &rules, &mut applied, &summary, &mail)? {
            plans.push(plan);
        }
    }
    outcome.matched = plans.len();
    let changing: Vec<&Plan> = plans
        .iter()
        .filter(|plan| plan.changes_anything())
        .collect();
    if run.local {
        change_locally(store, &run.account, &changing, &mut outcome)?;
        // Local mail moves back only while the undo window holds the action.
        outcome.undoable &= run.hold != 0;
    } else {
        queue(store, &run.account, &changing, run.hold, &mut outcome)?;
    }
    for plan in &plans {
        for rule in &plan.rules {
            applied.insert(rule, &plan.hash);
            outcome.remembered.push((rule.clone(), plan.hash.clone()));
        }
    }
    if !plans.is_empty() {
        // The changes are made; a memory that could not be written only means a rule may run
        // on this mail again.
        let _ = applied.save();
    }
    Ok(outcome)
}

/// The message as the rules see it, lowercase.
fn mail_of(store: &Store, summary: &MessageSummary, needs_headers: bool) -> Mail {
    let lower = |text: &Option<String>| text.as_deref().map(str::to_lowercase);
    let envelope = &summary.envelope;
    Mail {
        from: lower(&envelope.from),
        to: lower(&envelope.to),
        cc: lower(&envelope.cc),
        subject: lower(&envelope.subject),
        size: summary.size,
        has_attachments: summary.has_attachments,
        // A missing blob only fails the header conditions.
        raw: needs_headers
            .then(|| store.raw_message(summary.id).ok())
            .flatten(),
    }
}

/// The plan for one message: the actions of the matching rules that have not run on it yet.
/// Matching stops after a rule with `stop`, and once a rule moves the message away.
fn decide(
    store: &Store,
    rules: &[CompiledRule],
    applied: &mut Applied,
    summary: &MessageSummary,
    mail: &Mail,
) -> Result<Option<Plan>, Error> {
    let mut plan = Plan {
        message: summary.id,
        hash: String::new(),
        read: false,
        flag: false,
        copies: Vec::new(),
        destination: None,
        rules: Vec::new(),
    };
    let mut matched = false;
    for compiled in rules {
        if !compiled.matches(mail) {
            continue;
        }
        if !matched {
            plan.hash = store.message_hash(summary.id)?;
            matched = true;
        }
        let rule = &compiled.rule;
        if !applied.contains(&rule.id, &plan.hash) {
            plan.take(&rule.actions, summary);
            plan.rules.push(rule.id.clone());
        }
        if rule.stop || rule.actions.iter().any(RuleAction::is_final) {
            break;
        }
    }
    Ok((!plan.rules.is_empty()).then_some(plan))
}

/// Queues the plans' changes in one batch: flags first, then copies, then moves and deletes
/// (so each kind replays as one command per folder).
fn queue(
    store: &Store,
    account: &AccountId,
    plans: &[&Plan],
    hold: i64,
    outcome: &mut Outcome,
) -> Result<(), Error> {
    if plans.is_empty() {
        return Ok(());
    }
    let junk = MailboxRole::Junk.find(store, account)?.map(|junk| junk.id);
    let (batch, flagged, quieted) = store.atomically(|store| {
        let batch = store.new_batch()?;
        let queueing = Queueing {
            batch,
            not_before: hold,
        };
        let mut flagged = false;
        let mut quieted = Vec::new();
        for plan in plans {
            for (wanted, flag) in [(plan.read, SEEN), (plan.flag, FLAGGED)] {
                if wanted {
                    operations::change_flag(store, plan.message, flag, true, batch)?;
                    flagged = true;
                }
            }
            if plan.read {
                quieted.push(plan.message);
            }
        }
        for plan in plans {
            for folder in &plan.copies {
                operations::copy_message(store, plan.message, *folder, queueing)?;
            }
        }
        for plan in plans {
            let moved = match plan.destination {
                Some(Destination::Folder(folder)) => {
                    operations::move_message(store, plan.message, folder, queueing).map(Some)
                }
                Some(Destination::Trash) => {
                    operations::delete_message(store, plan.message, queueing).map(Some)
                }
                Some(Destination::Junk) => junk
                    .map(|junk| operations::move_message(store, plan.message, junk, queueing))
                    .transpose(),
                None => Ok(None),
            }?;
            if moved.is_some() {
                quieted.push(plan.message);
            }
        }
        Ok::<_, Error>((batch, flagged, quieted))
    })?;
    outcome.batch = Some(batch);
    outcome.queued = true;
    outcome.undoable = hold != 0 && !flagged;
    outcome.quieted.extend(quieted);
    Ok(())
}

/// Changes local mail at once, message by message (as the user's own changes of it).
fn change_locally(
    store: &mut Store,
    account: &AccountId,
    plans: &[&Plan],
    outcome: &mut Outcome,
) -> Result<(), Error> {
    if plans.is_empty() {
        return Ok(());
    }
    let junk = MailboxRole::Junk.find(store, account)?.map(|junk| junk.id);
    let mut reversible = true;
    for plan in plans {
        let before = store.message_location(plan.message)?.mailbox;
        for (wanted, flag) in [(plan.read, SEEN), (plan.flag, FLAGGED)] {
            if wanted {
                crate::pop::set_flag(store, plan.message, flag, true)?;
                reversible = false;
            }
        }
        if plan.read {
            outcome.quieted.insert(plan.message);
        }
        for folder in &plan.copies {
            crate::pop::copy_message(store, plan.message, *folder)?;
            reversible = false;
        }
        match plan.destination {
            Some(Destination::Folder(folder)) => {
                crate::pop::move_message(store, plan.message, folder)?;
            }
            Some(Destination::Trash) => crate::pop::delete_message(store, plan.message)?,
            Some(Destination::Junk) => match junk {
                Some(junk) => crate::pop::move_message(store, plan.message, junk)?,
                None => continue,
            },
            None => continue,
        }
        outcome.quieted.insert(plan.message);
        match store.message_location(plan.message) {
            Ok(after) if after.mailbox != before => {
                outcome.local_moves.push((plan.message, before));
            }
            Ok(_) => {}
            // Deleted for good (it was in Trash): no way back.
            Err(_) => reversible = false,
        }
    }
    outcome.batch = Some(store.new_batch()?);
    outcome.undoable = reversible && !outcome.local_moves.is_empty();
    Ok(())
}
