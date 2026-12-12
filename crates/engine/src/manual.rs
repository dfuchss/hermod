//! Downloading mail by hand: mail larger than Hermod downloads by itself
//! ([`crate::DownloadLimits`]) is stored by its header (IMAP) or listed in the Inbox by it
//! (POP3, [`crate::pop`]), and the user downloads it with [`Engine::download_message`].
//!
//! Such mail may be far larger than what Hermod holds in memory, so it never is: an IMAP
//! message comes piece by piece (`BODY.PEEK[]<offset.length>`, [`PIECE`] bytes at a time) and
//! a POP3 message line by line, straight into a file in the blob directory, which then becomes
//! the message's blob by a rename. Only its start ([`START_BYTES`]) is parsed, for the index
//! entry and the check that it is the message whose header is stored (its Message-ID, as for
//! any body downloaded later, see [`crate::bodies::store_bodies`]). A download stops at
//! [`MAX_BY_HAND`]; it reports its progress and can be cancelled; a failed or cancelled one
//! leaves the stand-in as it was (the file is removed).

use crate::actor::Command;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::import::TransferControl;
use crate::store_handle::StoreHandle;
use hermod_core::MessageId;
use hermod_imap::{ImapSession, UidSet};
use hermod_protocol::TransferProgress;
use hermod_store::{Envelope, FileBody, MessageLocation};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::sync::PoisonError;
use tempfile::NamedTempFile;
use tokio::sync::oneshot;

/// The largest message Hermod downloads even by hand (2 GiB): IMAP numbers the bytes of a
/// partial fetch with 32 bits, and a message this large is beyond what a mail client can show.
pub const MAX_BY_HAND: u64 = 2 * 1024 * 1024 * 1024;

/// The bytes one partial IMAP fetch asks for: what a download holds in memory at a time.
pub(crate) const PIECE: u32 = 1024 * 1024;

/// The start of a downloaded message that is parsed for its index entry (search text,
/// attachment mark) and its Message-ID; the rest is stored unread. Also what the reader shows
/// of a message too large to read into memory ([`hermod_store::MAX_WHOLE_READ`]).
pub(crate) const START_BYTES: u64 = 8 * 1024 * 1024;

impl<C: Connector> Engine<C> {
    /// Downloads a message that is stored by its header only (one too large to download by
    /// itself) and stores it whole; nothing happens if it is whole already. `control` gets the
    /// progress in bytes, and cancelling it stops the download ([`Error::DownloadCancelled`]).
    /// A message the server no longer has is [`Error::GoneFromServer`]; one larger than
    /// [`MAX_BY_HAND`] is [`Error::TooLargeToDownload`]. On any failure the message stays as
    /// it was.
    pub async fn download_message(
        &self,
        message: MessageId,
        control: TransferControl,
    ) -> Result<(), Error> {
        let (state, location) = self
            .store
            .read(move |store| {
                Ok((
                    store.partial_state(message)?,
                    store.message_location(message)?,
                ))
            })
            .await?;
        if state.is_none() {
            return Ok(());
        }
        let _downloading = Downloading::begin(&self.downloading, message)?;
        let account = self.account(&location.account)?;
        if account.pop3().is_some() {
            // In the account's actor: a poll must not hold the maildrop meanwhile.
            let (reply, response) = oneshot::channel();
            let command = Command::DownloadByHand {
                message,
                control,
                reply,
            };
            self.send_command(&location.account, command).await?;
            return response
                .await
                .map_err(|_| Error::ActorStopped(location.account.to_string()))?;
        }
        // A connection of its own: the account's syncs go on meanwhile.
        let mut session = self.connector.connect(&account).await?;
        let fetched = fetch_to_file(&mut session, &self.store, message, &location, &control).await;
        // The connection goes away either way.
        let _ = session.logout().await;
        let renamed = store_download(&self.store, message, fetched?, None).await?;
        self.rules.carry_over(&renamed);
        // The stand-in is left over.
        crate::sync::collect_unreferenced_blobs(&self.store).await
    }
}

