//! Replays the op queue on the server before every sync: the head of the account's queue first,
//! together with the rest of its batch where they agree (one UID set per command).
//!
//! The server wins: a message expunged there drops its change, and with CONDSTORE a flag
//! change on a message that changed there meanwhile (`UNCHANGEDSINCE` fails) is dropped and the
//! local flags are refreshed. A change the server refuses is dropped and reported (a refused
//! flag change refreshes the local flags too, a refused move or delete shows the message
//! again); network trouble stops the replay and keeps the rest queued. A held head (the undo
//! window) stops the replay until it is due.

use crate::actor::ActorContext;
use crate::connector::Connector;
use crate::error::Error;
use crate::operations::{
    MessageTarget, Operation, SentCopy, message_key, now_millis, revert_locally, split_changes,
};
use hermod_core::{Flags, MailboxId, MessageId, ModSeq, Uid, UidValidity};
use hermod_imap::{ChangeDetection, FlagAction, ImapSession, MailboxStatus, MessageSize, UidSet};
use hermod_protocol::EngineEvent;
use hermod_store::{NextOperation, QueuedOperation, Store, SyncState};
use std::collections::{BTreeMap, HashMap, HashSet};

/// At most this many messages go into one command.
const MAX_GROUP: usize = 500;

/// Replays the account's queue until it is empty (None) or its head is held (Some: when it is
/// due, Unix milliseconds); stops at the first transient failure.
pub(crate) async fn replay_queue<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
) -> Result<Option<i64>, Error> {
    crate::sync::learn_mailboxes(session, &context.store, &context.account.id).await?;
    loop {
        let account = context.account.id.clone();
        let detection = session.change_detection();
        // Starting the head's batch and reading it are one store task: an undo either took the
        // batch back before, or finds it started.
        let next = context
            .store
            .try_run(
                move |store| match store.start_next_operation(&account, now_millis())? {
                    NextOperation::Empty => Ok(Err(None)),
                    NextOperation::Held(until) => Ok(Err(Some(until))),
                    NextOperation::Due(head) => gather(store, head, detection).map(Ok),
                },
            )
            .await;
        let steps = match next {
            Ok(Ok(steps)) => steps,
            Ok(Err(held)) => return Ok(held),
            Err(error @ Error::BadQueueEntry(_)) => {
                report(context, &error);
                continue;
            }
            Err(error) => return Err(error),
        };
        match replay_steps(session, context, &steps).await {
            Err(error) if error.is_transient() => return Err(error),
            Err(error) => {
                report(context, &error);
                give_up(context, steps).await?;
            }
            Ok(()) => finish(context, steps).await?,
        }
    }
}

pub(crate) fn report<C: Connector>(context: &ActorContext<C>, error: &Error) {
    context.emit(EngineEvent::OperationFailed {
        account: context.account.id.to_string(),
        error: error.to_string(),
    });
}

/// One queued change being replayed, with where its message is now.
struct Step {
    queued: QueuedOperation,
    operation: Operation,
    /// The message as it is addressed now: an earlier replayed move may have relocated it
    /// since the change was queued (a copied move keeps where it was copied from).
    target: Option<MessageTarget>,
    /// How a flag change is stored.
    condition: StoreCondition,
}

/// Whether a flag change is stored with CONDSTORE's `UNCHANGEDSINCE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreCondition {
    /// From this modseq (the queued one, or a newer one recorded since).
    UnchangedSince(ModSeq),
    /// Unconditionally: no CONDSTORE, or no modseq of the message is known (it moved since, or
    /// no completed sync covers it yet).
    None,
}

impl StoreCondition {
    fn modseq(self) -> Option<ModSeq> {
        match self {
            Self::UnchangedSince(modseq) => Some(modseq),
            Self::None => None,
        }
    }
}

/// What one command does for several changes: they must agree in all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GroupKey {
    Flags {
        mailbox: MailboxId,
        uid_validity: Option<UidValidity>,
        changes: BTreeMap<String, bool>,
        condition: StoreCondition,
    },
    Move {
        mailbox: MailboxId,
        uid_validity: Option<UidValidity>,
        destination: MailboxId,
        copied: bool,
    },
    Delete {
        mailbox: MailboxId,
        uid_validity: Option<UidValidity>,
    },
    Copy {
        mailbox: MailboxId,
        uid_validity: Option<UidValidity>,
        destination: MailboxId,
    },
    /// Replayed alone.
    Single(i64),
}

impl Step {
    fn read(
        store: &Store,
        queued: QueuedOperation,
        detection: ChangeDetection,
    ) -> Result<Self, Error> {
        let operation = Operation::parse(&queued)?;
        let target = match &operation {
            Operation::CopiedMove { target, .. } => Some(target.clone()),
            other => other
                .message_target()
                .map(|queued| current_target(store, queued)),
        };
        let condition = flag_condition(store, &operation, target.as_ref(), detection);
        Ok(Self {
            queued,
            operation,
            target,
            condition,
        })
    }

