//! Drafts being written: saved durably here at once (bytes in a blob, the rest as fields), and
//! kept in the server's Drafts mailbox by a coalescing [`Operation::SaveDraft`]: while one is
//! queued, saving again queues nothing, and its replay APPENDs the latest state, then deletes
//! the copy it replaces. A sent or discarded draft queues the deletion of its last copy.
//!
//! A draft is sealed whenever the account has an own key or certificate of the draft's scheme,
//! whether or not the message will be encrypted when it is sent ([`draft_sealing`]):
//! encrypted to that own key only (no passphrase needed), wrapped like encrypted mail under a
//! header that names only the sender ([`hermod_mime::compose_sealed_draft`]). Only the sealed
//! bytes are stored here and appended to Drafts, like Thunderbird's encrypted drafts; opening
//! it again decrypts it, which may ask for the passphrase. Sign and Encrypt, as the user set
//! them, are kept here beside the bytes ([`DraftFields`]), not in the message. Without an own
//! key, a draft is kept in plaintext, even one that will be encrypted when sent; one that
//! quotes encrypted mail is then not saved at all. A draft that is neither is kept in plaintext
//! too when its own key cannot seal it. Drafts of POP3 accounts stay on this machine: there is
//! no server to keep them on.

use crate::actor::ActorContext;
use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::crypto::Protection;
use crate::engine::{Engine, SendOptions};
use crate::error::Error;
use crate::operations::{MailboxRole, Operation, OriginalMark, SAVE_DRAFT, draft_key};
use hermod_core::{AccountId, MessageId};
use hermod_gpg::{CryptoBackend, EncryptRequest, Fingerprint, PassphrasePrompt};
use hermod_imap::ImapSession;
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::{
    DraftSigned, DraftSummary, EncryptionChoice, OBSCURED_SUBJECT, ProtectionScheme,
};
use hermod_store::{Batch, ServerCopy, Store, StoredDraft};
use serde::{Deserialize, Serialize};

/// How many server copies the Drafts list looks at.
const SERVER_DRAFTS: usize = 500;

/// What a saved draft keeps beside its composed bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
struct DraftFields {
    /// Kept across saves, so every copy on the server is the same message.
    message_id: String,
    /// Bcc addresses (also written into the copy, which only the user's mailbox sees); empty
    /// for a sealed draft, whose Bcc is inside the encryption only.
    bcc: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original: Option<OriginalMark>,
    scheme: ProtectionScheme,
    sign: bool,
    encrypt: bool,
    /// It answers or forwards encrypted mail: sealed even with encryption off.
    #[serde(default)]
    original_encrypted: bool,
    /// It was taken over from the server as an encrypted message: sealed on every save, never
    /// kept in plaintext, even if the own key is gone or unusable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    from_encrypted: bool,
    /// Whether the user turned encryption off ([`SendOptions::unencrypted_chosen`]).
    #[serde(default, skip_serializing_if = "EncryptionChoice::is_automatic")]
    encryption_choice: EncryptionChoice,
    /// Which signature block of the text is the user's own ([`SendOptions::signature`]):
    /// a delimiter number at most, kept beside the sealed bytes too. Missing in drafts saved
    /// before it was kept: then it is looked for in the text.
    #[serde(default, skip_serializing_if = "DraftSigned::is_in_text")]
    signature: DraftSigned,
    /// Whether the bytes were sealed when saved ([`draft_sealing`]). Missing in drafts saved
    /// before drafts were sealed whenever possible: those were sealed if they were to be
    /// encrypted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kept_sealed: Option<bool>,
    /// What the Drafts list shows of a sealed draft that is not to be encrypted when sent
    /// (its text would be on this computer anyway); `None` for every other draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    listed: Option<ListedDraft>,
}

impl DraftFields {
    /// The bytes are encrypted to the sender ([`Engine::save_draft`]).
    fn sealed(&self) -> bool {
        self.kept_sealed
            .unwrap_or(self.encrypt || self.original_encrypted || self.from_encrypted)
    }