/// A message being downloaded by hand, for as long as this lives: a second download of it
/// meanwhile (the reader opened again) is refused instead of running beside the first, which
/// would fetch it twice and pass the check for free disk space twice.
struct Downloading<'a> {
    running: &'a std::sync::Mutex<HashSet<MessageId>>,
    message: MessageId,
}

impl<'a> Downloading<'a> {
    fn begin(
        running: &'a std::sync::Mutex<HashSet<MessageId>>,
        message: MessageId,
    ) -> Result<Self, Error> {
        let mut set = running.lock().unwrap_or_else(PoisonError::into_inner);
        if !set.insert(message) {
            return Err(Error::AlreadyDownloading);
        }
        Ok(Self { running, message })
    }
}

impl Drop for Downloading<'_> {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.message);
    }
}

/// Downloads the IMAP message at `location` (stored as `message`) piece by piece into a new
/// download file of the store. Its size must be near the server's `RFC822.SIZE`
/// ([`size_fits`], else [`Error::WrongSize`]), and the disk must have room for that.
async fn fetch_to_file(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    message: MessageId,
    location: &MessageLocation,
    control: &TransferControl,
) -> Result<NamedTempFile, Error> {
    let mailbox = location.mailbox;
    let stored = store.run(move |store| store.sync_state(mailbox)).await?;
    let status = session.examine(&location.mailbox_name, None).await?;
    if status.uid_validity != stored.uid_validity {
        return Err(Error::MailboxRenumbered(location.mailbox_name.clone()));
    }
    let uid = location.uid;
    let size = server_size(session, message, uid).await?;
    let mut file = store.run(move |store| store.download_file(size)).await?;
    let mut offset = 0_u32;
    loop {
        if control.cancelled() {
            return Err(Error::DownloadCancelled);
        }
        let piece = session
            .fetch_partial(uid, offset, PIECE)
            .await?
            .ok_or(Error::GoneFromServer)?;
        // A server that ignores the range would send the whole message every time.
        let length = u32::try_from(piece.len())
            .ok()
            .filter(|length| *length <= PIECE)
            .ok_or(Error::NoPartialFetch)?;
        file = append(file, piece).await?;
        // A server sending far more than it announced is stopped at once.
        let done = offset
            .checked_add(length)
            .filter(|done| u64::from(*done) <= most_bytes(size))
            .ok_or(Error::WrongSize {
                announced: size,
                received: u64::from(offset) + u64::from(length),
            })?;
        offset = done;
        control.report(TransferProgress {
            done: u64::from(done),
            total: size.max(u64::from(done)),
            messages: 0,
        });
        if length < PIECE {
            break;
        }
    }
    if size_fits(size, u64::from(offset)) {
        Ok(file)
    } else {
        Err(Error::WrongSize {
            announced: size,
            received: u64::from(offset),
        })
    }
}

/// Slack on top of twice the announced size, for small messages.
const SIZE_SLACK: u64 = 1024 * 1024;

/// The most bytes a download of a message announced as `announced` bytes may have: twice
/// that and [`SIZE_SLACK`], but no more than the disk check left room for
/// ([`hermod_store::DOWNLOAD_SPACE_MARGIN`]) and [`MAX_BY_HAND`].
fn most_bytes(announced: u64) -> u64 {
    announced
        .saturating_mul(2)
        .saturating_add(SIZE_SLACK)
        .min(announced.saturating_add(hermod_store::DOWNLOAD_SPACE_MARGIN))
        .min(MAX_BY_HAND)
}

/// Whether `received` bytes are a plausible download of a message announced as `announced`.
/// `RFC822.SIZE` is only an estimate on some servers (Exchange; others that store mail
/// compressed or convert it on the fly differ by line endings), so an exact match would fail
/// every download by hand there. The message is matched by UIDVALIDITY, UID and, once
/// downloaded, its Message-ID ([`store_download`]); only a size grossly off (more than twice
/// and [`SIZE_SLACK`] either way, or beyond [`most_bytes`]) is taken for a different, cut
/// off or bogus answer.
fn size_fits(announced: u64, received: u64) -> bool {
    received <= most_bytes(announced)
        && announced <= received.saturating_mul(2).saturating_add(SIZE_SLACK)
}

