//! Bodies of mail stored by its header only (download options, Free space): reading such a
//! message downloads its body through the account's actor and stores it, so the message is
//! whole from then on (searchable, readable offline). Offline, the reader shows the stand-in,
//! which says so. Encrypted mail is fetched and stored as it is on the server, never
//! decrypted. The sync fills in bodies too, once the options allow more ([`crate::sync`]).
//!
//! Mail too large to download by itself is never downloaded here: reading it shows its stand-in
//! and only the user's Download fetches it ([`crate::manual`]).

use crate::actor::{ActorContext, Command};
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::store_handle::StoreHandle;
use hermod_core::{MessageId, Uid};
use hermod_imap::{ImapSession, RawMessage, UidSet};
use hermod_store::{MessageLocation, NewBody, PartialState};
use std::collections::HashMap;
use tokio::sync::oneshot;

/// The most message bytes one body download keeps (as the sync's batches).
const FETCH_BYTES: usize = 8 * 1024 * 1024;

/// A stored message as it is in the store.
enum StoredRaw {
    Whole(Vec<u8>),
    /// Stored by its header only: the stand-in.
    HeadersOnly(Vec<u8>),
    /// Too large to download by itself: the stand-in; only the user downloads the body.
    ByHand(Vec<u8>),
    /// Whole, but too large to read into memory (downloaded by hand): its start.
    Start(Vec<u8>),
}

impl<C: Connector> Engine<C> {
    /// The raw bytes of a stored message: a damaged blob is downloaded again, and the body of
    /// a message stored by its header only is downloaded (an error if that fails).
    /// One too large to download by itself is [`Error::NotDownloaded`]; one too large to read
    /// into memory [`Error::TooLargeToOpen`].
    pub(crate) async fn raw_message(&self, message: MessageId) -> Result<Vec<u8>, Error> {
        match self.stored_raw(message).await? {
            StoredRaw::Whole(raw) => Ok(raw),
            StoredRaw::HeadersOnly(_) => self.fetch_body(message).await,
            StoredRaw::ByHand(_) => Err(Error::NotDownloaded(message)),
            StoredRaw::Start(_) => Err(Error::TooLargeToOpen(message)),
        }
    }

    /// As [`Self::raw_message`], but the stand-in of a message stored by its header only if
    /// its body cannot be downloaded now (offline) or is downloaded only by hand: the reader
    /// shows that; and only the start of one too large to read into memory
    /// ([`crate::manual::START_BYTES`]).
    pub(crate) async fn readable_raw(&self, message: MessageId) -> Result<Vec<u8>, Error> {
        match self.stored_raw(message).await? {
            StoredRaw::Whole(raw) | StoredRaw::Start(raw) => Ok(raw),
            StoredRaw::ByHand(stand_in) => Ok(stand_in),
            StoredRaw::HeadersOnly(stand_in) => match self.fetch_body(message).await {
                Err(Error::MessageGone(gone)) => Err(Error::MessageGone(gone)),
                Err(_) => Ok(stand_in),
                fetched => fetched,
            },
        }
    }

    /// The raw bytes of a stored message as they are stored, without downloading a body: None
    /// if it is stored by its header only or too large to read into memory. A damaged blob is
    /// downloaded again.
    pub(crate) async fn stored_whole(&self, message: MessageId) -> Result<Option<Vec<u8>>, Error> {
        match self.stored_raw(message).await? {
            StoredRaw::Whole(raw) => Ok(Some(raw)),
            StoredRaw::HeadersOnly(_) | StoredRaw::ByHand(_) | StoredRaw::Start(_) => Ok(None),
        }
    }

    async fn stored_raw(&self, message: MessageId) -> Result<StoredRaw, Error> {
        let (partial, raw) = self.read_stored(message).await?;
        match (partial, raw) {
            (Some(PartialState { manual: true, .. }), Ok(stand_in)) => {
                Ok(StoredRaw::ByHand(stand_in))
            }
            (Some(_), Ok(stand_in)) => Ok(StoredRaw::HeadersOnly(stand_in)),
            (Some(_), Err(hermod_store::Error::MissingBlob(_))) => {
                Ok(StoredRaw::Whole(self.fetch_body(message).await?))
            }
            (None, Ok(raw)) => Ok(StoredRaw::Whole(raw)),
            (None, Err(hermod_store::Error::MissingBlob(_))) => {
                Ok(StoredRaw::Whole(self.refetch(message).await?))
            }
            (None, Err(hermod_store::Error::TooLargeToRead(_))) => {
                let start = self
                    .store
                    .read(move |store| store.raw_message_start(message, crate::manual::START_BYTES))
                    .await?;
                Ok(StoredRaw::Start(start))
            }
            (_, Err(error)) => Err(error.into()),
        }
    }