    /// The message is to be encrypted, or quotes encrypted mail: its text must never be kept
    /// in plaintext.
    fn secret(&self) -> bool {
        self.encrypt || self.original_encrypted || self.from_encrypted
    }
}

/// The Drafts list's line of a draft whose bytes are sealed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ListedDraft {
    subject: String,
    to: String,
    has_attachments: bool,
}

impl ListedDraft {
    fn of(draft: &Draft) -> Self {
        Self {
            subject: draft.subject.clone(),
            to: hermod_mime::format_mailboxes(&draft.to),
            has_attachments: !draft.attachments.is_empty(),
        }
    }
}

/// How a draft is kept: sealed to this own key, or in plaintext.
enum DraftSealing {
    Sealed(Fingerprint),
    Plaintext,
}

/// How a draft with `fields` is kept, given the own key of its scheme (`own_key`, from
/// [`Engine::own_key`]). The rule: sealed whenever there is an own key, whether or not
/// the message is encrypted when sent; without one in plaintext. A draft that quotes
/// encrypted mail, or was taken over from the server encrypted, is never kept in plaintext
/// (without an own key it is not saved at all), and one to be encrypted not when its own key
/// exists but fails (several keys, a configured one missing, gpg failing).
fn draft_sealing(
    fields: &DraftFields,
    own_key: Result<hermod_gpg::Key, Error>,
) -> Result<DraftSealing, Error> {
    match own_key {
        Ok(key) => Ok(DraftSealing::Sealed(Fingerprint::parse(&key.fingerprint)?)),
        Err(Error::NoOwnKey(_) | Error::NoCrypto(_))
            if !fields.original_encrypted && !fields.from_encrypted =>
        {
            Ok(DraftSealing::Plaintext)
        }
        Err(error) if fields.secret() => Err(error),
        Err(_) => Ok(DraftSealing::Plaintext),
    }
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
    /// It answers or forwards encrypted mail (its quote and subject came from the plaintext):
    /// it is kept sealed whatever the toggle says, and sending it unencrypted deserves a
    /// warning.
    pub original_encrypted: bool,
}

/// A draft to store: its bytes and fields, and for one taken over from the server, the copy
/// there it already is.
struct NewState {
    raw: Vec<u8>,
    fields: DraftFields,
    adopted: Option<ServerCopy>,
}

impl<C: Connector> Engine<C> {
    /// Saves a draft of the account: a new one (`id` None, returns its id) or the next state
    /// of draft `id`. Durable once this returns; the server's Drafts mailbox follows. With
    /// encryption chosen, the draft is sealed (encrypted to the sender's own key) or, if that
    /// fails, not saved at all: its plaintext never reaches the disk or the server.
    pub async fn save_draft(
        &self,
        account: &AccountId,
        id: Option<i64>,
        mut draft: Draft,
        options: SendOptions,
    ) -> Result<i64, Error> {
        let config = self.account(account)?;
        let sender = sender_mailbox(&config)?;
        // The identity the draft is from (one of the account's, else its default) is kept.
        let chosen = draft.from.as_ref().map(|from| from.email.clone());
        draft.from = Some(
            self.sending_identity(&config, chosen.as_deref())
                .map_or_else(
                    || sender.clone(),
                    |identity| Mailbox {
                        name: identity.name,
                        email: identity.email,
                    },
                ),
        );
        let (message_id, from_encrypted) = match id {
            Some(id) => {
                let kept = self.draft_fields(id).await?;
                (kept.message_id, kept.from_encrypted)
            }
            None => (new_message_id(&sender.email), false),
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
            original_encrypted: self
                .is_encrypted(options.original.map(|(message, _)| message))
                .await,
            from_encrypted,
            encryption_choice: EncryptionChoice::of(options.unencrypted_chosen),
            signature: kept_signature(options.signature),
            kept_sealed: None,
            listed: None,
        };
        let state = self.draft_state(&config, &draft, fields).await?;
        self.store_draft(&config, id, state).await
    }

