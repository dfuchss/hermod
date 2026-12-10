//! The sync of mailboxes over one IMAP session into the store.
//!
//! Change detection best-first: QRESYNC (EXAMINE reports changes and vanished UIDs), else
//! CONDSTORE (flags changed since the known modseq), else the full UID and flag list. The
//! incremental answers are checked against the server's message count; on a mismatch (e.g.
//! expunges under CONDSTORE) the full list decides. The server always wins over the store.

use crate::changes::MailboxChanges;
use crate::error::Error;
use crate::news;
use crate::store_handle::StoreHandle;
use hermod_core::{AccountId, Flags, MailboxId, MessageId, Uid};
use hermod_imap::{
    ChangeDetection, ImapSession, KnownMailboxState, MailboxInfo, MailboxStatus, RawMessage,
    SpecialUse, UidSet,
};
use hermod_protocol::{NewMailItem, SyncCounts};
use hermod_store::{Envelope, MessageLocation, NewMessage, SyncState};
use std::collections::{BTreeMap, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

/// Messages per `UID FETCH` of full bodies.
const DOWNLOAD_BATCH_SIZE: usize = 50;

/// The selectable mailboxes of the account.
pub(crate) async fn selectable_mailboxes(
    session: &mut impl ImapSession,
) -> Result<Vec<MailboxInfo>, Error> {
    let mut mailboxes = session.list_mailboxes().await?;
    mailboxes.retain(|mailbox| mailbox.selectable);
    Ok(mailboxes)
}

/// Stores the account's mailboxes if it has none yet (a new account, or one pointed at another
/// server): the replay before its first sync needs them, e.g. to find Drafts and Sent.
pub(crate) async fn learn_mailboxes(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    account: &AccountId,
) -> Result<(), Error> {
    let stored = account.clone();
    let known = store
        .run(move |store| {
            store
                .mailboxes(&stored)
                .map(|mailboxes| !mailboxes.is_empty())
        })
        .await?;
    if !known {
        for mailbox in selectable_mailboxes(session).await? {
            open_mailbox(store, account, &mailbox).await?;
        }
    }
    Ok(())
}

/// Removes the stored mailboxes the server no longer lists; returns how many.
pub(crate) async fn remove_deleted_mailboxes(
    store: &StoreHandle,
    account: &AccountId,
    listed: &[MailboxInfo],
) -> Result<usize, Error> {
    // Queued folder changes are not on the server yet: its list would undo them.
    if crate::folders::folder_changes_pending(store, account).await? {
        return Ok(0);
    }
    let account = account.clone();
    let listed_names: Vec<String> = listed.iter().map(|mailbox| mailbox.name.clone()).collect();
    store
        .run(move |store| store.remove_mailboxes_except(&account, &listed_names))
        .await
}

/// Deletes the blobs no stored message references any more. The store's mutex keeps this from
/// running between a blob write and its row insert.
pub(crate) async fn collect_unreferenced_blobs(store: &StoreHandle) -> Result<(), Error> {
    store.run(|store| store.gc_blobs()).await?;
    Ok(())
}

/// What a mailbox sync changed, and which of the new mail is news.
pub(crate) struct Synced {
    pub counts: SyncCounts,
    /// New unread mail worth a notification (see [`news::announces`]).
    pub news: Vec<NewMailItem>,
}

/// Brings the stored copy of one mailbox up to the server's state.
pub(crate) async fn sync_mailbox(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    account: &AccountId,
    mailbox: &MailboxInfo,
) -> Result<Synced, Error> {
    let (mailbox_id, mut state) = open_mailbox(store, account, mailbox).await?;
    let known_state = known_state(session.change_detection(), &state);
    let status = session.examine(&mailbox.name, known_state).await?;
    let uid_validity = status
        .uid_validity
        .ok_or_else(|| Error::MissingUidValidity(mailbox.name.clone()))?;
    let reset = state
        .uid_validity
        .is_some_and(|stored| stored != uid_validity);
    if reset {
        store
            .run(move |store| store.reset_mailbox(mailbox_id, uid_validity))
            .await?;
        state = SyncState::default();
    }
    let local = store
        .run(move |store| store.message_flags(mailbox_id))
        .await?;
    let changes = detect_changes(session, &status, &state, &local).await?;
    let first_sync = state.uid_validity.is_none();
    let target = Target {
        id: mailbox_id,
        // Mail the server filed as spam does not change anyone's Autocrypt state.
        autocrypt: mailbox.special_use != Some(SpecialUse::Junk),
    };
    let mut news = apply_changes(session, store, target, &changes, state.last_synced_at).await?;
    if !news::announces(&mailbox.name, first_sync, reset) {
        news.clear();
    }
    let synced_state = SyncState {
        uid_validity: Some(uid_validity),
        highest_modseq: status.highest_modseq,
        uid_next: status.uid_next,
        last_synced_at: Some(unix_now()),
    };
    store
        .run(move |store| store.record_sync_state(mailbox_id, &synced_state))
        .await?;
    Ok(Synced {
        counts: changes.counts(reset),
        news,
    })
}

/// Downloads one stored message again (its blob is missing or damaged) and stores it.
pub(crate) async fn refetch_message(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    message: MessageId,
    location: MessageLocation,
) -> Result<Vec<u8>, Error> {
    let mailbox_id = location.mailbox;
    let stored_state = store.run(move |store| store.sync_state(mailbox_id)).await?;
    let status = session.examine(&location.mailbox_name, None).await?;
    if status.uid_validity != stored_state.uid_validity {
        return Err(Error::MailboxRenumbered(location.mailbox_name));
    }
    let uid = location.uid;
    let uids = UidSet::from_uids(&[uid]).ok_or(Error::MessageGone(message))?;
    let fetched = session.fetch_raw(&uids).await?;
    let Some(raw) = fetched.into_iter().find(|raw| raw.uid == uid) else {
        store
            .run(move |store| store.remove_messages(mailbox_id, &[uid]))
            .await?;
        return Err(Error::MessageGone(message));
    };
    let bytes = raw.bytes;
    store
        .run(move |store| {
            store.restore_blob(message, &bytes)?;
            Ok(bytes)
        })
        .await
}

async fn open_mailbox(
    store: &StoreHandle,
    account: &AccountId,
    mailbox: &MailboxInfo,
) -> Result<(MailboxId, SyncState), Error> {
    let account = account.clone();
    let name = mailbox.name.clone();
    let delimiter = mailbox
        .delimiter
        .as_deref()
        .and_then(|text| text.chars().next());
    let special_use = mailbox.special_use.map(special_use_attribute);
    store
        .run(move |store| {
            // A rename still queued: the server's old name syncs into the renamed row.
            let name = crate::folders::local_name(store, &account, &name)?;
            let mailbox_id = store.upsert_mailbox(&account, &name, delimiter)?;
            store.set_special_use(mailbox_id, special_use)?;
            Ok((mailbox_id, store.sync_state(mailbox_id)?))
        })
        .await
}

/// The LIST attribute of a special use, as the store keeps it.
fn special_use_attribute(special_use: SpecialUse) -> &'static str {
    match special_use {
        SpecialUse::All => "\\All",
        SpecialUse::Archive => "\\Archive",
        SpecialUse::Drafts => "\\Drafts",
        SpecialUse::Flagged => "\\Flagged",
        SpecialUse::Junk => "\\Junk",
        SpecialUse::Sent => "\\Sent",
        SpecialUse::Trash => "\\Trash",
    }
}

