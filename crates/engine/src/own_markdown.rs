//! The user's own Markdown, shown formatted in the reader.
//!
//! Hermod's compose text is Markdown, sent as it is as `text/plain` and marked as Markdown
//! ([`hermod_mime::markdown_source`]). The reader renders it only when it is the user's own,
//! and a forged `From` alone cannot turn that on:
//! - the message has one `From` address, one of the account's own (its identities, its sender,
//!   a login that is an address), and
//! - it is in the account's Sent or Drafts mailbox, where only the user's own clients put mail,
//!   or, elsewhere (a mail to oneself in the Inbox), the Sent mailbox holds a copy stored with
//!   the same `Message-ID` and the very same Markdown, received about the same time: someone
//!   who forges the address and copies a `Message-ID` still cannot get other text rendered.
//!
//! Everything else keeps showing as text. The rendering itself is no less safe for hostile
//! input: the converter compose uses (raw HTML stays text), then the sanitiser, the remote
//! image placeholders and the link routing of HTML mail, in the same script-less sandbox.

use hermod_core::{MailboxId, MessageId};

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::operations::MailboxRole;

/// The most copies in Sent with one `Message-ID` compared.
const MAX_COPIES: usize = 4;
/// How far apart (seconds) a message and its copy in Sent arrived at most: the copy is looked
/// for among the Sent mail of that time only, not in all of Sent on every read.
const COPY_WINDOW: i64 = 30 * 24 * 60 * 60;

/// Where a shown message is and who it says sent it.
pub(crate) struct MarkdownOrigin<'a> {
    pub(crate) message: MessageId,
    pub(crate) account: Option<&'a AccountConfig>,
    /// The mailbox it is listed in (where a pending move puts it).
    pub(crate) mailbox: MailboxId,
    /// The outer `From` addresses.
    pub(crate) senders: &'a [String],
}

impl<C: Connector> Engine<C> {
    /// Shows the Markdown of `shown` formatted, in place of any HTML, when it is the user's
    /// own (see the module docs); whether it does. Its text stays the Markdown source.
    pub(crate) async fn show_own_markdown(
        &self,
        shown: &mut hermod_mime::DisplayMessage,
        origin: MarkdownOrigin<'_>,
    ) -> Result<bool, Error> {
        let Some(markdown) = shown.markdown.take() else {
            return Ok(false);
        };
        let Some(account) = origin.account else {
            return Ok(false);
        };
        if !self.sent_by_user(account, origin.senders) {
            return Ok(false);
        }
        let message_id = shown.headers.message_id.clone();
        if !self
            .written_by_user(account, &origin, message_id, &markdown)
            .await
        {
            return Ok(false);
        }
        let (html, urls) =
            tokio::task::spawn_blocking(move || hermod_mime::render_markdown(&markdown))
                .await
                .map_err(|error| Error::StoreTask(error.to_string()))?;
        shown.sanitized_html = Some(html);
        shown.remote_images = urls;
        Ok(true)
    }

    /// The message names one sender, and that is one of the account's own addresses.
    fn sent_by_user(&self, account: &AccountConfig, senders: &[String]) -> bool {
        let [sender] = senders else {
            return false;
        };
        let sender = sender.trim().to_ascii_lowercase();
        self.identity_addresses(account)
            .into_iter()
            .map(|address| address.trim().to_ascii_lowercase())
            .chain(Self::own_addresses(account))
            .any(|own| own == sender)
    }

    /// The message is in the account's Sent or Drafts mailbox, or Sent has a copy of it with
    /// the same `markdown`, received within [`COPY_WINDOW`] of it. A failed lookup counts as
    /// no.
    async fn written_by_user(
        &self,
        account: &AccountConfig,
        origin: &MarkdownOrigin<'_>,
        message_id: Option<String>,
        markdown: &str,
    ) -> bool {
        let account_id = account.id.clone();
        let (message, mailbox) = (origin.message, origin.mailbox);
        let copies = self
            .store
            .try_read(move |store| {
                let sent = MailboxRole::Sent.find(store, &account_id)?;
                let drafts = MailboxRole::Drafts.find(store, &account_id)?;
                if [&sent, &drafts]
                    .into_iter()
                    .flatten()
                    .any(|own| own.id == mailbox)
                {
                    return Ok(None);
                }
                Ok(Some(match (sent, message_id) {
                    (Some(sent), Some(id)) => {
                        let received = store.message_summary(message)?.internal_date;
                        let window = received.saturating_sub(COPY_WINDOW)
                            ..=received.saturating_add(COPY_WINDOW);
                        store.messages_with_message_id(sent.id, &id, window, MAX_COPIES)?
                    }
                    _ => Vec::new(),
                }))
            })
            .await;
        let copies = match copies {
            Ok(None) => return true,
            Ok(Some(copies)) => copies,
            Err(_) => return false,
        };
        for copy in copies {
            // Only a copy stored whole counts: nothing is downloaded for this.
            let Ok(Some(raw)) = self.stored_whole(copy).await else {
                continue;
            };
            let source = tokio::task::spawn_blocking(move || hermod_mime::markdown_source(&raw))
                .await
                .ok()
                .flatten();
            if source.as_deref() == Some(markdown) {
                return true;
            }
        }
        false
    }
}