    fn key(&self) -> GroupKey {
        let Some(target) = &self.target else {
            return GroupKey::Single(self.queued.id);
        };
        let (mailbox, uid_validity) = (target.mailbox, target.uid_validity);
        match &self.operation {
            Operation::Flags { changes, .. } => GroupKey::Flags {
                mailbox,
                uid_validity,
                changes: changes.clone(),
                condition: self.condition,
            },
            Operation::Move { destination, .. } | Operation::CopiedMove { destination, .. } => {
                GroupKey::Move {
                    mailbox,
                    uid_validity,
                    destination: *destination,
                    copied: matches!(self.operation, Operation::CopiedMove { .. }),
                }
            }
            Operation::Delete { .. } => GroupKey::Delete {
                mailbox,
                uid_validity,
            },
            Operation::Copy { destination, .. } => GroupKey::Copy {
                mailbox,
                uid_validity,
                destination: *destination,
            },
            Operation::SaveDraft { .. }
            | Operation::DeleteCopy { .. }
            | Operation::CreateMailbox { .. }
            | Operation::RenameMailbox { .. }
            | Operation::DeleteMailbox { .. }
            | Operation::Import(_) => GroupKey::Single(self.queued.id),
        }
    }

    fn uid(&self) -> Option<Uid> {
        self.target.as_ref().map(|target| target.uid)
    }

    fn message(&self) -> Option<MessageId> {
        self.target.as_ref().map(|target| target.message)
    }
}

/// The `UNCHANGEDSINCE` of a flag change: the queued modseq, or a newer one recorded by an
/// earlier replay of this message. Moved since it was queued: the queued modseq belongs to the
/// old mailbox, so the STORE is unconditional (the user's change was made on the message as
/// it was then). So it is while no modseq of the message is known
/// ([`hermod_store::MessageState::known_modseq`]): one queued all the same was the mailbox's
/// from before the message was in it.
fn flag_condition(
    store: &Store,
    operation: &Operation,
    current: Option<&MessageTarget>,
    detection: ChangeDetection,
) -> StoreCondition {
    let (
        Operation::Flags {
            target: queued,
            unchanged_since,
            ..
        },
        Some(current),
    ) = (operation, current)
    else {
        return StoreCondition::None;
    };
    let moved = current.mailbox != queued.mailbox || current.uid != queued.uid;
    if detection == ChangeDetection::UidAndFlagDiff || moved {
        return StoreCondition::None;
    }
    let modseq = match store.message_state(queued.message) {
        Ok(state) => state
            .known_modseq
            .map(|known| unchanged_since.map_or(known, |queued| queued.max(known))),
        // The row is gone: only the queued one is left.
        Err(_) => *unchanged_since,
    };
    modseq.map_or(StoreCondition::None, StoreCondition::UnchangedSince)
}

/// Where the message is now; the queued target if the row is gone.
fn current_target(store: &Store, queued: &MessageTarget) -> MessageTarget {
    match store.message_state(queued.message) {
        Ok(state) => MessageTarget {
            message: queued.message,
            mailbox: state.location.mailbox,
            uid: state.location.uid,
            uid_validity: state.uid_validity,
        },
        Err(_) => queued.clone(),
    }
}

/// The head and the changes of its batch that one command can replay with it.
fn gather(
    store: &mut Store,
    head: QueuedOperation,
    detection: ChangeDetection,
) -> Result<Vec<Step>, Error> {
    let head_id = head.id;
    let head = match Step::read(store, head, detection) {
        Ok(step) => step,
        Err(error) => {
            // Unreadable: dropped, so it cannot block the queue.
            store.remove_operation(head_id)?;
            return Err(error);
        }
    };
    let key = head.key();
    if matches!(key, GroupKey::Single(_)) {
        return Ok(vec![head]);
    }
    let (batch, kind, id) = (head.queued.batch, head.queued.kind.clone(), head.queued.id);
    let mut steps = vec![head];
    for queued in store.batch_operations(batch, &kind, MAX_GROUP)? {
        if queued.id == id || queued.not_before > now_millis() {
            continue;
        }
        if let Ok(step) = Step::read(store, queued, detection)
            && step.key() == key
        {
            steps.push(step);
        }
    }
    Ok(steps)
}