    /// The bytes and fields to store for `draft`: sealed if the account has an own key
    /// ([`draft_sealing`]).
    async fn draft_state(
        &self,
        config: &AccountConfig,
        draft: &Draft,
        mut fields: DraftFields,
    ) -> Result<NewState, Error> {
        let raw = hermod_mime::compose_draft(draft, &fields.message_id)?;
        let own_key = self.own_key(config, fields.scheme).await;
        let sealed = match draft_sealing(&fields, own_key)? {
            DraftSealing::Sealed(own) => match self.seal(config, &fields, own, &raw).await {
                Ok(sealed) => Some(sealed),
                // Sealing is "if possible" for text that may be kept in plaintext: an own key
                // that cannot encrypt (a signing-only key, an expired certificate) must not
                // keep such a draft from being saved at all.
                Err(_) if !fields.secret() => None,
                Err(error) => return Err(error),
            },
            DraftSealing::Plaintext => None,
        };
        fields.kept_sealed = Some(sealed.is_some());
        let raw = match sealed {
            Some(sealed) => {
                fields.bcc.clear();
                fields.listed = (!fields.secret()).then(|| ListedDraft::of(draft));
                sealed
            }
            None => raw,
        };
        Ok(NewState {
            raw,
            fields,
            adopted: None,
        })
    }

    /// Whether `message` is encrypted mail; unreadable counts as encrypted, to be safe.
    async fn is_encrypted(&self, message: Option<MessageId>) -> bool {
        let Some(message) = message else {
            return false;
        };
        match self.raw_message(message).await {
            Ok(raw) => hermod_mime::security_structure(&raw).wrapped.is_some(),
            Err(_) => true,
        }
    }

    /// `raw`, the draft with `fields`, encrypted to the sender's own key or certificate `own`
    /// of its scheme, as a message.
    async fn seal(
        &self,
        config: &AccountConfig,
        fields: &DraftFields,
        own: Fingerprint,
        raw: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let (scheme, message_id) = (fields.scheme, fields.message_id.as_str());
        let sender = sender_mailbox(config)?;
        let backend = self.scheme_backend(scheme, Some(config))?;
        let request = EncryptRequest {
            recipients: vec![own],
            hidden_recipients: Vec::new(),
            encrypt_to_self: None,
            signer: None,
            // Encrypting to a public key needs no passphrase.
            prompt: PassphrasePrompt::Never,
        };
        let ciphertext = backend.encrypt(raw, &request).await?;
        let body = match scheme {
            ProtectionScheme::OpenPgp => hermod_mime::encrypted_body(&ciphertext),
            ProtectionScheme::Smime => hermod_mime::smime_enveloped_body(&ciphertext),
        };
        Ok(hermod_mime::compose_sealed_draft(
            &sender, message_id, &body,
        ))
    }

    /// Stores the next state of draft `id` (or a new draft) and queues its copy on the server.
    async fn store_draft(
        &self,
        config: &AccountConfig,
        id: Option<i64>,
        state: NewState,
    ) -> Result<i64, Error> {
        let on_server = config.pop3().is_none() && state.adopted.is_none();
        let sealed = state.fields.sealed();
        let account = config.id.clone();
        let saved = self
            .store
            .try_run(move |store| {
                let blob = store.write_durable_blob(&state.raw)?;
                let fields = serde_json::to_string(&state.fields)?;
                let saved = store.durably(|store| {
                    let saved = store.put_draft(&account, id, &blob, &fields)?;
                    if let Some(copy) = state.adopted {
                        store.record_draft_copy(saved.id, saved.revision, Some(copy))?;
                    }
                    let queued = store.latest_operation_of(&draft_key(saved.id), SAVE_DRAFT)?;
                    if on_server && queued.is_none() {
                        let batch = store.new_batch()?;
                        Operation::SaveDraft { draft: saved.id }
                            .enqueue(store, &account, batch, 0)?;
                    }
                    Ok::<_, Error>(saved.id)
                })?;
                // A plaintext state saved before encryption was chosen goes at once, from the blobs
                // and from the WAL (the database overwrites what it deletes).
                if sealed {
                    store.gc_blobs()?;
                    store.scrub_wal()?;
                }
                Ok::<_, Error>(saved)
            })
            .await?;
        if on_server {
            self.replay_soon(&config.id).await?;
        }
        Ok(saved)
    }