/// The state to resume from with QRESYNC; None for other change detections.
fn known_state(detection: ChangeDetection, state: &SyncState) -> Option<KnownMailboxState> {
    match (detection, state.uid_validity, state.highest_modseq) {
        (ChangeDetection::QuickResync, Some(uid_validity), Some(highest_modseq)) => {
            Some(KnownMailboxState {
                uid_validity,
                highest_modseq,
            })
        }
        _ => None,
    }
}

async fn detect_changes(
    session: &mut impl ImapSession,
    status: &MailboxStatus,
    state: &SyncState,
    local: &HashMap<Uid, Flags>,
) -> Result<MailboxChanges, Error> {
    let server_count = status.message_count as usize;
    // A mailbox without modseqs (NOMODSEQ) can only be compared in full.
    let known_modseq = state
        .highest_modseq
        .filter(|_| status.highest_modseq.is_some());
    let incremental = match (session.change_detection(), known_modseq) {
        (ChangeDetection::QuickResync, Some(_)) => Some(MailboxChanges::from_delta(
            status.changed.clone(),
            &status.vanished,
            local,
        )),
        (ChangeDetection::ConditionalStore, Some(known))
            if status.highest_modseq == Some(known) =>
        {
            Some(MailboxChanges::default())
        }
        (ChangeDetection::ConditionalStore, Some(known)) => {
            let changed = session.fetch_flags(&UidSet::all(), Some(known)).await?;
            Some(MailboxChanges::from_delta(
                changed.messages,
                &changed.vanished,
                local,
            ))
        }
        _ => None,
    };
    if let Some(changes) = incremental
        && changes.resulting_count(local.len()) == server_count
    {
        return Ok(changes);
    }
    let server = if server_count == 0 {
        Vec::new()
    } else {
        session.fetch_flags(&UidSet::all(), None).await?.messages
    };
    Ok(MailboxChanges::from_full_list(server, local))
}

