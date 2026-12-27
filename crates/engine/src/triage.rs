//! Triage: archiving and marking mail as junk by the account's special-use mailboxes, and
//! undoing a batch of changes while the undo window holds it. Local mail of POP3 accounts is
//! changed at once; its moves are remembered for the same window, so they can be undone too.

use crate::connector::Connector;
use crate::engine::{ActionId, Engine};
use crate::error::Error;
use crate::operations::{self, MailboxRole, Queueing, now_millis};
use hermod_core::{MailboxId, MessageId};
use hermod_store::{Batch, Store};
use std::collections::HashMap;
use std::sync::PoisonError;

/// Moves of local mail by action: when the window closes and where each message was.
#[derive(Debug, Default)]
pub(crate) struct LocalMoves {
    actions: HashMap<ActionId, (i64, Vec<(MessageId, MailboxId)>)>,
}

impl LocalMoves {
    /// Remembers the moves of `action` until `due` (Unix milliseconds); forgets the expired.
    fn remember(&mut self, action: ActionId, due: i64, moves: Vec<(MessageId, MailboxId)>) {
        let now = now_millis();
        self.actions.retain(|_, (until, _)| *until > now);
        self.actions.insert(action, (due, moves));
    }

    /// The moves of `action` to take back, if its window is still open at `now`.
    fn take(&mut self, action: ActionId, now: i64) -> Option<Vec<(MessageId, MailboxId)>> {
        self.actions
            .remove(&action)
            .filter(|(until, _)| *until > now)
            .map(|(_, moves)| moves)
    }
}

/// What deleting messages would do ([`Engine::delete_plan`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeletePlan {
    /// Messages deleted for good: in Trash already, or their account has none.
    pub for_good: usize,
    /// Of those, the ones no undo can bring back: local mail of POP3 accounts (purged at
    /// once), or any with the undo window off.
    pub irreversible: usize,
}

/// The account's mailbox for `role`, for the account `message` is in.
fn role_mailbox(store: &Store, message: MessageId, role: MailboxRole) -> Result<MailboxId, Error> {
    let account = store.message_location(message)?.account;
    MailboxRole::find(role, store, &account)?
        .map(|mailbox| mailbox.id)
        .ok_or_else(|| Error::NoRoleMailbox {
            account: account.to_string(),
            role: role.label(),
        })
}

impl<C: Connector> Engine<C> {
    /// Moves the messages to the Archive mailbox of their account (`\Archive`, else one named
    /// Archive) as one action, held for the undo window.
    pub async fn archive_messages(&self, messages: &[MessageId]) -> Result<ActionId, Error> {
        self.move_to_role(messages, MailboxRole::Archive).await
    }

    /// Moves the messages to the Junk mailbox of their account (`\Junk`, else one named Junk or
    /// Spam) as one action, held for the undo window.
    pub async fn junk_messages(&self, messages: &[MessageId]) -> Result<ActionId, Error> {
        self.move_to_role(messages, MailboxRole::Junk).await
    }

    async fn move_to_role(
        &self,
        messages: &[MessageId],
        role: MailboxRole,
    ) -> Result<ActionId, Error> {
        let hold = self.hold_until();
        self.mutate(
            messages,
            move |store, message| role_mailbox(store, message, role).map(drop),
            move |store, message| {
                let destination = role_mailbox(store, message, role)?;
                crate::pop::move_message(store, message, destination)
            },
            move |store, message, batch| {
                let destination = role_mailbox(store, message, role)?;
                let queueing = Queueing {
                    batch,
                    not_before: hold,
                };
                operations::move_message(store, message, destination, queueing)
            },
        )
        .await
    }

    /// What [`Self::delete_messages`] would do with `messages`, so the user is asked before
    /// mail is deleted for good without a way back, wherever it is listed (a search mixes
    /// mailboxes and accounts).
    pub async fn delete_plan(&self, messages: &[MessageId]) -> Result<DeletePlan, Error> {
        let local_accounts = self.local_accounts();
        let no_undo = self.settings.undo_window.is_zero();
        let messages = messages.to_vec();
        self.store
            .try_run(move |store| {
                let mut plan = DeletePlan::default();
                for message in messages {
                    let state = store.message_state(message)?;
                    let account = state.location.account;
                    let listed_in = state.pending_mailbox.unwrap_or(state.location.mailbox);
                    let trash = MailboxRole::Trash.find(store, &account)?;
                    if trash.is_none_or(|trash| trash.id == listed_in) {
                        plan.for_good += 1;
                        if no_undo || local_accounts.contains(&account) {
                            plan.irreversible += 1;
                        }
                    }
                }
                Ok::<_, Error>(plan)
            })
            .await
    }

    /// Remembers where local mail was before `action` moved it, for the undo window.
    pub(crate) fn remember_local_moves(
        &self,
        action: ActionId,
        moves: Vec<(MessageId, MailboxId)>,
    ) {
        let due = self.hold_until();
        if moves.is_empty() || due == 0 {
            return;
        }
        self.local_moves
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remember(action, due, moves);
    }

    /// Takes back a move or delete while the undo window holds it: nothing reaches the
    /// server, and the messages show where they were (or where another
    /// move still queued puts them). Local mail of POP3 accounts moves back.
    /// Too late once any of it is due; mail deleted for good from a local Trash stays deleted.
    pub async fn undo(&self, action: ActionId) -> Result<(), Error> {
        let now = now_millis();
        let local = self
            .local_moves
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(action, now);
        let undone = self
            .store
            .try_run(move |store| {
                let mut undone = false;
                if let Some(taken) = store.take_held_operations(Batch(action.0), now)? {
                    for queued in taken {
                        if let Ok(operation) = operations::Operation::parse(&queued) {
                            operations::revert_locally(store, queued.id, &operation);
                        }
                    }
                    undone = true;
                }
                for (message, mailbox) in local.into_iter().flatten() {
                    // The message may be gone or moved on meanwhile; the others still go back.
                    undone |= crate::pop::move_message(store, message, mailbox).is_ok();
                }
                Ok::<_, Error>(undone)
            })
            .await?;
        if undone {
            self.rules.undone(action.0);
            Ok(())
        } else {
            Err(Error::TooLateToUndo)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_moves_are_taken_once_and_only_in_their_window() {
        let mut moves = LocalMoves::default();
        let far = now_millis() + 60_000;
        moves.remember(ActionId(1), far, vec![(MessageId(7), MailboxId(1))]);
        moves.remember(ActionId(2), far, vec![(MessageId(8), MailboxId(1))]);
        assert_eq!(
            moves.take(ActionId(1), now_millis()),
            Some(vec![(MessageId(7), MailboxId(1))])
        );
        assert_eq!(moves.take(ActionId(1), now_millis()), None);
        assert_eq!(moves.take(ActionId(2), far), None, "the window closed");
    }
}
