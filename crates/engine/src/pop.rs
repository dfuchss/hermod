//! POP3 accounts: mail is downloaded into local mailboxes, which live only on this machine.
//!
//! A poll lists the maildrop with `UIDL` and downloads every message whose unique id the store
//! has not seen; each one is stored durably together with its UIDL in one transaction, so a
//! UIDL is never downloaded twice. Only then, and only for messages stored that way, deletes
//! are marked (`DELE`) as the account's options say; `QUIT` commits them. A poll that fails
//! midway drops the connection without `QUIT`, which deletes nothing on the server (RFC 1939),
//! so neither a crash nor a broken connection can lose mail.
//!
//! A message larger than Hermod downloads by itself ([`crate::DownloadLimits`], at most the
//! session's [`hermod_pop::MAX_MESSAGE`], 256 MiB) is not downloaded: it stays on the server
//! and is listed in the Inbox by its header (`TOP n 0`; without `TOP` its subject names its
//! size), stored by its header only and recorded as skipped, so later polls pass it by and no
//! option deletes it; the other mail goes on. It is skipped by the size `LIST` gives; a server
//! that gives less and then sends more ends the poll without `QUIT`, and the next poll lists
//! it. The user downloads it by hand ([`download_by_hand`]): streamed to a file, then stored
//! like any download, after which the deletion options apply to it.
//!
//! Changes to local mail (flags, moves, deletes) are done in the store at once; nothing is
//! queued for the server.
//!
//! New mail is every download newer than the newest message the last completed poll handled
//! (kept in the Inbox's sync state), so mail a broken-off poll stored is still new to the
//! next one (see [`crate::sync::Synced`]).

use crate::actor::ActorContext;
use crate::config::PopServer;
use crate::connector::{Connector, PopMaildrop};
use crate::error::Error;
use crate::import::TransferControl;
use crate::news;
use crate::operations::{MailboxRole, mailbox_named};
use crate::store_handle::StoreHandle;
use crate::sync::Synced;
use hermod_core::{AccountId, Flags, MailboxId, MessageId, ModSeq, Uid};
use hermod_pop::{MAX_MESSAGE, PopError};
use hermod_protocol::{EngineEvent, SyncCounts, TransferProgress, unix_now};
use hermod_store::{
    Envelope, NewMessage, OutboxState, PopOrigin, PopRecord, PopSkip, Store, SyncState,
};
use std::collections::{HashMap, HashSet};
use std::io::Write;

/// The local mailboxes of a POP3 account: name and special use.
const LOCAL_MAILBOXES: [(&str, Option<&str>); 6] = [
    ("INBOX", None),
    ("Sent", Some("\\Sent")),
    ("Drafts", Some("\\Drafts")),
    ("Trash", Some("\\Trash")),
    ("Archive", Some("\\Archive")),
    ("Junk", Some("\\Junk")),
];

const SECONDS_PER_DAY: i64 = 24 * 60 * 60;

/// The local mailboxes a poll needs.
#[derive(Debug, Clone, Copy)]
struct Destinations {
    inbox: MailboxId,
    trash: MailboxId,
}

/// Creates the local mailboxes of a POP3 account (once; later calls change nothing).
pub(crate) fn create_local_mailboxes(
    store: &Store,
    account: &AccountId,
) -> Result<(), hermod_store::Error> {
    for (name, special_use) in LOCAL_MAILBOXES {
        let mailbox = store.upsert_mailbox(account, name, None)?;
        store.set_special_use(mailbox, special_use)?;
    }
    Ok(())
}