async fn replay_steps<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    steps: &[Step],
) -> Result<(), Error> {
    let head = &steps[0];
    match (head.key(), &head.operation) {
        (_, Operation::SaveDraft { draft }) => {
            crate::drafts::replay_save(session, context, *draft).await
        }
        (
            _,
            Operation::DeleteCopy {
                mailbox,
                uid,
                uid_validity,
            },
        ) => {
            let copy = hermod_store::ServerCopy {
                mailbox: *mailbox,
                uid: *uid,
                uid_validity: *uid_validity,
            };
            delete_copy(session, context, copy).await
        }
        (_, Operation::CreateMailbox { mailbox }) => {
            crate::folders::replay_create(session, context, *mailbox).await
        }
        (_, Operation::RenameMailbox { from, to, .. }) => {
            crate::folders::replay_rename::<C>(session, from, to).await
        }
        (_, Operation::DeleteMailbox { mailbox, .. }) => {
            crate::folders::replay_delete(session, context, *mailbox).await
        }
        (_, Operation::Import(imported)) => {
            crate::import::replay_import(session, context, head.queued.id, imported).await
        }
        (GroupKey::Move { copied: true, .. }, _) => {
            finish_copied_move(session, context, steps).await
        }
        (key, _) => replay_messages(session, context, &key, steps).await,
    }
}

/// The server name of a mailbox (its stored name before the renames still queued); None if
/// it is no longer stored (deleted on the server).
pub(crate) async fn mailbox_name<C: Connector>(
    context: &ActorContext<C>,
    mailbox: MailboxId,
) -> Result<Option<String>, Error> {
    context
        .store
        .try_run(move |store| {
            let Some((account, name)) = store.mailbox(mailbox)? else {
                return Ok(None);
            };
            Ok(Some(crate::folders::server_name(store, &account, &name)?))
        })
        .await
}

/// Selects the steps' mailbox and keeps those whose message is still there; the others are
/// removed locally (the server wins over the local change).
async fn select_existing<'steps, C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    mailbox: MailboxId,
    steps: &'steps [Step],
) -> Result<Option<(MailboxStatus, Vec<&'steps Step>)>, Error> {
    let Some(name) = mailbox_name(context, mailbox).await? else {
        // The mailbox is gone, and with it its messages.
        return Ok(None);
    };
    let status = session.select(&name).await?;
    let renumbered = steps[0]
        .target
        .as_ref()
        .and_then(|target| target.uid_validity)
        .is_some_and(|known| status.uid_validity != Some(known));
    let present: HashSet<Uid> = if renumbered {
        HashSet::new()
    } else {
        current_flags(session, &uids_of(steps))
            .await?
            .into_keys()
            .collect()
    };
    let (live, gone): (Vec<&Step>, Vec<&Step>) = steps
        .iter()
        .partition(|step| step.uid().is_some_and(|uid| present.contains(&uid)));
    let gone: Vec<MessageId> = gone.iter().filter_map(|step| step.message()).collect();
    remove_messages(context, gone).await?;
    Ok((!live.is_empty()).then_some((status, live)))
}

/// Removes the messages here (the server wins over the local change).
async fn remove_messages<C: Connector>(
    context: &ActorContext<C>,
    messages: Vec<MessageId>,
) -> Result<(), Error> {
    context
        .store
        .run(move |store| {
            for message in messages {
                store.remove_message(message)?;
            }
            Ok(())
        })
        .await
}

fn uids_of<'a>(steps: impl IntoIterator<Item = &'a Step>) -> Vec<Uid> {
    steps.into_iter().filter_map(Step::uid).collect()
}

fn uid_set(uids: &[Uid]) -> Result<UidSet, Error> {
    Ok(UidSet::from_uids(uids).ok_or(hermod_imap::ImapError::ConnectionClosed)?)
}

/// The server's flags of the messages (those it still has).
async fn current_flags(
    session: &mut impl ImapSession,
    uids: &[Uid],
) -> Result<HashMap<Uid, hermod_imap::MessageFlags>, Error> {
    let Some(set) = UidSet::from_uids(uids) else {
        return Ok(HashMap::new());
    };
    let fetched = session.fetch_flags(&set, None).await?;
    let asked: HashSet<Uid> = uids.iter().copied().collect();
    Ok(fetched
        .messages
        .into_iter()
        .filter(|message| asked.contains(&message.uid))
        .map(|message| (message.uid, message))
        .collect())
}

async fn replay_messages<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    key: &GroupKey,
    steps: &[Step],
) -> Result<(), Error> {
    let (GroupKey::Flags { mailbox, .. }
    | GroupKey::Move { mailbox, .. }
    | GroupKey::Copy { mailbox, .. }
    | GroupKey::Delete { mailbox, .. }) = key
    else {
        return Ok(());
    };
    let Some((status, live)) = select_existing(session, context, *mailbox, steps).await? else {
        return Ok(());
    };
    match key {
        GroupKey::Flags {
            changes, condition, ..
        } => {
            let change = FlagChange {
                changes,
                condition: *condition,
            };
            replay_flags(session, context, &status, &live, change).await
        }
        GroupKey::Move { destination, .. } => {
            replay_move(session, context, &live, *destination).await
        }
        GroupKey::Copy { destination, .. } => {
            replay_copy(session, context, &live, *destination).await
        }
        _ => replay_delete(session, context, &live).await,
    }
}

/// A flag change shared by a group of messages.
struct FlagChange<'a> {
    changes: &'a BTreeMap<String, bool>,
    condition: StoreCondition,
}