/// The mailbox new messages are stored in.
#[derive(Debug, Clone, Copy)]
struct Target {
    id: MailboxId,
    /// Its messages count as Autocrypt sightings (not in Junk).
    autocrypt: bool,
}

async fn apply_changes(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    target: Target,
    changes: &MailboxChanges,
    previous_sync: Option<i64>,
) -> Result<Vec<NewMailItem>, Error> {
    let mailbox_id = target.id;
    let removed = changes.removed.clone();
    let flag_updates = changes.flag_updates.clone();
    store
        .run(move |store| {
            store.remove_messages(mailbox_id, &removed)?;
            for (uid, flags) in &flag_updates {
                store.update_flags(mailbox_id, *uid, flags)?;
            }
            Ok(())
        })
        .await?;
    download_new(session, store, target, &changes.new, previous_sync).await
}

/// Fetches the new messages in batches, indexes and stores each batch; returns the unread ones
/// that arrived since the previous sync (see [`news::arrived_since`]).
async fn download_new(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    target: Target,
    new: &BTreeMap<Uid, Flags>,
    previous_sync: Option<i64>,
) -> Result<Vec<NewMailItem>, Error> {
    let Target {
        id: mailbox_id,
        autocrypt,
    } = target;
    let mut unread = Vec::new();
    let uids: Vec<Uid> = new.keys().copied().collect();
    for batch in UidSet::batches(&uids, DOWNLOAD_BATCH_SIZE) {
        let fetched = session.fetch_raw(&batch).await?;
        let prepared: Vec<PreparedMessage> = fetched
            .into_iter()
            .map(|raw| PreparedMessage::new(raw, new))
            .collect();
        let stored = store
            .run(move |store| {
                let messages: Vec<NewMessage<'_>> = prepared
                    .iter()
                    .map(PreparedMessage::as_new_message)
                    .collect();
                let ids = store.insert_messages(mailbox_id, &messages)?;
                if autocrypt {
                    for message in &prepared {
                        message.record_sighting(store)?;
                    }
                }
                Ok(ids
                    .into_iter()
                    .zip(&prepared)
                    .filter(|(_, message)| {
                        news::arrived_since(message.raw.internal_date, previous_sync)
                    })
                    .filter_map(|(id, message)| news::item(id, &message.flags, &message.envelope))
                    .collect::<Vec<_>>())
            })
            .await?;
        unread.extend(stored);
    }
    Ok(unread)
}

/// A fetched message with its parsed index fields, ready for the store.
struct PreparedMessage {
    raw: RawMessage,
    flags: Flags,
    envelope: Envelope,
    body_text: String,
    has_attachments: bool,
    /// The sender's Autocrypt state the message shows, if it counts for Autocrypt.
    sighting: Option<hermod_mime::AutocryptSighting>,
}

impl PreparedMessage {
    fn new(raw: RawMessage, flags_by_uid: &BTreeMap<Uid, Flags>) -> Self {
        let fields = hermod_mime::index_fields(&raw.bytes);
        let envelope = fields.envelope;
        Self {
            flags: flags_by_uid.get(&raw.uid).cloned().unwrap_or_default(),
            envelope: Envelope {
                subject: envelope.subject,
                from: envelope.from,
                to: envelope.to,
                cc: envelope.cc,
                date: envelope.date,
                message_id: envelope.message_id,
                in_reply_to: envelope.in_reply_to,
                references: envelope.references,
            },
            body_text: fields.body_text,
            has_attachments: fields.has_attachments,
            sighting: hermod_mime::autocrypt_sighting(&raw.bytes),
            raw,
        }
    }

    fn record_sighting(&self, store: &hermod_store::Store) -> Result<(), hermod_store::Error> {
        match &self.sighting {
            Some(sighting) => crate::autocrypt::record_sighting(
                store,
                sighting,
                self.raw.internal_date.unwrap_or_else(unix_now),
            ),
            None => Ok(()),
        }
    }

    fn as_new_message(&self) -> NewMessage<'_> {
        NewMessage {
            uid: self.raw.uid,
            flags: self.flags.clone(),
            internal_date: self
                .raw
                .internal_date
                .or(self.envelope.date)
                .unwrap_or_default(),
            envelope: self.envelope.clone(),
            raw: &self.raw.bytes,
            body_text: &self.body_text,
            has_attachments: self.has_attachments,
        }
    }
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}