    /// The Drafts mailbox of the account: its saved drafts, last saved first, then the copies
    /// on the server that none of them owns (saved by another client). Nothing is decrypted:
    /// a sealed draft shows no subject or recipients.
    pub async fn drafts(&self, account: &AccountId) -> Result<Vec<DraftSummary>, Error> {
        let account = account.clone();
        self.store
            .try_run(move |store| {
                let mut owned = Vec::new();
                let mut summaries = Vec::new();
                for stored in store.drafts(&account)? {
                    let fields: DraftFields = serde_json::from_str(&stored.fields)?;
                    let raw = store.draft_raw(stored.id)?;
                    owned.push(fields.message_id.clone());
                    summaries.push(saved_summary(&stored, &fields, &raw));
                }
                if let Some(mailbox) = MailboxRole::Drafts.find(store, &account)? {
                    let copies = store.list_messages(mailbox.id, 0, SERVER_DRAFTS)?;
                    summaries.extend(
                        copies
                            .into_iter()
                            .filter(|copy| {
                                copy.envelope
                                    .message_id
                                    .as_ref()
                                    .is_none_or(|id| !owned.contains(id))
                            })
                            .map(|copy| server_summary(&copy)),
                    );
                }
                Ok(summaries)
            })
            .await
    }

    /// The saved draft `id`, decrypted if it is sealed (gpg or gpgsm may ask for the
    /// passphrase: the user is opening it).
    pub async fn draft(&self, id: i64) -> Result<SavedDraft, Error> {
        let (stored, raw) = self
            .store
            .run(move |store| Ok((store.draft(id)?, store.draft_raw(id)?)))
            .await?;
        let fields: DraftFields = serde_json::from_str(&stored.fields)?;
        if !fields.sealed() {
            return Ok(saved_draft(stored, &fields, &raw));
        }
        let config = self.account(&stored.account)?;
        let content = self.unseal(&config, &raw).await?;
        let mut saved = saved_draft(stored, &fields, &content);
        fill_from_outside(&mut saved.draft, &raw);
        Ok(saved)
    }

    /// The content of a sealed draft (or of an encrypted copy on the server).
    async fn unseal(&self, config: &AccountConfig, raw: &[u8]) -> Result<Vec<u8>, Error> {
        let Some(wrapped) = hermod_mime::security_structure(raw).wrapped else {
            return Ok(raw.to_vec());
        };
        let backend = self.scheme_backend(wrapped.kind.scheme(), Some(config))?;
        let decrypted = backend
            .decrypt(&wrapped.data, PassphrasePrompt::Allow)
            .await?;
        Ok(decrypted.plaintext)
    }

    /// Whether `message` is a copy in its account's Drafts mailbox, which opens for writing
    /// rather than reading: Some with the saved draft that owns it (None inside: none does,
    /// opening takes it over, see [`Self::adopt_draft`]).
    pub async fn draft_of_message(&self, message: MessageId) -> Result<Option<Option<i64>>, Error> {
        let found = self
            .store
            .try_run(move |store| {
                let location = store.message_location(message)?;
                let drafts = MailboxRole::Drafts.find(store, &location.account)?;
                if drafts.is_none_or(|drafts| drafts.id != location.mailbox) {
                    return Ok(None);
                }
                let message_id = store.message_summary(message)?.envelope.message_id;
                Ok::<_, Error>(Some((location.account, message_id)))
            })
            .await?;
        let Some((account, message_id)) = found else {
            return Ok(None);
        };
        let owner = match message_id {
            Some(message_id) => self.draft_owning(&account, &message_id).await?,
            None => None,
        };
        Ok(Some(owner))
    }