async fn replay_flags<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    status: &MailboxStatus,
    live: &[&Step],
    change: FlagChange<'_>,
) -> Result<(), Error> {
    let messages: HashMap<Uid, MessageId> = live
        .iter()
        .filter_map(|step| Some((step.uid()?, step.message()?)))
        .collect();
    // A flag the server would not keep (not in PERMANENTFLAGS, e.g. `$Forwarded` without
    // `\\*`) is not sent; the local flags are refreshed from the server instead.
    let (kept, not_kept): (BTreeMap<String, bool>, BTreeMap<String, bool>) = change
        .changes
        .clone()
        .into_iter()
        .partition(|(flag, _)| status.keeps_flag(flag));
    let mut condition = change.condition.modseq();
    let mut conflicted: HashSet<Uid> = HashSet::new();
    let (set, cleared) = split_changes(&kept);
    for (action, flags) in [(FlagAction::Add, set), (FlagAction::Remove, cleared)] {
        let remaining: Vec<Uid> = messages
            .keys()
            .copied()
            .filter(|uid| !conflicted.contains(uid))
            .collect();
        if flags.is_empty() || remaining.is_empty() {
            continue;
        }
        let outcome = match session
            .store_flags(&uid_set(&remaining)?, action, &flags, condition)
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let error = Error::from(error);
                if !error.is_transient() {
                    // Refused (e.g. a read-only mailbox): the server's flags win at once, as
                    // a later flag sync with CONDSTORE would not see the unchanged messages.
                    refresh_flags(session, context, &messages).await?;
                }
                return Err(error);
            }
        };
        conflicted.extend(outcome.modified);
        // Our own STORE raised the modseqs: the next one is conditional on those.
        let newest = outcome
            .updated
            .iter()
            .filter_map(|message| message.modseq)
            .max();
        condition = condition.map(|modseq| newest.map_or(modseq, |newest| newest.max(modseq)));
        record_flags(context, &messages, outcome.updated).await?;
    }
    let refresh: HashMap<Uid, MessageId> = messages
        .into_iter()
        .filter(|(uid, _)| !not_kept.is_empty() || conflicted.contains(uid))
        .collect();
    refresh_flags(session, context, &refresh).await
}

/// The server changed the messages meanwhile or refused the change: its flags win.
async fn refresh_flags<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    messages: &HashMap<Uid, MessageId>,
) -> Result<(), Error> {
    let uids: Vec<Uid> = messages.keys().copied().collect();
    let current = current_flags(session, &uids).await?;
    record_flags(context, messages, current.into_values().collect()).await
}

/// Records flags the server reported (with their modseq) for the messages.
async fn record_flags<C: Connector>(
    context: &ActorContext<C>,
    messages: &HashMap<Uid, MessageId>,
    reported: Vec<hermod_imap::MessageFlags>,
) -> Result<(), Error> {
    let updates: Vec<(MessageId, Flags, Option<ModSeq>)> = reported
        .into_iter()
        .filter_map(|message| Some((*messages.get(&message.uid)?, message.flags, message.modseq)))
        .collect();
    if updates.is_empty() {
        return Ok(());
    }
    context
        .store
        .run(move |store| {
            for (message, flags, modseq) in updates {
                let Ok(state) = store.message_state(message) else {
                    continue;
                };
                let location = state.location;
                store.record_stored_flags(location.mailbox, location.uid, &flags, modseq)?;
            }
            Ok(())
        })
        .await
}

/// UID MOVE if the server has it, else COPY, `\Deleted` and (with UIDPLUS) UID EXPUNGE.
/// Without UIDPLUS nothing is expunged, since a plain EXPUNGE would also remove other
/// clients' deleted mail; the messages then stay `\Deleted` in the source and hidden here.
async fn replay_move<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    live: &[&Step],
    destination: MailboxId,
) -> Result<(), Error> {
    let destination_name = destination_name(context, destination).await?;
    if session.capabilities().supports_uidplus()
        && !note_uid_validity(session, context, live, destination, &destination_name).await?
    {
        // The source is gone or renumbered: as in `move_by_copy`.
        let messages = live.iter().filter_map(|step| step.message()).collect();
        return remove_messages(context, messages).await;
    }
    if !session.capabilities().supports_move() {
        return move_by_copy(session, context, live, destination, &destination_name).await;
    }
    let set = uid_set(&uids_of(live.iter().copied()))?;
    let mapping: HashMap<Uid, Uid> = session
        .move_messages(&set, &destination_name)
        .await?
        .into_iter()
        .collect();
    record_moves(context, live, &mapping, true).await
}

