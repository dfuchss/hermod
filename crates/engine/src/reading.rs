//! What the reader does with a message beyond showing it: its attachments (of the decrypted
//! content for encrypted mail, decrypted again in memory and never kept), and the remembered
//! choice to show a sender's mail as HTML.

use hermod_gpg::PassphrasePrompt;
use hermod_mime::Attachment;
use hermod_protocol::{EncryptionSummary, HtmlPreference, HtmlScope};
use hermod_store::HtmlScope as StoredScope;

use crate::config::AccountConfig;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::incoming::Checked;
use hermod_core::MessageId;

impl<C: Connector> Engine<C> {
    /// Attachment `part` (as [`hermod_protocol::AttachmentSummary::part`] lists it) of the
    /// message with its bytes. Encrypted mail is decrypted for it in memory; `prompt` allows
    /// gpg to ask for the passphrase.
    pub async fn attachment(
        &self,
        message: MessageId,
        part: u32,
        prompt: PassphrasePrompt,
    ) -> Result<Attachment, Error> {
        let content = self
            .shown_content(message, prompt)
            .await?
            .ok_or(Error::UnknownAttachment(message))?;
        tokio::task::spawn_blocking(move || hermod_mime::attachment(&content, part))
            .await
            .map_err(|error| Error::StoreTask(error.to_string()))?
            .ok_or(Error::UnknownAttachment(message))
    }

    /// Every attachment the reader lists for the message, with their bytes (see
    /// [`Self::attachment`]).
    pub async fn attachments(
        &self,
        message: MessageId,
        prompt: PassphrasePrompt,
    ) -> Result<Vec<Attachment>, Error> {
        let Some(content) = self.shown_content(message, prompt).await? else {
            return Ok(Vec::new());
        };
        tokio::task::spawn_blocking(move || hermod_mime::attachments(&content))
            .await
            .map_err(|error| Error::StoreTask(error.to_string()))
    }

    /// The entity whose attachments the reader shows: the message itself, or its decrypted
    /// (unwrapped) content; None for decrypted content without integrity protection (S/MIME
    /// `EnvelopedData`), which may have been changed on the way (EFAIL: a CBC gadget can build
    /// a part of its own), so the reader shows its text only and hands out no attachment.
    async fn shown_content(
        &self,
        message: MessageId,
        prompt: PassphrasePrompt,
    ) -> Result<Option<Vec<u8>>, Error> {
        let raw = self.raw_message(message).await?;
        if hermod_mime::security_structure(&raw).wrapped.is_none() {
            return Ok(Some(raw));
        }
        let location = self
            .store
            .run(move |store| store.message_location(message))
            .await?;
        let config = self.account(&location.account).ok();
        let checked = self.message_security(&raw, prompt, config.as_ref()).await?;
        if checked.security.without_integrity {
            return Ok(None);
        }
        Ok(Some(content_of(checked)?.unwrap_or(raw)))
    }

    /// The content of the message `raw` if it is encrypted or opaque-signed as a whole and
    /// could be unwrapped (in memory only); None if it is not wrapped (or a signature could
    /// not be taken off, so the reader shows the message itself). `config` is the account the
    /// message is in.
    pub(crate) async fn unwrapped_content(
        &self,
        raw: &[u8],
        prompt: PassphrasePrompt,
        config: Option<&AccountConfig>,
    ) -> Result<Option<Vec<u8>>, Error> {
        if hermod_mime::security_structure(raw).wrapped.is_none() {
            return Ok(None);
        }
        content_of(self.message_security(raw, prompt, config).await?)
    }

    /// The remembered HTML choices for mail from `sender` (an address).
    pub async fn html_preference(&self, sender: &str) -> Result<HtmlPreference, Error> {
        let scopes = [
            stored_scope(sender, HtmlScope::Sender),
            stored_scope(sender, HtmlScope::Domain),
            stored_scope(sender, HtmlScope::All),
        ];
        self.store
            .read(move |store| {
                let [sender, domain, all] = scopes.map(|scope| match scope {
                    Some(scope) => store.html_preference(&scope),
                    None => Ok(None),
                });
                Ok::<_, hermod_store::Error>(HtmlPreference {
                    sender: sender?,
                    domain: domain?,
                    all: all?,
                })
            })
            .await
    }

    /// Remembers (`Some`) or forgets (`None`) whether mail opens as HTML, for `sender` (an
    /// address), its domain or all mail as `scope` says.
    pub async fn set_html_preference(
        &self,
        sender: &str,
        scope: HtmlScope,
        show: Option<bool>,
    ) -> Result<(), Error> {
        let scope =
            stored_scope(sender, scope).ok_or_else(|| Error::InvalidAddress(sender.to_owned()))?;
        self.store
            .run(move |store| store.set_html_preference(&scope, show))
            .await
    }
}

/// The unwrapped content of a checked message; None if it is not wrapped (or a signature
/// could not be taken off); an error if it stays encrypted.
fn content_of(checked: Checked) -> Result<Option<Vec<u8>>, Error> {
    match (checked.content, checked.security.encryption) {
        (Some(content), _) => Ok(Some(content)),
        (None, EncryptionSummary::Locked { reason, .. }) => Err(Error::StillEncrypted(reason)),
        (None, _) => Ok(None),
    }
}

/// The stored scope of `scope` for mail from `sender`; None if `sender` is no address (it
/// has no domain), except for all mail.
fn stored_scope(sender: &str, scope: HtmlScope) -> Option<StoredScope> {
    let sender = sender.trim();
    let domain = sender
        .rsplit_once('@')
        .map(|(local, domain)| (local, domain.trim()))
        .filter(|(local, domain)| !local.is_empty() && !domain.is_empty())
        .map(|(_, domain)| domain);
    match scope {
        HtmlScope::All => Some(StoredScope::All),
        HtmlScope::Sender => domain.map(|_| StoredScope::Sender(sender.to_owned())),
        HtmlScope::Domain => domain.map(|domain| StoredScope::Domain(domain.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_need_an_address_except_for_all_mail() {
        assert_eq!(
            stored_scope(" Ann@Example.org ", HtmlScope::Sender),
            Some(StoredScope::Sender("Ann@Example.org".to_owned()))
        );
        assert_eq!(
            stored_scope("ann@example.org", HtmlScope::Domain),
            Some(StoredScope::Domain("example.org".to_owned()))
        );
        for no_address in ["", "ann", "@example.org", "ann@"] {
            assert_eq!(stored_scope(no_address, HtmlScope::Sender), None);
            assert_eq!(stored_scope(no_address, HtmlScope::Domain), None);
        }
        assert_eq!(stored_scope("", HtmlScope::All), Some(StoredScope::All));
    }
}