    /// Whether the message is stored by its header only, and its stored bytes, read so that
    /// the two belong together. A body download or Free space may swap the blob (and collect
    /// the old one) between the reads: then they are read again, so a blob collected just now
    /// is not taken for a damaged one, nor a stand-in for the whole message.
    async fn read_stored(
        &self,
        message: MessageId,
    ) -> Result<(Option<PartialState>, Result<Vec<u8>, hermod_store::Error>), Error> {
        let mut attempts = 0;
        loop {
            attempts += 1;
            let (before, raw, after) = self
                .store
                .read(move |store| {
                    let before = store.partial_state(message)?;
                    let raw = store.raw_message(message);
                    Ok((before, raw, store.partial_state(message)?))
                })
                .await?;
            let changed =
                before != after || matches!(raw, Err(hermod_store::Error::MissingBlob(_)));
            if !changed || attempts == 3 {
                return Ok((after, raw));
            }
        }
    }

    /// Downloads and stores the body of a message stored by its header only.
    async fn fetch_body(&self, message: MessageId) -> Result<Vec<u8>, Error> {
        let location = self
            .store
            .run(move |store| store.message_location(message))
            .await?;
        let account = location.account.clone();
        let (reply, response) = oneshot::channel();
        let command = Command::FetchBody {
            message,
            location,
            reply,
        };
        self.send_command(&account, command).await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }
}

/// Downloads the body of the message stored by its header only at `location` and stores it;
/// returns the whole message. One too large to download by itself (by its size on the server)
/// is left as it is and marked to be downloaded by hand ([`Error::NotDownloaded`]). The rules
/// learn the new hash.
pub(crate) async fn fetch_body<C: Connector>(
    session: &mut impl ImapSession,
    context: &ActorContext<C>,
    message: MessageId,
    location: MessageLocation,
) -> Result<Vec<u8>, Error> {
    let store = &context.store;
    let Some(state) = store.run(move |store| store.partial_state(message)).await? else {
        // Filled meanwhile (by the sync).
        return store.run(move |store| store.raw_message(message)).await;
    };
    if state.manual || state.server_size > context.settings.download_limits.imap() {
        store.run(move |store| store.mark_manual(message)).await?;
        return Err(Error::NotDownloaded(message));
    }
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
    let bytes = raw.bytes.clone();
    let stored = store_bodies(store, vec![raw], HashMap::from([(uid, message)])).await?;
    if !stored.others.is_empty() {
        return Err(Error::OtherMessage(message));
    }
    context.rules.carry_over(&stored.renamed);
    // The stand-in is left over.
    crate::sync::collect_unreferenced_blobs(store).await?;
    Ok(bytes)
}

/// What [`store_bodies`] did.
#[derive(Debug, Default)]
pub(crate) struct StoredBodies {
    /// The hashes of the filled messages' old and new bytes (for the rules' memory).
    pub(crate) renamed: Vec<(String, String)>,
    /// The messages the server sent another message for (another Message-ID than the stored
    /// header's): they stay stored by their header only.
    pub(crate) others: Vec<MessageId>,
}

/// Stores the downloaded bodies of headers-only messages (`ids` by UID). A fetched message is
/// taken only if it has the Message-ID of the stored header (both none counts as the same): a
/// server cannot slip another message in under a header the list, the rules and the news
/// already showed. Parsing runs on the blocking pool.
pub(crate) async fn store_bodies(
    store: &StoreHandle,
    fetched: Vec<RawMessage>,
    ids: HashMap<Uid, MessageId>,
) -> Result<StoredBodies, Error> {
    let prepared = tokio::task::spawn_blocking(move || {
        fetched
            .into_iter()
            .filter_map(|raw| {
                let id = *ids.get(&raw.uid)?;
                let fields = hermod_mime::index_fields(&raw.bytes);
                Some((
                    id,
                    raw.bytes,
                    fields.envelope.message_id,
                    fields.body_text,
                    fields.has_attachments,
                ))
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|error| Error::StoreTask(error.to_string()))?;
    store
        .run(move |store| {
            let mut stored = StoredBodies::default();
            for (id, raw, message_id, body_text, has_attachments) in &prepared {
                let known = match store.message_summary(*id) {
                    Ok(summary) => summary.envelope.message_id,
                    // Gone meanwhile: nothing to fill.
                    Err(hermod_store::Error::UnknownMessage(_)) => continue,
                    Err(error) => return Err(error),
                };
                if known != *message_id {
                    stored.others.push(*id);
                    continue;
                }
                let body = NewBody {
                    raw,
                    body_text,
                    has_attachments: *has_attachments,
                };
                stored.renamed.extend(store.fill_body(*id, &body)?);
            }
            Ok(stored)
        })
        .await
}

/// Whether `fetched`, downloaded again for the stored `message`, is that message: it has the
/// stored Message-ID (or, like the stored header, none).
pub(crate) fn is_same_message(
    store: &hermod_store::Store,
    message: MessageId,
    fetched: &[u8],
) -> Result<bool, hermod_store::Error> {
    let known = store.message_summary(message)?.envelope.message_id;
    Ok(hermod_mime::envelope_of(fetched).message_id == known)
}