/// The moved messages are stored under the UIDs the server gives them in the destination, which
/// mean nothing without its UIDVALIDITY: if none is known (it was never synced), it is recorded
/// first, so that a change of the messages or the first sync notices if the destination was
/// renumbered since. Leaves the source selected; false if that is gone or renumbered.
async fn note_uid_validity<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    live: &[&Step],
    destination: MailboxId,
    destination_name: &str,
) -> Result<bool, Error> {
    let state = context
        .store
        .run(move |store| store.sync_state(destination))
        .await?;
    if state.uid_validity.is_some() {
        return Ok(true);
    }
    let noted = SyncState {
        uid_validity: session.examine(destination_name, None).await?.uid_validity,
        ..state
    };
    context
        .store
        .run(move |store| store.record_sync_state(destination, &noted))
        .await?;
    let Some(target) = live.first().and_then(|step| step.target.clone()) else {
        return Ok(false);
    };
    let Some(source) = mailbox_name(context, target.mailbox).await? else {
        return Ok(false);
    };
    select_source(session, &source, target.uid_validity).await
}

/// A move without MOVE: COPY once (see [`copy_once`]), then `\Deleted` and expunge. The
/// originals are deleted only once each copy is confirmed: copied now, or found in the
/// destination after a COPY whose answer was lost.
async fn move_by_copy<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    live: &[&Step],
    destination: MailboxId,
    destination_name: &str,
) -> Result<(), Error> {
    let Some(mapping) = copy_once(session, context, live, destination_name).await? else {
        // The source is gone or renumbered: its UIDs may name other messages now, so nothing
        // is deleted; its sync lists what it holds again.
        let messages = live.iter().filter_map(|step| step.message()).collect();
        return remove_messages(context, messages).await;
    };
    // Without UIDPLUS the originals stay `\\Deleted` in the source, hidden here, and the
    // copies are downloaded like those of a COPY without COPYUID: a found copy's UID is unused.
    let mapping = if session.capabilities().supports_uidplus() {
        mapping
    } else {
        HashMap::new()
    };
    record_copies(context, live, &mapping, destination).await?;
    let set = uid_set(&uids_of(live.iter().copied()))?;
    let expunged = mark_deleted(session, &set).await?;
    record_moves(context, live, &mapping, expunged).await
}

/// UID COPY of a rule's copies (see [`copy_once`]); the destination's next sync downloads
/// them.
async fn replay_copy<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    live: &[&Step],
    destination: MailboxId,
) -> Result<(), Error> {
    let destination_name = destination_name(context, destination).await?;
    copy_once(session, context, live, &destination_name).await?;
    Ok(())
}

/// The server name of a move's or copy's destination, which must still be stored.
async fn destination_name<C: Connector>(
    context: &ActorContext<C>,
    destination: MailboxId,
) -> Result<String, Error> {
    mailbox_name(context, destination)
        .await?
        .ok_or_else(|| Error::UnknownMailbox {
            account: context.account.id.to_string(),
            mailbox: format!("#{}", destination.0),
        })
}

/// Copies the messages of a copy or of a move without MOVE to the destination, never twice.
/// The changes are marked sent before the COPY, with the destination's UIDNEXT: if its answer
/// is lost (the connection broke after the server copied), the retry finds the copies in the
/// destination by Message-ID, size and INTERNALDATE from that UID on and does not copy them a
/// second time ([`found_copies`]). A message without a Message-ID cannot be found and is
/// copied again. So is a move's if the destination was renumbered (or gave no UIDNEXT): any
/// message with its Message-ID could be taken for the copy then, and the original deleted
/// without one.
///
/// Returns the copies' UIDs by source UID (those found, and those copied if the server has
/// UIDPLUS), with the source selected again; None if the source was removed or renumbered
/// meanwhile (nothing is copied then).
async fn copy_once<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    live: &[&Step],
    destination_name: &str,
) -> Result<Option<HashMap<Uid, Uid>>, Error> {
    let Some((pending, mut mapping, mark)) =
        not_yet_copied(session, context, live, destination_name).await?
    else {
        return Ok(None);
    };
    if !pending.is_empty() {
        mark_sent(context, &pending, mark).await?;
        let set = uid_set(&uids_of(pending.iter().copied()))?;
        mapping.extend(session.copy_messages(&set, destination_name).await?);
    }
    Ok(Some(mapping))
}

/// The copies still to make, the copies the destination already holds from a COPY sent
/// before (their UIDs by source UID), and the destination's state to mark the next COPY sent
/// with ([`found_copies`]). Leaves the source selected again (None if it was renumbered or
/// removed meanwhile).
async fn not_yet_copied<'steps, C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    live: &[&'steps Step],
    destination_name: &str,
) -> Result<Option<(Vec<&'steps Step>, HashMap<Uid, Uid>, SentCopy)>, Error> {
    let Some(target) = live.first().and_then(|step| step.target.clone()) else {
        return Ok(None);
    };
    let Some(source) = mailbox_name(context, target.mailbox).await? else {
        return Ok(None);
    };
    let Some(originals) = sent_originals(session, live, &source, target.uid_validity).await? else {
        return Ok(None);
    };
    let (copied, mark) = found_copies(session, context, live, destination_name, &originals).await?;
    if !select_source(session, &source, target.uid_validity).await? {
        return Ok(None);
    }
    let (found, pending): (Vec<&Step>, Vec<&Step>) = live.iter().partition(|step| {
        step.message()
            .is_some_and(|message| copied.contains_key(&message))
    });
    let found = found
        .into_iter()
        .filter_map(|step| Some((step.uid()?, *copied.get(&step.message()?)?)))
        .collect();
    Ok(Some((pending, found, mark)))
}

