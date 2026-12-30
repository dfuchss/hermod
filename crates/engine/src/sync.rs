//! The sync of mailboxes over one IMAP session into the store.
//!
//! Change detection best-first: QRESYNC (EXAMINE reports changes and vanished UIDs), else
//! CONDSTORE (flags changed since the known modseq), else the full UID and flag list. The
//! incremental answers are checked against the server's message count; on a mismatch (e.g.
//! expunges under CONDSTORE) the full list decides. The server always wins over the store.
//!
//! The account's download options ([`DownloadPolicy`]) decide which new messages come whole
//! and which by their header only ([`crate::bodies`]); once they allow more, the sync also
//! downloads the bodies of stored headers-only mail, newest first, in the same batches.

use crate::changes::MailboxChanges;
use crate::error::Error;
use crate::news;
use crate::store_handle::StoreHandle;
use hermod_core::{AccountId, Flags, MailboxId, MessageId, ModSeq, Uid, UidValidity};
use hermod_imap::{
    ChangeDetection, ImapSession, KnownMailboxState, MailboxInfo, MailboxStatus, MessageSize,
    RawMessage, SpecialUse, UidSet,
};
use hermod_protocol::{DownloadPolicy, NewMailItem, SyncCounts, unix_now};
use hermod_store::{Envelope, MessageLocation, MissingBody, NewMessage, SyncState};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// The most message bytes (by `RFC822.SIZE`) per `UID FETCH` of full bodies: one batch is one
/// step of the sync, so commands of the user wait at most for one batch. A larger message
/// goes alone.
pub(crate) const BATCH_BYTES: u64 = 8 * 1024 * 1024;
/// The most message bytes one `UID FETCH` keeps however many the server sends (it may send
/// more than its `RFC822.SIZE` said): what does not fit is fetched again, one by one.
const FETCH_BYTES: usize = 8 * 1024 * 1024;
/// The most messages per batch, however small they are.
pub(crate) const BATCH_MESSAGES: usize = 200;
/// The size assumed for a message the server reported none for.
const UNKNOWN_SIZE: u64 = 64 * 1024;
/// The most stored bodies one mailbox sync downloads for mail stored by its header only (once
/// the options allow more); the next syncs go on.
const BODIES_PER_SYNC: usize = 1_000;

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