    /// Takes over a copy in the Drafts mailbox that no saved draft owns (left there by another
    /// client) as a saved draft with the same bytes: an encrypted copy counts as sealed. The
    /// copy stays until the draft is saved again, sent or discarded, which replace or delete
    /// it. Returns the saved draft.
    pub async fn adopt_draft(&self, message: MessageId) -> Result<i64, Error> {
        let raw = self.raw_message(message).await?;
        let state = self
            .store
            .run(move |store| store.message_state(message))
            .await?;
        let config = self.account(&state.location.account)?;
        let account = config.id.clone();
        let drafts = self
            .store
            .try_run(move |store| MailboxRole::Drafts.find(store, &account))
            .await?;
        if drafts.is_none_or(|drafts| drafts.id != state.location.mailbox) {
            return Err(Error::NotADraft(message));
        }
        let scheme = hermod_mime::security_structure(&raw)
            .wrapped
            .map(|wrapped| wrapped.kind.scheme());
        let message_id = match hermod_mime::envelope_of(&raw).message_id {
            Some(message_id) => message_id,
            None => new_message_id(&sender_mailbox(&config)?.email),
        };
        // Taken over already (opened twice before the list reloaded): that draft, not a second
        // one that would replace the same copy.
        if let Some(owner) = self.draft_owning(&config.id, &message_id).await? {
            return Ok(owner);
        }
        let bcc = match scheme {
            Some(_) => Vec::new(),
            None => hermod_mime::draft_of_sent(&raw, &[])
                .bcc
                .into_iter()
                .map(|bcc| bcc.email)
                .collect(),
        };
        let fields = DraftFields {
            message_id,
            bcc,
            original: None,
            scheme: scheme.unwrap_or_default(),
            sign: false,
            encrypt: scheme.is_some(),
            original_encrypted: false,
            from_encrypted: scheme.is_some(),
            encryption_choice: EncryptionChoice::Automatic,
            signature: DraftSigned::InText,
            kept_sealed: Some(scheme.is_some()),
            listed: None,
        };
        let adopted = ServerCopy {
            mailbox: state.location.mailbox,
            uid: state.location.uid,
            uid_validity: state.uid_validity,
        };
        let new_state = NewState {
            raw,
            fields,
            adopted: Some(adopted),
        };
        self.store_draft(&config, None, new_state).await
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

    /// The saved draft of the account whose copies carry `message_id`.
    async fn draft_owning(
        &self,
        account: &AccountId,
        message_id: &str,
    ) -> Result<Option<i64>, Error> {
        let account = account.clone();
        let message_id = message_id.to_owned();
        self.store
            .try_run(move |store| {
                for stored in store.drafts(&account)? {
                    let fields: DraftFields = serde_json::from_str(&stored.fields)?;
                    if fields.message_id == message_id {
                        return Ok(Some(stored.id));
                    }
                }
                Ok::<_, Error>(None)
            })
            .await
    }

    /// Whether saved draft `id` is kept sealed (encrypted to the sender's own key).
    pub async fn draft_sealed(&self, id: i64) -> Result<bool, Error> {
        Ok(self.draft_fields(id).await?.sealed())
    }

    async fn draft_fields(&self, id: i64) -> Result<DraftFields, Error> {
        let stored = self.store.run(move |store| store.draft(id)).await?;
        Ok(serde_json::from_str(&stored.fields)?)
    }
}

/// The sender of the account's mail.
fn sender_mailbox(config: &AccountConfig) -> Result<Mailbox, Error> {
    let sender = config
        .sender
        .as_ref()
        .ok_or_else(|| Error::NotSendingAccount(config.id.to_string()))?;
    Ok(Mailbox {
        name: sender.name.clone(),
        email: sender.email.clone(),
    })
}

/// A Message-ID for a new draft: a random UUID, which tells nothing of when or where it was
/// made, in the sender's domain.
fn new_message_id(sender: &str) -> String {
    let domain = sender
        .rsplit_once('@')
        .map_or("localhost", |(_, domain)| domain);
    format!("{}@{domain}", uuid::Uuid::new_v4().simple())
}

/// What a saved draft keeps of where its signature is known from: a fresh answer is no longer
/// fresh once saved, so its signature is looked for in the text then.
fn kept_signature(signature: DraftSigned) -> DraftSigned {
    match signature {
        DraftSigned::AsAnswer => DraftSigned::InText,
        kept => kept,
    }
}

/// `raw` is the content: decrypted if the draft is sealed.
fn saved_draft(stored: StoredDraft, fields: &DraftFields, raw: &[u8]) -> SavedDraft {
    SavedDraft {
        id: stored.id,
        account: stored.account,
        draft: hermod_mime::draft_of_sent(raw, &fields.bcc),
        options: SendOptions {
            original: fields
                .original
                .as_ref()
                .map(|original| (original.message, original.kind())),
            protection: Protection {
                scheme: fields.scheme,
                sign: fields.sign,
                encrypt: fields.encrypt,
            },
            draft: Some(stored.id),
            unencrypted_chosen: !fields.encryption_choice.is_automatic(),
            signature: fields.signature,
        },
        saved_at: stored.updated_at,
        original_encrypted: fields.original_encrypted,
    }
}

/// Fields an encrypted draft of another client keeps outside its encrypted part (Thunderbird
/// encrypts only the body): taken from the outer header where the inside has none. Hermod's
/// own sealed drafts have none outside, and an obscured subject is no subject.
fn fill_from_outside(draft: &mut Draft, sealed: &[u8]) {
    let outside = hermod_mime::draft_of_sent(sealed, &[]);
    if draft.to.is_empty() && draft.cc.is_empty() {
        draft.to = outside.to;
        draft.cc = outside.cc;
    }
    if draft.bcc.is_empty() {
        draft.bcc = outside.bcc;
    }
    if draft.subject.is_empty() && outside.subject != OBSCURED_SUBJECT {
        draft.subject = outside.subject;
    }
    if draft.in_reply_to.is_none() && draft.references.is_empty() {
        draft.in_reply_to = outside.in_reply_to;
        draft.references = outside.references;
    }
}

/// Whether removing the copy `message` takes plaintext of a draft out of the store: the copy
/// is not sealed, and no saved draft of `account` with its Message-ID is plaintext any more
/// (it was sealed, sent or discarded). Then its words must leave the search index too; while
/// the draft is plaintext, its newer copy has them anyway.
pub(crate) fn leaves_plaintext(
    store: &Store,
    account: &AccountId,
    message: MessageId,
) -> Result<bool, Error> {
    let envelope = store.message_summary(message)?.envelope;
    if envelope.subject.as_deref() == Some(OBSCURED_SUBJECT) {
        return Ok(false);
    }
    for stored in store.drafts(account)? {
        let fields: DraftFields = serde_json::from_str(&stored.fields)?;
        if !fields.sealed() && envelope.message_id.as_ref() == Some(&fields.message_id) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A saved draft in the list; a sealed one is not opened for it.
fn saved_summary(stored: &StoredDraft, fields: &DraftFields, raw: &[u8]) -> DraftSummary {
    let mut summary = DraftSummary {
        draft: Some(stored.id),
        message: None,
        subject: None,
        to: String::new(),
        date: stored.updated_at,
        encrypted: fields.sealed(),
        has_attachments: false,
    };
    let listed = if fields.sealed() {
        fields.listed.clone()
    } else {
        Some(ListedDraft::of(&hermod_mime::draft_of_sent(
            raw,
            &fields.bcc,
        )))
    };
    if let Some(listed) = listed {
        summary.subject = Some(listed.subject);
        summary.to = listed.to;
        summary.has_attachments = listed.has_attachments;
    }
    summary
}

/// A copy in the Drafts mailbox that no saved draft owns.
fn server_summary(copy: &hermod_store::MessageSummary) -> DraftSummary {
    let encrypted = copy.envelope.subject.as_deref() == Some(OBSCURED_SUBJECT);
    DraftSummary {
        draft: None,
        message: Some(copy.id.0),
        subject: copy.envelope.subject.clone().filter(|_| !encrypted),
        to: copy.envelope.to.clone().unwrap_or_default(),
        date: copy.envelope.date.unwrap_or(copy.internal_date),
        encrypted,
        has_attachments: copy.has_attachments,
    }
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

/// A saved draft as its replay needs it.
struct DraftToSave {
    revision: i64,
    mailbox: hermod_store::StoredMailbox,
    raw: Vec<u8>,
    message_id: String,
    /// The copy on the server it replaces (its deletion is queued once the new one is there).
    previous: Option<ServerCopy>,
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
            let mut mailbox = MailboxRole::Drafts
                .find(store, &account)?
                .ok_or_else(|| Error::NoDraftsMailbox(account.to_string()))?;
            mailbox.name = crate::folders::server_name(store, &account, &mailbox.name)?;
            let fields: DraftFields = serde_json::from_str(&stored.fields)?;
            Ok::<_, Error>(Some(DraftToSave {
                revision: stored.revision,
                mailbox,
                raw: store.draft_raw(draft)?,
                message_id: fields.message_id,
                previous: stored.server_copy,
            }))
        })
        .await?;
    let Some(loaded) = loaded else {
        return drop_save(context, draft).await;
    };
    // The UIDVALIDITY before the APPEND, from the server (the store has none before the first
    // sync): a UID is deleted only while it is still the mailbox's, and it never comes back, so
    // the mailbox was not renumbered since then and the UID is still this copy's.
    let status = session.select(&loaded.mailbox.name).await?;
    let flags = ["\\Draft".to_owned(), "\\Seen".to_owned()];
    let uid = session
        .append(&loaded.mailbox.name, &flags, &loaded.raw)
        .await?;
    let copy = uid.map(|uid| ServerCopy {
        mailbox: loaded.mailbox.id,
        uid,
        uid_validity: status.uid_validity,
    });
    let account = context.account.id.clone();
    let revision = loaded.revision;
    context
        .store
        .try_run(move |store| record_copy(store, &account, draft, revision, copy))
        .await?;
    match copy {
        Some(copy) => remove_strays(session, context, &loaded, copy).await,
        None => Ok(()),
    }
}

/// Deletes the copies of the draft an earlier APPEND left behind: when the connection broke
/// before its answer came, the server had stored the copy all the same, and the retry stored
/// another. Only byte-identical copies go, besides the new one (`kept`) and the replaced one
/// (already queued for deletion): another client may keep its own edit of the same draft
/// under the same Message-ID (an adopted draft keeps the other client's), and the server's
/// search may match loosely. A copy of an earlier state whose answer was lost stays: one copy
/// too many is better than losing someone's edit. Nothing goes if the mailbox was renumbered
/// since the APPEND: `kept` no longer names the new copy then.
async fn remove_strays<C: Connector>(
    session: &mut C::Session,
    context: &ActorContext<C>,
    saved: &DraftToSave,
    kept: ServerCopy,
) -> Result<(), Error> {
    let uid_validity = session.select(&saved.mailbox.name).await?.uid_validity;
    if uid_validity.is_none() || uid_validity != kept.uid_validity {
        return Ok(());
    }
    let mailbox = saved.mailbox.id;
    let replaced = saved
        .previous
        .filter(|copy| copy.mailbox == mailbox && copy.uid_validity == uid_validity)
        .map(|copy| copy.uid);
    let found = match session
        .search_message_id(&format!("<{}>", saved.message_id))
        .await
    {
        Ok(found) => found,
        // Adopted from another client with a Message-ID that cannot be searched for: this
        // engine's APPENDs of it cannot be told apart, so none is deleted.
        Err(hermod_imap::ImapError::InvalidSearchText(_)) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let candidates: Vec<hermod_imap::Uid> = found
        .into_iter()
        .filter(|uid| *uid != kept.uid && Some(*uid) != replaced)
        .collect();
    let strays: Vec<ServerCopy> = identical_copies(session, &candidates, &saved.raw)
        .await?
        .into_iter()
        .map(|uid| ServerCopy {
            mailbox,
            uid,
            uid_validity,
        })
        .collect();
    if strays.is_empty() {
        return Ok(());
    }
    let account = context.account.id.clone();
    context
        .store
        .try_run(move |store| {
            store.atomically(|store| {
                let batch = store.new_batch()?;
                for stray in strays {
                    delete_copy_later(store, &account, stray, batch)?;
                }
                Ok::<_, Error>(())
            })
        })
        .await
}

/// Those of `candidates` in the selected mailbox whose bytes are exactly `raw`: sizes first,
/// so only copies that may match are downloaded.
async fn identical_copies(
    session: &mut impl ImapSession,
    candidates: &[hermod_imap::Uid],
    raw: &[u8],
) -> Result<Vec<hermod_imap::Uid>, Error> {
    let Some(set) = hermod_imap::UidSet::from_uids(candidates) else {
        return Ok(Vec::new());
    };
    let same_size: Vec<hermod_imap::Uid> = session
        .fetch_sizes(&set)
        .await?
        .into_iter()
        .filter(|size| usize::try_from(size.size).is_ok_and(|size| size == raw.len()))
        .map(|size| size.uid)
        .collect();
    let Some(set) = hermod_imap::UidSet::from_uids(&same_size) else {
        return Ok(Vec::new());
    };
    Ok(session
        .fetch_raw(&set, usize::MAX)
        .await?
        .into_iter()
        .filter(|message| message.bytes == raw && same_size.contains(&message.uid))
        .map(|message| message.uid)
        .collect())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(encrypt: bool, original_encrypted: bool) -> DraftFields {
        let json = format!(
            r#"{{"message_id":"d@example.org","bcc":[],"scheme":"openpgp","sign":false,"encrypt":{encrypt},"original_encrypted":{original_encrypted}}}"#
        );
        serde_json::from_str(&json).expect("fields")
    }

    /// Without an own key a draft is kept in plaintext, even one to be encrypted, unless it
    /// quotes encrypted mail; a key that exists but fails never lets secret text through.
    #[test]
    fn a_draft_without_an_own_key_is_kept_in_plaintext_unless_it_quotes_encrypted_mail() {
        let none = || Err(Error::NoOwnKey("no key".to_owned()));
        let plaintext =
            |result: Result<DraftSealing, Error>| matches!(result, Ok(DraftSealing::Plaintext));
        assert!(plaintext(draft_sealing(&fields(true, false), none())));
        assert!(plaintext(draft_sealing(&fields(false, false), none())));
        assert!(draft_sealing(&fields(false, true), none()).is_err());
        let several = || Err(Error::OwnKey("several keys".to_owned()));
        assert!(draft_sealing(&fields(true, false), several()).is_err());
        assert!(plaintext(draft_sealing(&fields(false, false), several())));
    }

    /// Drafts saved before the signature block was kept still load: their signature is
    /// looked for in the text. A kept one goes into the fields and back.
    #[test]
    fn draft_fields_without_the_signature_still_load() {
        let old = r#"{"message_id":"draft.1@example.org","bcc":[],"scheme":"openpgp","sign":false,"encrypt":true,"original_encrypted":false}"#;
        let fields: DraftFields = serde_json::from_str(old).expect("old fields");
        assert_eq!(fields.signature, DraftSigned::InText);
        assert!(fields.sealed());
        let written = serde_json::to_string(&fields).expect("write");
        assert!(!written.contains("signature"), "{written}");
        let kept = DraftFields {
            signature: DraftSigned::OwnBlock(1),
            ..fields
        };
        let written = serde_json::to_string(&kept).expect("write");
        assert!(
            written.contains(r#""signature":{"own-block":1}"#),
            "{written}"
        );
        assert_eq!(
            serde_json::from_str::<DraftFields>(&written).expect("read"),
            kept
        );
        assert_eq!(kept_signature(DraftSigned::AsAnswer), DraftSigned::InText);
        assert_eq!(kept_signature(DraftSigned::Unsigned), DraftSigned::Unsigned);
    }

    /// A new draft's Message-ID is random, in the sender's domain (`localhost` without one).
    #[test]
    fn a_new_message_id_is_random_in_the_senders_domain() {
        let id = new_message_id("eve@example.org");
        let (local, domain) = id.split_once('@').expect("an @");
        assert_eq!(domain, "example.org");
        assert_eq!(local.len(), 32, "{id}");
        assert!(local.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
        assert_ne!(new_message_id("eve@example.org"), id);
        assert!(new_message_id("eve").ends_with("@localhost"));
    }
}