/// Downloads new mail into the local Inbox and deletes on the server what the options say.
pub(crate) async fn poll<C: Connector>(context: &ActorContext<C>) -> Result<Synced, Error> {
    let account = context.account.id.clone();
    let server = context
        .account
        .pop3()
        .cloned()
        .ok_or_else(|| Error::NotPopAccount(account.to_string()))?;
    let destinations = context
        .store
        .try_run(move |store| {
            create_local_mailboxes(store, &account)?;
            let find = |name: &str| {
                mailbox_named(store, &account, name)?.ok_or_else(|| Error::UnknownMailbox {
                    account: account.to_string(),
                    mailbox: name.to_owned(),
                })
            };
            Ok(Destinations {
                inbox: find("INBOX")?,
                trash: find("Trash")?,
            })
        })
        .await?;
    let inbox = destinations.inbox;
    let handled = handled_before(context, inbox).await?;
    let mut session = context.connector.connect_pop(&context.account).await?;
    // On an error the session is dropped without QUIT: nothing is deleted on the server.
    let (counts, gone, complete) =
        download_and_clean(&mut session, context, &server, destinations).await?;
    if complete {
        session.quit().await?;
    }
    // The records of mail gone from the server (deleted by this poll too) are forgotten after
    // the poll is recorded: until then they tell the new mail among the stored.
    let (stored, newest) = context
        .store
        .run(move |store| {
            let stored = match handled {
                Some(handled) => store.pop_downloads_after(inbox, handled)?,
                None => Vec::new(),
            };
            Ok((stored, store.newest_message_id()?))
        })
        .await?;
    let (fresh, news) = news::sort(stored, None);
    let polled = SyncState {
        last_synced_at: Some(unix_now()),
        highest_modseq: Some(ModSeq(u64::try_from(newest.0).unwrap_or(0))),
        ..SyncState::default()
    };
    Ok(Synced {
        counts,
        news,
        fresh,
        checkpoint: (inbox, polled),
        // Gone from the server: should it hand out one of these UIDLs again, that is new mail.
        forget: gone,
    })
}

/// The newest message the last completed poll handled: downloads after it are new. None for
/// the first poll of an account, which downloads its whole maildrop: no news. A poll recorded
/// before Hermod kept this counts as handling everything stored now.
async fn handled_before<C: Connector>(
    context: &ActorContext<C>,
    inbox: MailboxId,
) -> Result<Option<MessageId>, Error> {
    context
        .store
        .run(move |store| {
            let state = store.sync_state(inbox)?;
            if !news::announces("INBOX", state.last_synced_at.is_none(), false) {
                return Ok(None);
            }
            match state.highest_modseq {
                Some(ModSeq(handled)) => {
                    Ok(Some(MessageId(i64::try_from(handled).unwrap_or(i64::MAX))))
                }
                None => store.newest_message_id().map(Some),
            }
        })
        .await
}

/// What a poll knows of the maildrop before it downloads.
struct Maildrop {
    /// Message number and UIDL of every message.
    listing: Vec<(u32, String)>,
    /// The size `LIST` gives, by message number (empty if the server has no `LIST`).
    sizes: HashMap<u32, u64>,
    /// What the store recorded of earlier downloads and skips, by UIDL.
    records: HashMap<String, PopRecord>,
}

/// Downloads the messages the store has not seen, then marks the deletions; returns the
/// UIDLs of mail gone from the server (no longer listed, or marked now) and whether the poll
/// ran to its end. A poll that did not (a message ran over the size limit, so the session is
/// out of step) marks nothing and must end without `QUIT`.
async fn download_and_clean<C: Connector>(
    session: &mut C::Pop,
    context: &ActorContext<C>,
    server: &PopServer,
    destinations: Destinations,
) -> Result<(SyncCounts, Vec<String>, bool), Error> {
    let listing = session.uidl().await.map_err(uidl_error)?;
    let sizes = match session.list().await {
        Ok(sizes) => sizes.into_iter().collect(),
        // Sizes only spare the download of mail too large for it.
        Err(PopError::Refused { .. }) => HashMap::new(),
        Err(error) => return Err(error.into()),
    };
    let records = pop_records(context).await?;
    // Records of mail the server no longer has only block a reused UIDL (whose message would
    // then be skipped, and maybe deleted unseen); not listed now, it cannot be reused in this
    // poll, so they are forgotten with its record (see [`Synced::forget`]).
    let listed: HashSet<&str> = listing.iter().map(|(_, uidl)| uidl.as_str()).collect();
    let mut gone: Vec<String> = records
        .keys()
        .filter(|uidl| !listed.contains(uidl.as_str()))
        .cloned()
        .collect();
    let maildrop = Maildrop {
        listing,
        sizes,
        records,
    };
    let mut counts = SyncCounts::default();
    let complete =
        download_new(session, context, destinations.inbox, &maildrop, &mut counts).await?;
    if complete {
        gone.extend(
            mark_deletions(session, context, server, destinations, &maildrop.listing).await?,
        );
    }
    Ok((counts, gone, complete))
}