/// Stores the mailboxes the download options leave out (with their special use), so they show
/// in the folder list; their messages and sync state stay as they are.
pub(crate) async fn note_mailboxes(
    store: &StoreHandle,
    account: &AccountId,
    mailboxes: &[MailboxInfo],
) -> Result<(), Error> {
    for mailbox in mailboxes {
        open_mailbox(store, account, mailbox).await?;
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
///
/// What is new is decided by the store, not by what one sync downloaded: every message stored
/// from the UIDNEXT of the last completed sync on (a POP3 Inbox: every download after the
/// newest message the last completed poll handled). So mail stored by a sync that broke off
/// (a dropped connection, a crash) is still new to the next one. The actor runs the rules on
/// `fresh`, then [`Synced::record`]s the server state (the mail is handled), then announces
/// `news`: a crash before the record runs the rules again (they remember what they did, see
/// `rules::applied`) and announces then, one after it loses the announcement but never
/// repeats it.
pub(crate) struct Synced {
    pub counts: SyncCounts,
    /// New unread mail worth a notification (see [`news::announces`]).
    pub news: Vec<NewMailItem>,
    /// The new mail (read or not) the mail rules run on: what arrived in an INBOX since the
    /// previous sync, by the same rules as `news`.
    pub fresh: Vec<MessageId>,
    /// The mailbox and the state to record once the new mail is handled.
    pub checkpoint: (MailboxId, SyncState),
    /// POP3: the download records (UIDLs) of mail gone from the server, forgotten only after
    /// the record. New mail is found by its record, and a poll that deletes what it downloads
    /// (or mail deleted elsewhere after a poll broke off) must not lose it before it is handled.
    pub forget: Vec<String>,
}

impl Synced {
    /// Records the state the mailbox of `account` is now in step with: its new mail is
    /// handled. Then forgets the download records in [`Synced::forget`].
    pub(crate) async fn record(
        &self,
        store: &StoreHandle,
        account: &AccountId,
    ) -> Result<(), Error> {
        let (mailbox, state) = self.checkpoint;
        let forget = self.forget.clone();
        let account = account.clone();
        store
            .run(move |store| {
                store.record_sync_state(mailbox, &state)?;
                if !forget.is_empty() {
                    store.forget_pop_records(&account, &forget)?;
                }
                Ok(())
            })
            .await
    }
}

/// A mailbox sync in progress: changes and removals are applied, the new messages are
/// downloaded one batch per [`download_batch`], newest first, and [`finish_mailbox`] tells
/// what is new once all are stored; the server state is recorded after that (so a sync cut
/// short starts over where it stopped, see [`Synced`]).
pub(crate) struct MailboxSync {
    name: String,
    target: Target,
    uid_validity: UidValidity,
    synced_state: SyncState,
    /// The UIDNEXT of the last completed sync: messages stored from it on are new. None when
    /// nothing is news (not an INBOX, its first sync, a download from scratch after
    /// UIDVALIDITY changed, also one that broke off).
    news_from: Option<Uid>,
    previous_sync: Option<i64>,
    counts: SyncCounts,
    /// The flags of the new messages by UID.
    new: BTreeMap<Uid, Flags>,
    /// The modseqs of the new messages above the mailbox's (they arrived or changed after it
    /// was opened): the recorded state says nothing about those.
    new_modseqs: HashMap<Uid, ModSeq>,
    /// The batches still to download, newest first: new messages, then stored bodies.
    batches: VecDeque<Batch>,
    /// The new messages stored by their header, with their reported sizes and why.
    headers: HashMap<Uid, HeaderOnly>,
    /// The session had other work since the mailbox was opened: open it again first.
    reopen: bool,
}

impl MailboxSync {
    /// Every new message is stored.
    pub(crate) fn is_downloaded(&self) -> bool {
        self.batches.is_empty()
    }

    /// The session was used for something else (a replay, a re-fetch): the next batch opens
    /// the mailbox again.
    pub(crate) fn session_used_elsewhere(&mut self) {
        self.reopen = true;
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

/// What a mailbox sync downloads: the download options for the mailbox, and the size above
/// which mail is stored by its header to be downloaded by hand ([`crate::DownloadLimits`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct DownloadPlan {
    pub(crate) policy: DownloadPolicy,
    pub(crate) limit: u64,
}

/// Opens a mailbox, applies what changed and vanished on the server, and plans the download
/// of its new messages (see [`MailboxSync`]).
pub(crate) async fn begin_mailbox(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    account: &AccountId,
    mailbox: &MailboxInfo,
    plan: DownloadPlan,
) -> Result<MailboxSync, Error> {
    let (mailbox_id, state) = open_mailbox(store, account, mailbox).await?;
    let known_state = known_state(session.change_detection(), &state);
    let status = session.examine(&mailbox.name, known_state).await?;
    let uid_validity = status
        .uid_validity
        .ok_or_else(|| Error::MissingUidValidity(mailbox.name.clone()))?;
    let (state, reset) = note_uid_validity(store, mailbox_id, state, uid_validity).await?;
    let local = store
        .run(move |store| store.message_flags(mailbox_id))
        .await?;
    let mut changes = detect_changes(session, &status, &state, &local).await?;
    changes
        .new_modseqs
        .retain(|_, modseq| Some(*modseq) > status.highest_modseq);
    let target = Target {
        id: mailbox_id,
        // Mail the server filed as spam does not change anyone's Autocrypt state.
        autocrypt: mailbox.special_use != Some(SpecialUse::Junk),
    };
    apply_changes(store, target, &changes, state.highest_modseq).await?;
    // Drafts come whole: they are opened to be edited.
    let policy = if mailbox.special_use == Some(SpecialUse::Drafts) {
        DownloadPolicy::default()
    } else {
        plan.policy
    };
    let now = unix_now();
    let (mut batches, headers) =
        plan_downloads(session, &changes.new, &policy, plan.limit, now).await?;
    batches.extend(plan_bodies(store, mailbox_id, &policy, plan.limit, now).await?);
    let announces = news::announces(&mailbox.name, state.uid_validity.is_none(), reset);
    Ok(MailboxSync {
        name: mailbox.name.clone(),
        target,
        uid_validity,
        synced_state: SyncState {
            uid_validity: Some(uid_validity),
            highest_modseq: status.highest_modseq,
            uid_next: uid_next(&status, &local, &changes),
            last_synced_at: None,
        },
        news_from: state.uid_next.filter(|_| announces),
        previous_sync: state.last_synced_at,
        counts: changes.counts(reset),
        new: changes.new,
        new_modseqs: changes.new_modseqs,
        batches,
        headers,
        reopen: false,
    })
}

/// Records the server's UIDVALIDITY before messages are stored under it, so that their UIDs can
/// be checked against it while a first sync still runs, and by the next one if it breaks off.
/// If the mailbox was renumbered since `state`, its messages are dropped first. Returns the
/// state to sync from (still without UIDVALIDITY on a first sync, which is how
/// [`news::announces`] knows it; one that resumes has no [`SyncState::uid_next`], so nothing is
/// news then either) and whether the mailbox was renumbered.
async fn note_uid_validity(
    store: &StoreHandle,
    mailbox: MailboxId,
    state: SyncState,
    uid_validity: UidValidity,
) -> Result<(SyncState, bool), Error> {
    match state.uid_validity {
        Some(stored) if stored == uid_validity => Ok((state, false)),
        Some(_) => {
            store
                .run(move |store| store.reset_mailbox(mailbox, uid_validity))
                .await?;
            Ok((SyncState::default(), true))
        }
        None => {
            let noted = SyncState {
                uid_validity: Some(uid_validity),
                ..state
            };
            store
                .run(move |store| store.record_sync_state(mailbox, &noted))
                .await?;
            Ok((state, false))
        }
    }
}

/// The UIDNEXT to record: the server's, but above every message it listed (one may arrive
/// while the sync runs, and is downloaded with it), also for a server that reports none.
fn uid_next(
    status: &MailboxStatus,
    local: &HashMap<Uid, Flags>,
    changes: &MailboxChanges,
) -> Option<Uid> {
    let listed = local
        .keys()
        .chain(changes.new.keys())
        .max()
        .map(|uid| Uid(uid.0.saturating_add(1)));
    status.uid_next.max(listed)
}

/// One step of a mailbox's download.
#[derive(Debug, PartialEq, Eq)]
enum Batch {
    /// New messages, downloaded whole.
    Whole(Vec<Uid>),
    /// New messages stored by their header ([`MailboxSync::headers`]).
    Headers(Vec<Uid>),
    /// Stored headers-only messages whose bodies are downloaded now.
    Bodies(Vec<MissingBody>),
}

/// A new message stored by its header only: its size on the server, and whether that is too
/// large to download by itself (only by hand, [`crate::manual`]) rather than left out by the
/// options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeaderOnly {
    size: u64,
    manual: bool,
}

/// The batches to download `new` in, newest (highest UID) first, each within
/// [`BATCH_BYTES`] and [`BATCH_MESSAGES`] by the sizes the server reports: the messages whose
/// bodies `policy` wants at `now` whole, then the others by their header, with their sizes
/// (those above `limit` to download by hand).
async fn plan_downloads(
    session: &mut impl ImapSession,
    new: &BTreeMap<Uid, Flags>,
    policy: &DownloadPolicy,
    limit: u64,
    now: i64,
) -> Result<(VecDeque<Batch>, HashMap<Uid, HeaderOnly>), Error> {
    let uids: Vec<Uid> = new.keys().copied().collect();
    let Some(set) = UidSet::from_uids(&uids) else {
        return Ok((VecDeque::new(), HashMap::new()));
    };
    let reported: HashMap<Uid, MessageSize> = session
        .fetch_sizes(&set)
        .await?
        .into_iter()
        .map(|size| (size.uid, size))
        .collect();
    let mut headers = HashMap::new();
    let mut sizes = Vec::new();
    for uid in uids {
        let reported = reported.get(&uid);
        let size = reported.map_or(UNKNOWN_SIZE, |reported| u64::from(reported.size));
        let arrived = reported.and_then(|reported| reported.internal_date);
        if size > limit {
            let manual = true;
            headers.insert(uid, HeaderOnly { size, manual });
        } else if !policy.wants_body(size, arrived, now) {
            let manual = false;
            headers.insert(uid, HeaderOnly { size, manual });
        } else {
            sizes.push((uid, size));
        }
    }
    let mut batches: VecDeque<Batch> = batches_newest_first(sizes, BATCH_BYTES, BATCH_MESSAGES)
        .into_iter()
        .map(Batch::Whole)
        .collect();
    // Headers are small: they come last, many at a time.
    batches.extend(
        batches_newest_first(
            headers.keys().map(|uid| (*uid, 0)),
            u64::MAX,
            BATCH_MESSAGES,
        )
        .into_iter()
        .map(Batch::Headers),
    );
    Ok((batches, headers))
}

/// The batches of stored headers-only messages of the mailbox whose bodies `policy` wants at
/// `now` (it allows more than when they were stored), newest first, at most
/// [`BODIES_PER_SYNC`]; none if it wants no bodies at all.
async fn plan_bodies(
    store: &StoreHandle,
    mailbox: MailboxId,
    policy: &DownloadPolicy,
    limit: u64,
    now: i64,
) -> Result<Vec<Batch>, Error> {
    if policy.bodies == hermod_protocol::BodyDownload::Headers {
        return Ok(Vec::new());
    }
    let since = policy.oldest(now);
    let max_size = policy.max_size().min(limit);
    let missing = store
        .read(move |store| store.missing_bodies(mailbox, since, max_size, BODIES_PER_SYNC))
        .await?;
    Ok(body_batches(missing))
}

/// Groups `missing` (newest first) into batches within [`BATCH_BYTES`] (a larger one alone)
/// and [`BATCH_MESSAGES`], keeping the order.
fn body_batches(missing: Vec<MissingBody>) -> Vec<Batch> {
    let mut batches = Vec::new();
    let mut batch: Vec<MissingBody> = Vec::new();
    let mut bytes = 0_u64;
    for body in missing {
        let full = batch.len() >= BATCH_MESSAGES || bytes.saturating_add(body.size) > BATCH_BYTES;
        if !batch.is_empty() && full {
            batches.push(Batch::Bodies(std::mem::take(&mut batch)));
            bytes = 0;
        }
        bytes = bytes.saturating_add(body.size);
        batch.push(body);
    }
    if !batch.is_empty() {
        batches.push(Batch::Bodies(batch));
    }
    batches
}

/// Groups messages (UID and size) into batches of at most `max_bytes` (a larger message
/// alone) and `max_messages`, newest (highest UID) first.
pub(crate) fn batches_newest_first(
    sizes: impl IntoIterator<Item = (Uid, u64)>,
    max_bytes: u64,
    max_messages: usize,
) -> VecDeque<Vec<Uid>> {
    let mut sizes: Vec<(Uid, u64)> = sizes.into_iter().collect();
    sizes.sort_unstable_by_key(|(uid, _)| std::cmp::Reverse(*uid));
    let mut batches = VecDeque::new();
    let mut batch = Vec::new();
    let mut bytes = 0_u64;
    for (uid, size) in sizes {
        let full = batch.len() >= max_messages.max(1) || bytes.saturating_add(size) > max_bytes;
        if !batch.is_empty() && full {
            batches.push_back(std::mem::take(&mut batch));
            bytes = 0;
        }
        batch.push(uid);
        bytes = bytes.saturating_add(size);
    }
    if !batch.is_empty() {
        batches.push_back(batch);
    }
    batches
}

/// Downloads, indexes and stores the next batch (see [`MailboxSync`]). Parsing runs on the
/// blocking pool, so it never holds up the runtime. Returns the old and new hashes of the
/// stored messages whose bodies came now (for the rules' memory).
pub(crate) async fn download_batch(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    sync: &mut MailboxSync,
) -> Result<Vec<(String, String)>, Error> {
    if std::mem::take(&mut sync.reopen) {
        let status = session.examine(&sync.name, None).await?;
        if status.uid_validity != Some(sync.uid_validity) {
            return Err(Error::MailboxRenumbered(sync.name.clone()));
        }
    }
    let fetched = match sync.batches.pop_front() {
        None => return Ok(Vec::new()),
        Some(Batch::Bodies(bodies)) => return download_bodies(session, store, sync, bodies).await,
        Some(Batch::Headers(uids)) => fetch_stand_ins(session, sync, &uids).await?,
        Some(Batch::Whole(uids)) => {
            let Some(set) = UidSet::from_uids(&uids) else {
                return Ok(Vec::new());
            };
            let fetched = session.fetch_raw(&set, FETCH_BYTES).await?;
            requeue_dropped(sync, &uids, &fetched);
            fetched.into_iter().map(|raw| (raw, None, None)).collect()
        }
    };
    let flags: BTreeMap<Uid, Flags> = fetched
        .iter()
        .filter_map(|(raw, _, _)| Some((raw.uid, sync.new.get(&raw.uid)?.clone())))
        .collect();
    let modseqs: Vec<(Uid, ModSeq)> = flags
        .keys()
        .filter_map(|uid| Some((*uid, *sync.new_modseqs.get(uid)?)))
        .collect();
    let prepared = tokio::task::spawn_blocking(move || {
        fetched
            .into_iter()
            .map(|(raw, stand_in, attachments)| {
                PreparedMessage::new(raw, &flags, stand_in, attachments)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|error| Error::StoreTask(error.to_string()))?;
    store_prepared(store, sync.target, prepared, modseqs).await?;
    Ok(Vec::new())
}

/// A fetched message to store: its bytes, how it is stored by its header only if so, and then
/// whether its header announces attachments.
type Fetched = (RawMessage, Option<HeaderOnly>, Option<bool>);

/// The headers of `uids` as the stand-ins to store for them ([`crate::too_large`]).
async fn fetch_stand_ins(
    session: &mut impl ImapSession,
    sync: &MailboxSync,
    uids: &[Uid],
) -> Result<Vec<Fetched>, Error> {
    let Some(set) = UidSet::from_uids(uids) else {
        return Ok(Vec::new());
    };
    let headers = session.fetch_headers(&set).await?;
    Ok(headers
        .into_iter()
        .filter_map(|header| {
            let stand = *sync.headers.get(&header.uid)?;
            let attachments = crate::too_large::announces_attachments(&header.bytes);
            let bytes = if stand.manual {
                crate::too_large::to_download(&header.bytes, stand.size)
            } else {
                crate::too_large::headers_only(&header.bytes, stand.size)
            };
            let stand_in = RawMessage { bytes, ..header };
            Some((stand_in, Some(stand), Some(attachments)))
        })
        .collect())
}

/// Downloads the bodies of stored headers-only messages and stores them; puts those the
/// fetch dropped (over [`FETCH_BYTES`]) back in front, each alone.
async fn download_bodies(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    sync: &mut MailboxSync,
    bodies: Vec<MissingBody>,
) -> Result<Vec<(String, String)>, Error> {
    let uids: Vec<Uid> = bodies.iter().map(|body| body.uid).collect();
    let Some(set) = UidSet::from_uids(&uids) else {
        return Ok(Vec::new());
    };
    let fetched = session.fetch_raw(&set, FETCH_BYTES).await?;
    if bodies.len() > 1 {
        let kept: HashSet<Uid> = fetched.iter().map(|message| message.uid).collect();
        for body in bodies.iter().rev().filter(|body| !kept.contains(&body.uid)) {
            sync.batches.push_front(Batch::Bodies(vec![*body]));
        }
    }
    let ids = bodies.iter().map(|body| (body.uid, body.id)).collect();
    // A message the server swapped stays a stand-in; it is fetched again when read.
    Ok(crate::bodies::store_bodies(store, fetched, ids)
        .await?
        .renamed)
}

/// Puts the messages of `batch` that the fetch dropped (over [`FETCH_BYTES`]) back in front,
/// each alone and newest first; one fetched alone is always kept, and one the server no
/// longer has is then simply not there.
fn requeue_dropped(sync: &mut MailboxSync, batch: &[Uid], fetched: &[RawMessage]) {
    if batch.len() < 2 {
        return;
    }
    let kept: HashSet<Uid> = fetched.iter().map(|message| message.uid).collect();
    for uid in batch.iter().rev().filter(|uid| !kept.contains(uid)) {
        sync.batches.push_front(Batch::Whole(vec![*uid]));
    }
}

/// What the sync changed and which mail is new, with the server state to record once that
/// is handled (see [`Synced`]).
pub(crate) async fn finish_mailbox(
    store: &StoreHandle,
    sync: MailboxSync,
) -> Result<Synced, Error> {
    let mailbox_id = sync.target.id;
    let stored = match sync.news_from {
        Some(from) => {
            store
                .run(move |store| {
                    let mut stored = store.messages_from_uid(mailbox_id, from)?;
                    // Imported mail (its APPEND, downloaded by this sync) is no news, however
                    // its date reads; a missing copy is judged by its date like any mail.
                    stored.retain(|message| {
                        !store
                            .raw_message(message.id)
                            .is_ok_and(|raw| crate::import::is_imported(&raw))
                    });
                    Ok(stored)
                })
                .await?
        }
        None => Vec::new(),
    };
    let (fresh, news) = news::sort(stored, sync.previous_sync);
    let synced_state = SyncState {
        last_synced_at: Some(unix_now()),
        ..sync.synced_state
    };
    Ok(Synced {
        counts: sync.counts,
        news,
        fresh,
        checkpoint: (mailbox_id, synced_state),
        forget: Vec::new(),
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
    let fetched = session.fetch_raw(&uids, FETCH_BYTES).await?;
    let Some(raw) = fetched.into_iter().find(|raw| raw.uid == uid) else {
        store
            .run(move |store| store.remove_messages(mailbox_id, &[uid]))
            .await?;
        return Err(Error::MessageGone(message));
    };
    let bytes = raw.bytes;
    store
        .run(move |store| {
            if !crate::bodies::is_same_message(store, message, &bytes)? {
                return Ok(None);
            }
            store.restore_blob(message, &bytes)?;
            Ok(Some(bytes))
        })
        .await?
        .ok_or(Error::OtherMessage(message))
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
        SpecialUse::Important => "\\Important",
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

/// Removes the vanished messages and stores the changed flags, with the modseqs above
/// `recorded` (the mailbox's, from the last completed sync; this one records its own at the
/// end): a flag the user sets until then is no conflict with what they already see.
async fn apply_changes(
    store: &StoreHandle,
    target: Target,
    changes: &MailboxChanges,
    recorded: Option<ModSeq>,
) -> Result<(), Error> {
    let mailbox_id = target.id;
    let removed = changes.removed.clone();
    let flag_updates = changes.flag_updates.clone();
    let modseqs: Vec<(Uid, ModSeq)> = changes
        .modseqs
        .iter()
        .copied()
        .filter(|(_, modseq)| Some(*modseq) > recorded)
        .collect();
    store
        .run(move |store| {
            store.remove_messages(mailbox_id, &removed)?;
            for (uid, flags) in &flag_updates {
                store.update_flags(mailbox_id, *uid, flags)?;
            }
            for (uid, modseq) in modseqs {
                store.record_seen_modseq(mailbox_id, uid, modseq)?;
            }
            Ok(())
        })
        .await
}

/// Stores a downloaded batch, with the `modseqs` its flags were seen at where the mailbox's
/// recorded one is lower: a flag the user sets then is no conflict with what they see.
async fn store_prepared(
    store: &StoreHandle,
    target: Target,
    prepared: Vec<PreparedMessage>,
    modseqs: Vec<(Uid, ModSeq)>,
) -> Result<(), Error> {
    let Target {
        id: mailbox_id,
        autocrypt,
    } = target;
    store
        .run(move |store| {
            let whole: Vec<NewMessage<'_>> = prepared
                .iter()
                .filter(|message| message.stand_in.is_none())
                .map(PreparedMessage::as_new_message)
                .collect();
            store.insert_messages(mailbox_id, &whole)?;
            for manual in [false, true] {
                let partial: Vec<(&PreparedMessage, u64)> = prepared
                    .iter()
                    .filter_map(|message| {
                        let stand_in = message
                            .stand_in
                            .filter(|stand_in| stand_in.manual == manual)?;
                        Some((message, stand_in.size))
                    })
                    .collect();
                if partial.is_empty() {
                    continue;
                }
                let messages: Vec<NewMessage<'_>> = partial
                    .iter()
                    .map(|(message, _)| message.as_new_message())
                    .collect();
                let sizes: Vec<u64> = partial.iter().map(|(_, size)| *size).collect();
                store.insert_headers_only(mailbox_id, &messages, &sizes, manual)?;
            }
            for (uid, modseq) in modseqs {
                store.record_seen_modseq(mailbox_id, uid, modseq)?;
            }
            if autocrypt {
                for message in &prepared {
                    message.record_sighting(store)?;
                }
            }
            Ok(())
        })
        .await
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
    /// Stored by its header only: its size on the server, and whether to download by hand.
    stand_in: Option<HeaderOnly>,
}

impl PreparedMessage {
    /// `raw` with its flags from `flags_by_uid`; a stand-in of a message stored by its header
    /// only with how (`stand_in`) and whether its header `announces` attachments.
    fn new(
        raw: RawMessage,
        flags_by_uid: &BTreeMap<Uid, Flags>,
        stand_in: Option<HeaderOnly>,
        announces: Option<bool>,
    ) -> Self {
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
            // A stand-in's note is no body: only its header is searchable.
            body_text: if stand_in.is_some() {
                String::new()
            } else {
                fields.body_text
            },
            has_attachments: announces.unwrap_or(fields.has_attachments),
            sighting: hermod_mime::autocrypt_sighting(&raw.bytes),
            stand_in,
            raw,
        }
    }

    fn record_sighting(&self, store: &hermod_store::Store) -> Result<(), hermod_store::Error> {
        match &self.sighting {
            Some(sighting) => crate::autocrypt::record_arrival(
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

#[cfg(test)]
mod tests {
    use super::*;

    fn uids(batch: &[Uid]) -> Vec<u32> {
        batch.iter().map(|uid| uid.0).collect()
    }

    #[test]
    fn batches_are_bounded_by_bytes_and_count_newest_first() {
        let sizes = [(1, 3), (2, 3), (3, 3), (4, 3), (5, 3)].map(|(uid, size)| (Uid(uid), size));
        let batches: Vec<Vec<u32>> = batches_newest_first(sizes, 8, 10)
            .iter()
            .map(|batch| uids(batch))
            .collect();
        assert_eq!(batches, [vec![5, 4], vec![3, 2], vec![1]]);
        let by_count: Vec<Vec<u32>> = batches_newest_first(sizes, 100, 2)
            .iter()
            .map(|batch| uids(batch))
            .collect();
        assert_eq!(by_count, [vec![5, 4], vec![3, 2], vec![1]]);
    }

    #[test]
    fn a_message_larger_than_a_batch_goes_alone() {
        let sizes = [(1, 2), (2, 50), (3, 2), (4, 2)].map(|(uid, size)| (Uid(uid), size));
        let batches: Vec<Vec<u32>> = batches_newest_first(sizes, 8, 10)
            .iter()
            .map(|batch| uids(batch))
            .collect();
        assert_eq!(batches, [vec![4, 3], vec![2], vec![1]]);
        assert!(batches_newest_first([], 8, 10).is_empty());
    }
}
