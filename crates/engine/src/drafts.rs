//! Drafts being written: saved durably here at once (bytes in a blob, the rest as fields), and
//! kept in the server's Drafts mailbox by a coalescing [`Operation::SaveDraft`]: while one is
//! queued, saving again queues nothing, and its replay APPENDs the latest state, then deletes
//! the copy it replaces. A sent or discarded draft queues the deletion of its last copy.
//!
//! Drafts of POP3 accounts, and drafts that will be encrypted, stay on this machine: there is
//! no server to keep them on, or keeping the plaintext there would defeat the encryption.

use crate::actor::ActorContext;
use crate::connector::Connector;
use crate::crypto::Protection;
use crate::engine::{Engine, SendOptions};
use crate::error::Error;
use crate::operations::{MailboxRole, Operation, OriginalMark, SAVE_DRAFT, draft_key};
use hermod_core::AccountId;
use hermod_imap::ImapSession;
use hermod_mime::{Draft, Mailbox};
use hermod_store::{Batch, ServerCopy, Store, StoredDraft};
use serde::{Deserialize, Serialize};

/// What a saved draft keeps beside its composed bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DraftFields {
    /// Kept across saves, so every copy on the server is the same message.
    message_id: String,
    /// Bcc addresses (also written into the copy, which only the user's mailbox sees).
    bcc: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original: Option<OriginalMark>,
    scheme: hermod_protocol::ProtectionScheme,
    sign: bool,
    encrypt: bool,
}

/// A draft as last saved, to open it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedDraft {
    pub id: i64,
    pub account: AccountId,
    pub draft: Draft,
    pub options: SendOptions,
    /// Unix seconds of the last save.
    pub saved_at: i64,
}

impl<C: Connector> Engine<C> {
    /// Saves a draft of the account: a new one (`id` None, returns its id) or the next state
    /// of draft `id`. Durable once this returns; the server's Drafts mailbox follows.
    pub async fn save_draft(
        &self,
        account: &AccountId,
        id: Option<i64>,
        mut draft: Draft,
        options: SendOptions,
    ) -> Result<i64, Error> {
        let config = self.account(account)?;
        let Some(sender) = &config.sender else {
            return Err(Error::NotSendingAccount(account.to_string()));
        };
        draft.from = Some(Mailbox {
            name: sender.name.clone(),
            email: sender.email.clone(),
        });
        let message_id = match id {
            Some(id) => self.draft_fields(id).await?.message_id,
            None => new_message_id(&sender.email),
        };
        let fields = DraftFields {
            message_id,
            bcc: draft.bcc.iter().map(|bcc| bcc.email.clone()).collect(),
            original: options
                .original
                .map(|(message, kind)| OriginalMark::new(message, kind, false)),
            scheme: options.protection.scheme,
            sign: options.protection.sign,
            encrypt: options.protection.encrypt,
        };
        let raw = hermod_mime::compose_draft(&draft, &fields.message_id)?;
        let on_server = config.pop3().is_none() && !options.protection.encrypt;
        let saving_account = account.clone();
        let saved = self
            .store
            .try_run(move |store| {
                let blob = store.write_durable_blob(&raw)?;
                let fields = serde_json::to_string(&fields)?;
                store.durably(|store| {
                    let saved = store.put_draft(&saving_account, id, &blob, &fields)?;
                    let queued = store.latest_operation_of(&draft_key(saved.id), SAVE_DRAFT)?;
                    if on_server && queued.is_none() {
                        let batch = store.new_batch()?;
                        Operation::SaveDraft { draft: saved.id }.enqueue(
                            store,
                            &saving_account,
                            batch,
                            0,
                        )?;
                    }
                    Ok::<_, Error>(saved.id)
                })
            })
            .await?;
        if on_server {
            self.replay_soon(account).await?;
        }
        Ok(saved)
    }

    /// The account's drafts, last saved first.
    pub async fn drafts(&self, account: &AccountId) -> Result<Vec<SavedDraft>, Error> {
        let account = account.clone();
        self.store
            .try_run(move |store| {
                store
                    .drafts(&account)?
                    .into_iter()
                    .map(|stored| saved_draft(store, stored))
                    .collect()
            })
            .await
    }

    pub async fn draft(&self, id: i64) -> Result<SavedDraft, Error> {
        self.store
            .try_run(move |store| {
                let stored = store.draft(id)?;
                saved_draft(store, stored)
            })
            .await
    }

    /// Deletes a draft here and (once online) its copy on the server.
    pub async fn discard_draft(&self, id: i64) -> Result<(), Error> {
        let account = self
            .store
            .try_run(move |store| {
                store.durably(|store| {
                    let account = store.draft(id)?.account;
                    let batch = store.new_batch()?;
                    forget(store, id, batch)?;
                    Ok::<_, Error>(account)
                })
            })
            .await?;
        self.replay_soon(&account).await
    }

    async fn draft_fields(&self, id: i64) -> Result<DraftFields, Error> {
        let stored = self.store.run(move |store| store.draft(id)).await?;
        Ok(serde_json::from_str(&stored.fields)?)
    }
}