/// Selects the source; false if it was renumbered since `uid_validity`.
async fn select_source(
    session: &mut impl ImapSession,
    source: &str,
    uid_validity: Option<UidValidity>,
) -> Result<bool, Error> {
    let status = session.select(source).await?;
    Ok(uid_validity.is_none_or(|known| status.uid_validity == Some(known)))
}

/// The size and INTERNALDATE of the originals whose COPY was sent before, by source UID, which
/// their copies must have; None if the source was renumbered. Selects the source only if
/// there are such originals: a first COPY needs nothing of them.
async fn sent_originals(
    session: &mut impl ImapSession,
    live: &[&Step],
    source: &str,
    uid_validity: Option<UidValidity>,
) -> Result<Option<HashMap<Uid, MessageSize>>, Error> {
    let originals: Vec<Uid> = live
        .iter()
        .filter(|step| step.operation.sent_copy().is_some())
        .filter_map(|step| step.uid())
        .collect();
    let Some(set) = UidSet::from_uids(&originals) else {
        return Ok(Some(HashMap::new()));
    };
    if !select_source(session, source, uid_validity).await? {
        return Ok(None);
    }
    let sizes = session.fetch_sizes(&set).await?;
    Ok(Some(
        sizes.into_iter().map(|size| (size.uid, size)).collect(),
    ))
}

/// Selects the destination: the messages whose COPY was sent before and whose copy it holds
/// (with the copy's UID), and its state to mark the next COPY sent with. A copy has the
/// original's Message-ID, size and INTERNALDATE (COPY keeps it) and came from the UIDNEXT of
/// the COPY on; any other message that shares the Message-ID (delivered meanwhile) is not
/// taken for it, nor is any if several could be it: the COPY is sent again then.
async fn found_copies<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    live: &[&Step],
    destination_name: &str,
    originals: &HashMap<Uid, MessageSize>,
) -> Result<(HashMap<MessageId, Uid>, SentCopy), Error> {
    let sent: Vec<(MessageId, SentCopy, bool, MessageSize)> = live
        .iter()
        .filter_map(|step| {
            let is_move = matches!(step.operation, Operation::Move { .. });
            let original = *originals.get(&step.uid()?)?;
            Some((
                step.message()?,
                step.operation.sent_copy()?,
                is_move,
                original,
            ))
        })
        .collect();
    let message_ids: Vec<(MessageId, SentCopy, bool, MessageSize, String)> = context
        .store
        .run(move |store| {
            Ok(sent
                .into_iter()
                .filter_map(|(message, sent, is_move, original)| {
                    let summary = store.message_summary(message).ok()?;
                    Some((
                        message,
                        sent,
                        is_move,
                        original,
                        summary.envelope.message_id?,
                    ))
                })
                .collect())
        })
        .await?;
    let status = session.select(destination_name).await?;
    let mut copied = HashMap::new();
    for (message, sent, is_move, original, message_id) in message_ids {
        let from = match (sent.uid_validity, sent.uid_next) {
            (Some(known), Some(uid_next)) if status.uid_validity == Some(known) => uid_next,
            // Renumbered (or no UIDs to go by): a move copies again rather than delete its
            // original for a message that only shares the Message-ID.
            _ if is_move => continue,
            // A rule's copy: any message with the Message-ID may be the copy.
            _ => Uid(0),
        };
        // Each copy counts once: two messages with one Message-ID have two copies.
        let candidates: Vec<Uid> = found_message_id(session, &message_id)
            .await?
            .into_iter()
            .filter(|uid| *uid >= from && !copied.values().any(|taken| taken == uid))
            .collect();
        let same = the_same_message(session, &candidates, original.size, original.internal_date);
        if let Some(copy) = same.await? {
            copied.insert(message, copy);
        }
    }
    let mark = SentCopy {
        uid_validity: status.uid_validity,
        uid_next: status.uid_next,
    };
    Ok((copied, mark))
}

