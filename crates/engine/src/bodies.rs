//! Bodies of mail stored by its header only (download options, Free space): reading such a
//! message downloads its body through the account's actor and stores it, so the message is
//! whole from then on (searchable, readable offline). Offline, the reader shows the stand-in,
//! which says so. Encrypted mail is fetched and stored as it is on the server, never
//! decrypted. The sync fills in bodies too, once the options allow more ([`crate::sync`]).

use crate::actor::Command;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::store_handle::StoreHandle;
use hermod_core::{MessageId, Uid};
use hermod_imap::{ImapSession, RawMessage, UidSet};
use hermod_store::{MessageLocation, NewBody};
use std::collections::HashMap;
use tokio::sync::oneshot;

/// The most message bytes one body download keeps (as the sync's batches).
const FETCH_BYTES: usize = 8 * 1024 * 1024;

/// A stored message as it is in the store.
enum StoredRaw {
    Whole(Vec<u8>),
    /// Stored by its header only: the stand-in.
    HeadersOnly(Vec<u8>),
}

impl<C: Connector> Engine<C> {
    /// The raw bytes of a stored message: a damaged blob is downloaded again, and the body of
    /// a message stored by its header only is downloaded (an error if that fails).
    pub(crate) async fn raw_message(&self, message: MessageId) -> Result<Vec<u8>, Error> {
        match self.stored_raw(message).await? {
            StoredRaw::Whole(raw) => Ok(raw),
            StoredRaw::HeadersOnly(_) => self.fetch_body(message).await,
        }
    }

    /// As [`Self::raw_message`], but the stand-in of a message stored by its header only if
    /// its body cannot be downloaded now (offline): the reader shows that.
    pub(crate) async fn readable_raw(&self, message: MessageId) -> Result<Vec<u8>, Error> {
        match self.stored_raw(message).await? {
            StoredRaw::Whole(raw) => Ok(raw),
            StoredRaw::HeadersOnly(stand_in) => match self.fetch_body(message).await {
                Err(Error::MessageGone(gone)) => Err(Error::MessageGone(gone)),
                Err(_) => Ok(stand_in),
                fetched => fetched,
            },
        }
    }

    /// The raw bytes of a stored message as they are stored, without downloading a body: None
    /// if it is stored by its header only. A damaged blob is downloaded again.
    pub(crate) async fn stored_whole(&self, message: MessageId) -> Result<Option<Vec<u8>>, Error> {
        match self.stored_raw(message).await? {
            StoredRaw::Whole(raw) => Ok(Some(raw)),
            StoredRaw::HeadersOnly(_) => Ok(None),
        }
    }

    async fn stored_raw(&self, message: MessageId) -> Result<StoredRaw, Error> {
        let (partial, raw) = self.read_stored(message).await?;
        match (partial, raw) {
            (Some(_), Ok(stand_in)) => Ok(StoredRaw::HeadersOnly(stand_in)),
            (Some(_), Err(hermod_store::Error::MissingBlob(_))) => {
                Ok(StoredRaw::Whole(self.fetch_body(message).await?))
            }
            (None, Ok(raw)) => Ok(StoredRaw::Whole(raw)),
            (None, Err(hermod_store::Error::MissingBlob(_))) => {
                Ok(StoredRaw::Whole(self.refetch(message).await?))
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
    ) -> Result<(Option<u64>, Result<Vec<u8>, hermod_store::Error>), Error> {
        let mut attempts = 0;
        loop {
            attempts += 1;
            let (before, raw, after) = self
                .store
                .read(move |store| {
                    let before = store.headers_only(message)?;
                    let raw = store.raw_message(message);
                    Ok((before, raw, store.headers_only(message)?))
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
/// returns the whole message. One too large to download becomes a stand-in that says so
/// ([`crate::too_large`]). `rules` learns its new hash.
pub(crate) async fn fetch_body(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    rules: &crate::rules::RuleBook,
    message: MessageId,
    location: MessageLocation,
) -> Result<Vec<u8>, Error> {
    let Some(size) = store.run(move |store| store.headers_only(message)).await? else {
        // Filled meanwhile (by the sync).
        return store.run(move |store| store.raw_message(message)).await;
    };
    if crate::too_large::is_too_large(size) {
        return too_large(store, message, size).await;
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
    rules.carry_over(&stored.renamed);
    // The stand-in is left over.
    crate::sync::collect_unreferenced_blobs(store).await?;
    Ok(bytes)
}

/// Stores a stand-in that says the message is too large to download in place of the
/// headers-only one (its header is the same).
async fn too_large(store: &StoreHandle, message: MessageId, size: u64) -> Result<Vec<u8>, Error> {
    store
        .run(move |store| {
            let header = store.raw_message(message)?;
            let stand_in = crate::too_large::stand_in(
                &RawMessage {
                    uid: Uid(0),
                    internal_date: None,
                    bytes: header,
                },
                size,
            );
            let fields = hermod_mime::index_fields(&stand_in.bytes);
            let body = NewBody {
                raw: &stand_in.bytes,
                body_text: &fields.body_text,
                has_attachments: false,
            };
            store.fill_body(message, &body)?;
            Ok(stand_in.bytes)
        })
        .await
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