/// A Message-ID for a new draft: unique enough by time and process, in the sender's domain.
fn new_message_id(sender: &str) -> String {
    let domain = sender
        .rsplit_once('@')
        .map_or("localhost", |(_, domain)| domain);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("draft.{nanos}.{}@{domain}", std::process::id())
}

fn saved_draft(store: &Store, stored: StoredDraft) -> Result<SavedDraft, Error> {
    let fields: DraftFields = serde_json::from_str(&stored.fields)?;
    let raw = store.draft_raw(stored.id)?;
    let draft = hermod_mime::draft_of_sent(&raw, &fields.bcc);
    Ok(SavedDraft {
        id: stored.id,
        account: stored.account,
        draft,
        options: SendOptions {
            original: fields
                .original
                .map(|original| (original.message, original.kind())),
            protection: Protection {
                scheme: fields.scheme,
                sign: fields.sign,
                encrypt: fields.encrypt,
            },
            draft: Some(stored.id),
        },
        saved_at: stored.updated_at,
    })
}

/// Removes a draft that was sent or discarded (inside a transaction): its queued save goes,
/// and its copy on the server is queued for deletion in `batch`.
pub(crate) fn forget(store: &Store, draft: i64, batch: Batch) -> Result<(), Error> {
    let Some(removed) = store.remove_draft(draft)? else {
        return Ok(());
    };
    if let Some(queued) = store.latest_operation_of(&draft_key(draft), SAVE_DRAFT)? {
        store.remove_operation(queued.id)?;
    }
    if let Some(copy) = removed.server_copy {
        delete_copy_later(store, &removed.account, copy, batch)?;
    }
    Ok(())
}

fn delete_copy_later(
    store: &Store,
    account: &AccountId,
    copy: ServerCopy,
    batch: Batch,
) -> Result<(), Error> {
    Operation::DeleteCopy {
        mailbox: copy.mailbox,
        uid: copy.uid,
        uid_validity: copy.uid_validity,
    }
    .enqueue(store, account, batch, 0)?;
    Ok(())
}

/// Replays a queued save: APPENDs the latest state of the draft to Drafts, records the new
/// copy and queues the deletion of the one it replaces. The change stays queued if the draft
/// was saved again meanwhile (the newer state goes next), and is dropped if it was sent or
/// discarded (then the new copy is deleted too).
pub(crate) async fn replay_save<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    draft: i64,
) -> Result<(), Error> {
    let account = context.account.id.clone();
    let loaded = context
        .store
        .try_run(move |store| {
            let stored = match store.draft(draft) {
                Ok(stored) => stored,
                Err(hermod_store::Error::UnknownDraft(_)) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let mailbox = MailboxRole::Drafts
                .find(store, &account)?
                .ok_or_else(|| Error::NoDraftsMailbox(account.to_string()))?;
            let uid_validity = store.sync_state(mailbox.id)?.uid_validity;
            Ok(Some((
                stored.revision,
                mailbox,
                uid_validity,
                store.draft_raw(draft)?,
            )))
        })
        .await?;
    let Some((revision, mailbox, uid_validity, raw)) = loaded else {
        return drop_save(context, draft).await;
    };
    let flags = ["\\Draft".to_owned(), "\\Seen".to_owned()];
    let uid = session.append(&mailbox.name, &flags, &raw).await?;
    let copy = uid.map(|uid| ServerCopy {
        mailbox: mailbox.id,
        uid,
        uid_validity,
    });
    let account = context.account.id.clone();
    context
        .store
        .try_run(move |store| record_copy(store, &account, draft, revision, copy))
        .await?;
    Ok(())
}

/// Records the copy of `revision` just made (in one transaction).
fn record_copy(
    store: &Store,
    account: &AccountId,
    draft: i64,
    revision: i64,
    copy: Option<ServerCopy>,
) -> Result<(), Error> {
    store.atomically(|store| {
        let batch = store.new_batch()?;
        let current = match store.draft(draft) {
            Ok(current) => current,
            Err(hermod_store::Error::UnknownDraft(_)) => {
                // Sent or discarded while the copy was made: it goes too.
                if let Some(copy) = copy {
                    delete_copy_later(store, account, copy, batch)?;
                }
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        store.record_draft_copy(draft, revision, copy)?;
        if let Some(old) = current.server_copy
            && Some(old) != copy
        {
            delete_copy_later(store, account, old, batch)?;
        }
        if current.revision == revision
            && let Some(queued) = store.latest_operation_of(&draft_key(draft), SAVE_DRAFT)?
        {
            store.remove_operation(queued.id)?;
        }
        Ok::<_, Error>(())
    })
}

/// Drops the queued save of a draft that is gone.
async fn drop_save<C: Connector>(context: &ActorContext<C>, draft: i64) -> Result<(), Error> {
    context
        .store
        .run(move |store| {
            if let Some(queued) = store.latest_operation_of(&draft_key(draft), SAVE_DRAFT)? {
                store.remove_operation(queued.id)?;
            }
            Ok(())
        })
        .await
}