/// The one message of `candidates` in the selected mailbox with this size (`RFC822.SIZE`) and
/// INTERNALDATE: None if none or several have them, or if the INTERNALDATE is unknown on
/// either side. How a retry tells an earlier COPY's or APPEND's message from another one with
/// the same Message-ID; unsure, it sends the command again (a duplicate at worst, never a
/// message taken for one it is not).
pub(crate) async fn the_same_message(
    session: &mut impl ImapSession,
    candidates: &[Uid],
    size: u32,
    internal_date: Option<i64>,
) -> Result<Option<Uid>, Error> {
    let (Some(set), Some(internal_date)) = (UidSet::from_uids(candidates), internal_date) else {
        return Ok(None);
    };
    let mut same = session
        .fetch_sizes(&set)
        .await?
        .into_iter()
        .filter(|found| found.size == size && found.internal_date == Some(internal_date))
        .map(|found| found.uid);
    Ok(match (same.next(), same.next()) {
        (Some(uid), None) => Some(uid),
        _ => None,
    })
}

/// Whether the selected mailbox holds a message with `message_id` (without angle brackets).
pub(crate) async fn holds_message_id(
    session: &mut impl ImapSession,
    message_id: &str,
) -> Result<bool, Error> {
    Ok(!found_message_id(session, message_id).await?.is_empty())
}

/// The UIDs of the selected mailbox's messages with `message_id` (without angle brackets).
pub(crate) async fn found_message_id(
    session: &mut impl ImapSession,
    message_id: &str,
) -> Result<Vec<Uid>, Error> {
    match session.search_message_id(&format!("<{message_id}>")).await {
        Ok(found) => Ok(found),
        // Not searchable (not plain ASCII, as the ones this engine makes are): nothing to find.
        Err(hermod_imap::ImapError::InvalidSearchText(_)) => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// Records that the changes' COPY is sent, before it is: see [`copy_once`].
async fn mark_sent<C: Connector>(
    context: &ActorContext<C>,
    steps: &[&Step],
    sent: SentCopy,
) -> Result<(), Error> {
    let marked: Vec<(i64, Operation)> = steps
        .iter()
        .filter_map(|step| Some((step.queued.id, step.operation.marked_sent(sent)?)))
        .collect();
    context
        .store
        .try_run(move |store| {
            store.atomically(|store| {
                for (id, operation) in &marked {
                    operation.replace(store, *id)?;
                }
                Ok::<_, Error>(())
            })
        })
        .await
}

/// Turns the moves into copied moves before the originals are deleted, so a retry (e.g. after
/// the connection broke) does not copy them a second time.
async fn record_copies<C: Connector>(
    context: &ActorContext<C>,
    live: &[&Step],
    mapping: &HashMap<Uid, Uid>,
    destination: MailboxId,
) -> Result<(), Error> {
    let copied: Vec<(i64, Operation)> = live
        .iter()
        .filter_map(|step| {
            let target = step.target.clone()?;
            let new_uid = mapping.get(&target.uid).copied();
            let operation = Operation::CopiedMove {
                target,
                destination,
                new_uid,
            };
            Some((step.queued.id, operation))
        })
        .collect();
    context
        .store
        .try_run(move |store| {
            store.atomically(|store| {
                for (id, operation) in &copied {
                    operation.replace(store, *id)?;
                }
                Ok::<_, Error>(())
            })
        })
        .await
}

/// The second half of moves by COPY: deletes the originals in the source (if still there).
/// If the source's UIDs were renumbered meanwhile, a UID may now be another message: the
/// originals are left alone (the source's sync lists them again).
async fn finish_copied_move<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    steps: &[Step],
) -> Result<(), Error> {
    let live: Vec<&Step> = steps.iter().collect();
    let mapping: HashMap<Uid, Uid> = steps
        .iter()
        .filter_map(|step| match &step.operation {
            Operation::CopiedMove {
                target,
                new_uid: Some(new_uid),
                ..
            } => Some((target.uid, *new_uid)),
            _ => None,
        })
        .collect();
    let Some(target) = steps[0].target.clone() else {
        return Ok(());
    };
    let Some(name) = mailbox_name(context, target.mailbox).await? else {
        return record_moves(context, &live, &mapping, true).await;
    };
    let status = session.select(&name).await?;
    let renumbered = target
        .uid_validity
        .is_some_and(|known| status.uid_validity != Some(known));
    let present: Vec<Uid> = if renumbered {
        Vec::new()
    } else {
        current_flags(session, &uids_of(steps))
            .await?
            .into_keys()
            .collect()
    };
    let expunged = match UidSet::from_uids(&present) {
        Some(set) => mark_deleted(session, &set).await?,
        None => true,
    };
    record_moves(context, &live, &mapping, expunged).await
}

/// Updates the store after the server moved the messages (`expunged`: gone from the source;
/// `mapping`: their new UIDs). Without a new UID, the changes of a message queued after its
/// move cannot reach it: they are reported failed rather than sent to where it was.
async fn record_moves<C: Connector>(
    context: &ActorContext<C>,
    live: &[&Step],
    mapping: &HashMap<Uid, Uid>,
    expunged: bool,
) -> Result<(), Error> {
    let moves: Vec<(i64, MessageId, MailboxId, Option<Uid>)> = live
        .iter()
        .filter_map(|step| {
            let (Operation::Move { destination, .. } | Operation::CopiedMove { destination, .. }) =
                &step.operation
            else {
                return None;
            };
            let target = step.target.as_ref()?;
            let new_uid = mapping.get(&target.uid).copied();
            Some((step.queued.id, target.message, *destination, new_uid))
        })
        .collect();
    let unreachable = context
        .store
        .try_run(move |store| {
            let mut unreachable = Vec::new();
            for (id, message, destination, new_uid) in moves {
                if let Some(uid) = new_uid {
                    store.relocate_message(message, destination, uid)?;
                    continue;
                }
                if expunged {
                    // The target's sync downloads it.
                    store.remove_message(message)?;
                } else {
                    // Still in the source as `\\Deleted`: hidden there; the target's sync
                    // downloads the copy.
                    store.set_pending_mailbox(message, None)?;
                    store.set_hidden(message, true)?;
                }
                let dropped = store.remove_operations_after(&message_key(message), id)?;
                let name = store.mailbox(destination)?.map(|(_, name)| name);
                unreachable.extend(std::iter::repeat_n(name.unwrap_or_default(), dropped));
            }
            Ok::<_, Error>(unreachable)
        })
        .await?;
    for destination in unreachable {
        report(context, &Error::MovedOutOfReach(destination));
    }
    Ok(())
}

/// Deleting without Trash: `\Deleted`, then UID EXPUNGE with UIDPLUS (see [`replay_move`]).
async fn replay_delete<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    live: &[&Step],
) -> Result<(), Error> {
    let set = uid_set(&uids_of(live.iter().copied()))?;
    if mark_deleted(session, &set).await? {
        let messages = live.iter().filter_map(|step| step.message()).collect();
        remove_messages(context, messages).await?;
    }
    Ok(())
}