/// The size of message `uid` (stored as `message`) by its `RFC822.SIZE`; at most
/// [`MAX_BY_HAND`].
async fn server_size(
    session: &mut impl ImapSession,
    message: MessageId,
    uid: hermod_core::Uid,
) -> Result<u64, Error> {
    let set = UidSet::from_uids(&[uid]).ok_or(Error::MessageGone(message))?;
    let size = session
        .fetch_sizes(&set)
        .await?
        .into_iter()
        .find(|size| size.uid == uid)
        .map(|size| u64::from(size.size))
        .ok_or(Error::GoneFromServer)?;
    if size > MAX_BY_HAND {
        return Err(Error::TooLargeToDownload(crate::too_large::megabytes(size)));
    }
    Ok(size)
}

/// Appends `piece` to the download file, on the blocking pool.
async fn append(mut file: NamedTempFile, piece: Vec<u8>) -> Result<NamedTempFile, Error> {
    tokio::task::spawn_blocking(move || {
        file.write_all(&piece)?;
        Ok(file)
    })
    .await
    .map_err(|error| Error::StoreTask(error.to_string()))?
    .map_err(|error: std::io::Error| {
        Error::Transfer(format!("the download could not be written: {error}"))
    })
}

/// The first [`START_BYTES`] of the download file, read on the blocking pool.
async fn start_of(file: NamedTempFile) -> Result<(NamedTempFile, Vec<u8>), Error> {
    tokio::task::spawn_blocking(move || {
        let mut start = Vec::new();
        file.reopen()?.take(START_BYTES).read_to_end(&mut start)?;
        Ok((file, start))
    })
    .await
    .map_err(|error| Error::StoreTask(error.to_string()))?
    .map_err(|error: std::io::Error| {
        Error::Transfer(format!("the download could not be read: {error}"))
    })
}

/// Stores the message downloaded into `file` in place of the stand-in of `message`: indexed by
/// its start, taken only if it has the stored Message-ID (both none counts as the same), and
/// for local mail (a POP3 download, `downloaded_at` its time) durably and with its Autocrypt
/// header noted, as any POP3 download. A POP3 stand-in whose server sent no header (no sender,
/// no Message-ID stored) takes the downloaded envelope. Returns the old and new hash for the
/// rules' memory (none if the message was filled or removed meanwhile).
pub(crate) async fn store_download(
    store: &StoreHandle,
    message: MessageId,
    file: NamedTempFile,
    downloaded_at: Option<i64>,
) -> Result<Vec<(String, String)>, Error> {
    let (file, start) = start_of(file).await?;
    let known = store
        .read(move |store| store.message_summary(message))
        .await?
        .envelope;
    let (fields, announced, sighting) = tokio::task::spawn_blocking(move || {
        (
            hermod_mime::index_fields(&start),
            crate::too_large::announces_attachments(&start),
            hermod_mime::autocrypt_sighting(&start),
        )
    })
    .await
    .map_err(|error| Error::StoreTask(error.to_string()))?;
    let header_unknown =
        downloaded_at.is_some() && known.message_id.is_none() && known.from.is_none();
    if !header_unknown && fields.envelope.message_id != known.message_id {
        return Err(Error::OtherMessage(message));
    }
    let envelope = fields.envelope;
    let body = FileBody {
        body_text: fields.body_text,
        has_attachments: fields.has_attachments || announced,
        envelope: header_unknown.then_some(Envelope {
            subject: envelope.subject,
            from: envelope.from,
            to: envelope.to,
            cc: envelope.cc,
            date: envelope.date,
            message_id: envelope.message_id,
            in_reply_to: envelope.in_reply_to,
            references: envelope.references,
        }),
    };
    store
        .run(move |store| {
            let filled = store.fill_body_from_file(message, file, &body, downloaded_at)?;
            if let (Some(_), Some(sighting), Some(arrived)) = (&filled, &sighting, downloaded_at) {
                crate::autocrypt::record_arrival(store, sighting, arrived)?;
            }
            Ok(filled.into_iter().collect())
        })
        .await
}