/// A message as the maildrop lists it.
#[derive(Debug, Clone, Copy)]
struct Listed<'a> {
    number: u32,
    uidl: &'a str,
    /// The size `LIST` gives, if the server has `LIST`.
    size: Option<u64>,
}

/// Downloads every listed message without a record; lists those too large to download by
/// themselves by their header ([`list_by_header`]). False if one ran over the size limit during
/// `RETR` (or its header could not be fetched): the rest of its response is still on the wire,
/// so the session is dropped (without `QUIT`, deleting nothing) and the next poll lists that
/// message.
async fn download_new<C: Connector>(
    session: &mut C::Pop,
    context: &ActorContext<C>,
    inbox: MailboxId,
    maildrop: &Maildrop,
    counts: &mut SyncCounts,
) -> Result<bool, Error> {
    let limit = context.settings.download_limits.pop();
    for (number, uidl) in &maildrop.listing {
        // LIST gives the size as stored (CRLF lines), while the limit also counts the final
        // `.` line (and the stuffing dot of the line being read): a message listed just within
        // it, or one a server under-reports, runs over during RETR, caught below.
        let listed = Listed {
            number: *number,
            uidl,
            size: maildrop.sizes.get(number).copied(),
        };
        let too_large = listed.size.is_some_and(|size| size > limit);
        match maildrop.records.get(uidl) {
            Some(record) if !record.needs_stand_in() => continue,
            None if !too_large => {}
            _ => {
                if !list_by_header(session, context, inbox, listed, counts).await? {
                    return Ok(false);
                }
                continue;
            }
        }
        match session.retr(*number).await {
            Ok(raw) => {
                if store_download(context, inbox, uidl, raw).await? {
                    counts.new_messages += 1;
                }
            }
            Err(PopError::ResponseTooLarge) => {
                record_skip(context, uidl).await?;
                return Ok(false);
            }
            // This message only (e.g. too broken for the server to send); the next poll tries
            // it again, the others go on.
            Err(error @ PopError::Refused { .. }) => context.emit(EngineEvent::DownloadFailed {
                account: context.account.id.to_string(),
                error: Error::from(error).to_string(),
            }),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

/// Records a message that ran over the size limit during `RETR` as skipped (so no option
/// deletes it); the next poll lists it by its header.
async fn record_skip<C: Connector>(context: &ActorContext<C>, uidl: &str) -> Result<(), Error> {
    let account = context.account.id.clone();
    let key = uidl.to_owned();
    context
        .store
        .run(move |store| store.record_pop_skipped(&account, &key))
        .await?;
    Ok(())
}

/// Lists a message too large to download by itself in the Inbox by its header (`TOP n 0`; a
/// made-up one naming its size if the server refuses `TOP`), stored by its header only and
/// recorded as skipped: it stays on the server, and the user downloads it by hand. False if
/// fetching the header failed otherwise: the session may be out of step, so the poll ends
/// (the message is listed with the made-up header all the same).
async fn list_by_header<C: Connector>(
    session: &mut C::Pop,
    context: &ActorContext<C>,
    inbox: MailboxId,
    listed: Listed<'_>,
    counts: &mut SyncCounts,
) -> Result<bool, Error> {
    // Without LIST, it ran over the session's limit. A size beyond any message (the store
    // keeps it as a signed 64-bit number) would fail the poll at every try.
    let size = listed
        .size
        .unwrap_or(MAX_MESSAGE as u64)
        .min(i64::MAX.unsigned_abs());
    let (header, in_step) = match session.top_header(listed.number).await {
        Ok(header) => (header, true),
        Err(PopError::Refused { .. }) => (crate::too_large::unknown_header(size), true),
        Err(error) if error.is_transient() => return Err(error.into()),
        Err(_) => (crate::too_large::unknown_header(size), false),
    };
    let account = context.account.id.clone();
    let uidl = listed.uidl.to_owned();
    let stored = context
        .store
        .run(move |store| {
            let stand_in = LocalMessage::stand_in(&header, size);
            store.insert_pop_stand_in(
                &account,
                inbox,
                PopSkip {
                    uidl: &uidl,
                    server_size: size,
                },
                &stand_in.as_new_message(),
            )
        })
        .await?;
    if stored.is_some() {
        counts.new_messages += 1;
    }
    Ok(in_step)
}

/// Downloads a message of the POP3 account that was too large to download by itself (its
/// stand-in `message`) while the server still has it: streamed into a file (at most
/// [`crate::MAX_BY_HAND`]; `control` follows and stops it), checked to be the listed message,
/// then stored durably in place of the stand-in like any download. Then the account's
/// deletion options apply to it as to any downloaded mail. A failure or a cancel leaves the
/// stand-in as it was; a message the server no longer has is [`Error::GoneFromServer`].
pub(crate) async fn download_by_hand<C: Connector>(
    context: &ActorContext<C>,
    message: MessageId,
    control: &TransferControl,
) -> Result<(), Error> {
    let server = context
        .account
        .pop3()
        .cloned()
        .ok_or_else(|| Error::NotPopAccount(context.account.id.to_string()))?;
    let (record, state) = context
        .store
        .read(move |store| Ok((store.pop_record_of(message)?, store.partial_state(message)?)))
        .await?;
    let Some(state) = state else {
        // Downloaded meanwhile.
        return Ok(());
    };
    // The record of mail gone from the server is forgotten.
    let record = record.ok_or(Error::GoneFromServer)?;
    if state.server_size > crate::manual::MAX_BY_HAND {
        return Err(Error::TooLargeToDownload(crate::too_large::megabytes(
            state.server_size,
        )));
    }
    let mut session = context.connector.connect_pop(&context.account).await?;
    let number = session
        .uidl()
        .await
        .map_err(uidl_error)?
        .into_iter()
        .find_map(|(number, uidl)| (uidl == record.uidl).then_some(number))
        .ok_or(Error::GoneFromServer)?;
    let file = retrieve_to_file(
        &mut session,
        &context.store,
        number,
        state.server_size,
        control,
    )
    .await?;
    let now = unix_now();
    let renamed = crate::manual::store_download(&context.store, message, file, Some(now)).await?;
    context.rules.carry_over(&renamed);
    let record = PopRecord {
        downloaded_at: now,
        ..record
    };
    // Nothing stored (the stand-in was deleted here meanwhile, which dismisses the message):
    // the server keeps it.
    let stored = !renamed.is_empty();
    let trash = trash_of(context).await?;
    if stored && deletable(&server, &record, trash, now) {
        session.dele(number).await?;
    }
    session.quit().await?;
    crate::sync::collect_unreferenced_blobs(&context.store).await
}

/// The account's local Trash.
async fn trash_of<C: Connector>(context: &ActorContext<C>) -> Result<MailboxId, Error> {
    let account = context.account.id.clone();
    context
        .store
        .try_run(move |store| {
            mailbox_named(store, &account, "Trash")?.ok_or_else(|| Error::UnknownMailbox {
                account: account.to_string(),
                mailbox: "Trash".to_owned(),
            })
        })
        .await
}

/// `RETR` of message `number` (`size` bytes by `LIST`) streamed into a new download file of
/// the store, never held in memory; `control` gets the progress, and stops it when cancelled.
/// The disk must have room for `size`; a server that sends more than that and
/// [`hermod_store::DOWNLOAD_SPACE_MARGIN`] (its `LIST` lied) is stopped ([`Error::WrongSize`]).
async fn retrieve_to_file<P: PopMaildrop>(
    session: &mut P,
    store: &StoreHandle,
    number: u32,
    size: u64,
    control: &TransferControl,
) -> Result<tempfile::NamedTempFile, Error> {
    let mut file = store.run(move |store| store.download_file(size)).await?;
    let most = size.saturating_add(hermod_store::DOWNLOAD_SPACE_MARGIN);
    let mut done = 0_u64;
    let mut sink = |bytes: &[u8]| -> std::io::Result<()> {
        if control.cancelled() {
            return Err(std::io::Error::other("cancelled"));
        }
        done = done.saturating_add(bytes.len() as u64);
        if done > most {
            return Err(std::io::Error::other("more than listed"));
        }
        file.write_all(bytes)?;
        control.report(TransferProgress {
            done,
            total: size.max(done),
            messages: 0,
        });
        Ok(())
    };
    let result = session
        .retr_into(number, crate::manual::MAX_BY_HAND, &mut sink)
        .await;
    match result {
        Ok(_) => Ok(file),
        Err(_) if control.cancelled() => Err(Error::DownloadCancelled),
        Err(_) if done > most => Err(Error::WrongSize {
            announced: size,
            received: done,
        }),
        Err(PopError::ResponseTooLarge) => Err(Error::TooLargeToDownload(
            crate::too_large::megabytes(crate::manual::MAX_BY_HAND),
        )),
        Err(error) => Err(error.into()),
    }
}

/// Marks (`DELE`) the stored messages the options delete on the server; returns their UIDLs.
async fn mark_deletions<C: Connector>(
    session: &mut C::Pop,
    context: &ActorContext<C>,
    server: &PopServer,
    destinations: Destinations,
    listing: &[(u32, String)],
) -> Result<Vec<String>, Error> {
    let records = pop_records(context).await?;
    let now = unix_now();
    let mut deleted = Vec::new();
    for (number, uidl) in listing {
        let doomed = records
            .get(uidl)
            .is_some_and(|record| deletable(server, record, destinations.trash, now));
        if doomed {
            session.dele(*number).await?;
            deleted.push(uidl.clone());
        }
    }
    Ok(deleted)
}

/// A server without `UIDL` cannot be told which mail Hermod already has.
fn uidl_error(error: PopError) -> Error {
    match error {
        PopError::Refused {
            command: "UIDL", ..
        } => Error::PopWithoutUidl,
        other => other.into(),
    }
}

/// What the store recorded of the account's downloads, by UIDL.
async fn pop_records<C: Connector>(
    context: &ActorContext<C>,
) -> Result<HashMap<String, PopRecord>, Error> {
    let account = context.account.id.clone();
    let records = context
        .store
        .run(move |store| store.pop_records(&account))
        .await?;
    Ok(records
        .into_iter()
        .map(|record| (record.uidl.clone(), record))
        .collect())
}

/// Whether a stored message is to be deleted on the server. Only messages with a record are
/// ever considered, and a record is only written together with the stored message.
fn deletable(server: &PopServer, record: &PopRecord, trash: MailboxId, now: i64) -> bool {
    // Never downloaded: deleting it would lose it.
    if record.is_skipped() {
        return false;
    }
    if !server.leave_on_server {
        return true;
    }
    let deleted_here = record.mailbox.is_none_or(|mailbox| mailbox == trash);
    let expired = server
        .delete_after_days
        .is_some_and(|days| now - record.downloaded_at >= i64::from(days) * SECONDS_PER_DAY);
    (server.delete_when_deleted_locally && deleted_here) || expired
}

/// Stores a downloaded message in the Inbox with its UIDL; false if the UIDL was known.
async fn store_download<C: Connector>(
    context: &ActorContext<C>,
    inbox: MailboxId,
    uidl: &str,
    raw: Vec<u8>,
) -> Result<bool, Error> {
    let account = context.account.id.clone();
    let uidl = uidl.to_owned();
    context
        .store
        .run(move |store| {
            let downloaded_at = unix_now();
            let message = LocalMessage::new(raw, Flags::default(), downloaded_at);
            let origin = PopOrigin {
                uidl: &uidl,
                downloaded_at,
            };
            let stored =
                store.insert_pop_message(&account, inbox, origin, &message.as_new_message())?;
            if let Some(sighting) = hermod_mime::autocrypt_sighting(&message.raw) {
                crate::autocrypt::record_arrival(store, &sighting, downloaded_at)?;
            }
            Ok(stored.is_some())
        })
        .await
}

/// A message for a local mailbox with its index fields.
pub(crate) struct LocalMessage {
    raw: Vec<u8>,
    flags: Flags,
    envelope: Envelope,
    body_text: String,
    has_attachments: bool,
    received_at: i64,
}

impl LocalMessage {
    /// Indexes `raw` like synced IMAP mail (never decrypted text).
    pub(crate) fn new(raw: Vec<u8>, flags: Flags, received_at: i64) -> Self {
        let fields = hermod_mime::index_fields(&raw);
        let envelope = fields.envelope;
        Self {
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
            raw,
            flags,
            received_at,
        }
    }

    pub(crate) fn subject(&self) -> Option<String> {
        self.envelope.subject.clone()
    }

    /// The `Message-ID` as the store indexes it (without angle brackets).
    pub(crate) fn message_id(&self) -> Option<&str> {
        self.envelope.message_id.as_deref()
    }

    /// The stand-in of a message too large to download by itself, from its `header`: not
    /// indexed as a body, and with attachments if the header announces them.
    fn stand_in(header: &[u8], size: u64) -> Self {
        let mut message = Self::new(
            crate::too_large::to_download(header, size),
            Flags::default(),
            unix_now(),
        );
        message.body_text = String::new();
        message.has_attachments = crate::too_large::announces_attachments(header);
        message
    }

    /// The message for the store; listed by its `Date`, else when it arrived here.
    pub(crate) fn as_new_message(&self) -> NewMessage<'_> {
        NewMessage {
            uid: Uid(0),
            flags: self.flags.clone(),
            internal_date: self.envelope.date.unwrap_or(self.received_at),
            envelope: self.envelope.clone(),
            raw: &self.raw,
            body_text: &self.body_text,
            has_attachments: self.has_attachments,
        }
    }
}

// -- local changes of POP3 mail: in the store only --

/// Sets or clears a flag of local mail.
pub(crate) fn set_flag(
    store: &Store,
    message: MessageId,
    flag: &str,
    set: bool,
) -> Result<(), Error> {
    let state = store.message_state(message)?;
    let mut flags = state.flags;
    flags.set(flag, set);
    store.update_flags(state.location.mailbox, state.location.uid, &flags)?;
    Ok(())
}

/// Moves local mail to another local mailbox of its account.
pub(crate) fn move_message(
    store: &mut Store,
    message: MessageId,
    destination: MailboxId,
) -> Result<(), Error> {
    let location = store.message_location(message)?;
    crate::operations::check_mailbox_of(store, &location.account, destination)?;
    if destination != location.mailbox {
        store.move_local_message(message, destination)?;
    }
    Ok(())
}

/// Copies local mail into another local mailbox of its account (a mail rule), with its flags.
pub(crate) fn copy_message(
    store: &mut Store,
    message: MessageId,
    destination: MailboxId,
) -> Result<(), Error> {
    let location = store.message_location(message)?;
    crate::operations::check_mailbox_of(store, &location.account, destination)?;
    if destination == location.mailbox {
        return Ok(());
    }
    let summary = store.message_summary(message)?;
    let raw = store.raw_message(message)?;
    let copy = LocalMessage::new(raw, summary.flags, summary.internal_date);
    store.insert_local_message(destination, &copy.as_new_message())?;
    Ok(())
}

/// Moves local mail to Trash; deletes it for good (bytes included) if it is in there.
pub(crate) fn delete_message(store: &mut Store, message: MessageId) -> Result<(), Error> {
    let location = store.message_location(message)?;
    match MailboxRole::Trash.find(store, &location.account)? {
        Some(trash) if trash.id != location.mailbox => {
            store.move_local_message(message, trash.id)?;
        }
        _ => store.purge_message(message)?,
    }
    Ok(())
}

/// Keeps the mail sent from a POP3 account in its local Sent mailbox, read: one copy for each
/// sent outgoing message, which is removed in the same transaction (so a crash neither loses
/// the copy nor keeps it twice).
pub(crate) async fn keep_sent_copies<C: Connector>(context: &ActorContext<C>) -> Result<(), Error> {
    let account = context.account.id.clone();
    context
        .store
        .try_run(move |store| {
            for entry in store.outgoing_in_state(Some(&account), OutboxState::Sent)? {
                let raw = store.outgoing_raw(entry.id)?;
                keep_sent_copy(store, &account, entry.id, raw)?;
            }
            Ok(())
        })
        .await
}

fn keep_sent_copy(
    store: &mut Store,
    account: &AccountId,
    outgoing: i64,
    raw: Vec<u8>,
) -> Result<(), Error> {
    let sent = crate::outbox::sent_mailbox(store, account)?;
    let message = LocalMessage::new(raw, ["\\Seen"].into_iter().collect(), unix_now());
    store.insert_local_message_for_outgoing(sent.id, &message.as_new_message(), outgoing)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionSecurity;

    fn server(leave_on_server: bool, days: Option<u32>, when_deleted: bool) -> PopServer {
        PopServer {
            host: "pop.example.org".to_owned(),
            port: 995,
            security: ConnectionSecurity::Tls,
            username: "me".to_owned(),
            leave_on_server,
            delete_after_days: days,
            delete_when_deleted_locally: when_deleted,
        }
    }

    fn record(downloaded_at: i64, mailbox: Option<i64>) -> PopRecord {
        PopRecord {
            uidl: "a".to_owned(),
            message: mailbox.map(MessageId),
            downloaded_at,
            mailbox: mailbox.map(MailboxId),
        }
    }

    #[test]
    fn deletion_follows_the_options() {
        let (inbox, trash) = (Some(1), MailboxId(2));
        let now = 100 * SECONDS_PER_DAY;
        let fresh = record(now - 1, inbox);
        let old = record(now - 3 * SECONDS_PER_DAY, inbox);
        let trashed = record(now, Some(2));
        let purged = record(now, None);

        assert!(deletable(&server(false, None, false), &fresh, trash, now));
        let keep = server(true, None, false);
        assert!(
            ![&fresh, &old, &trashed, &purged]
                .iter()
                .any(|record| deletable(&keep, record, trash, now))
        );
        let after_days = server(true, Some(3), false);
        assert!(deletable(&after_days, &old, trash, now));
        assert!(!deletable(&after_days, &fresh, trash, now));
        let when_deleted = server(true, None, true);
        assert!(deletable(&when_deleted, &trashed, trash, now));
        assert!(deletable(&when_deleted, &purged, trash, now));
        assert!(!deletable(&when_deleted, &old, trash, now));
    }
}