/// Sets `\Deleted` and expunges the messages if the server has UIDPLUS; true if expunged.
pub(crate) async fn mark_deleted(
    session: &mut impl ImapSession,
    uids: &UidSet,
) -> Result<bool, Error> {
    let deleted = ["\\Deleted".to_owned()];
    session
        .store_flags(uids, FlagAction::Add, &deleted, None)
        .await?;
    if !session.capabilities().supports_uidplus() {
        return Ok(false);
    }
    session.expunge_messages(uids).await?;
    Ok(true)
}

/// Deletes a server copy no longer wanted (an old draft), unless its mailbox was renumbered
/// (then the UID may name another message).
pub(crate) async fn delete_copy<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    copy: hermod_store::ServerCopy,
) -> Result<(), Error> {
    let Some(name) = mailbox_name(context, copy.mailbox).await? else {
        return Ok(());
    };
    let status = session.select(&name).await?;
    if copy.uid_validity.is_none() || status.uid_validity != copy.uid_validity {
        return Ok(());
    }
    if current_flags(session, &[copy.uid]).await?.is_empty() {
        return Ok(());
    }
    if mark_deleted(session, &uid_set(&[copy.uid])?).await? {
        let account = context.account.id.clone();
        context
            .store
            .try_run(move |store| {
                if let Some(message) = store.message_id_of(copy.mailbox, copy.uid)? {
                    let purge = crate::drafts::leaves_plaintext(store, &account, message)?;
                    store.remove_message(message)?;
                    // An old state of a draft (plaintext of one now sealed, say) leaves no
                    // trace: its blob goes, its words leave the search index, and the WAL that
                    // still holds them is emptied.
                    store.gc_blobs()?;
                    if purge {
                        store.purge_search_index()?;
                    }
                    store.scrub_wal()?;
                }
                Ok::<_, Error>(())
            })
            .await?;
    }
    Ok(())
}

/// Removes the replayed changes, unless a local change merged into one meanwhile: then it is
/// replayed again (its payload no longer matches), now from the modseq just recorded. A saved
/// draft removes its own change (see `drafts.rs`).
async fn finish<C: Connector>(context: &ActorContext<C>, steps: Vec<Step>) -> Result<(), Error> {
    context
        .store
        .run(move |store| {
            for step in steps {
                match step.operation {
                    Operation::Flags { .. } => {
                        store
                            .remove_operation_if_unchanged(step.queued.id, &step.queued.payload)?;
                    }
                    Operation::SaveDraft { .. } => {}
                    Operation::Import(imported) => {
                        store.remove_operation(step.queued.id)?;
                        store.release_blob(&imported.blob)?;
                    }
                    _ => store.remove_operation(step.queued.id)?,
                }
            }
            Ok(())
        })
        .await
}

/// Drops changes the server refused; a moved or deleted message shows again where it is (or
/// where a later move still queued puts it).
async fn give_up<C: Connector>(context: &ActorContext<C>, steps: Vec<Step>) -> Result<(), Error> {
    context
        .store
        .run(move |store| {
            for step in steps {
                revert_locally(store, step.queued.id, &step.operation);
                store.remove_operation(step.queued.id)?;
            }
            Ok(())
        })
        .await
}
