//! Mapping store and MIME types onto the UI's protocol types.

use crate::config::AccountConfig;
use hermod_core::{AccountId, MessageId};
use hermod_protocol::{
    AccountSummary, AttachmentSummary, DisplayMessage, MailboxSummary, MessageSecurity,
    MessageSummary,
};
use hermod_store::{MessageState, StoredMailbox};

pub(crate) fn account_summary(account: &AccountConfig) -> AccountSummary {
    AccountSummary {
        id: account.id.to_string(),
        username: account.username().to_owned(),
        host: account.host().to_owned(),
        sender: account
            .sender
            .as_ref()
            .filter(|_| account.smtp.is_some())
            .map(|sender| sender.email.clone()),
        sender_name: account
            .sender
            .as_ref()
            .and_then(|sender| sender.name.clone())
            .filter(|name| !name.trim().is_empty()),
        pop3: account.pop3().is_some(),
        insecure_local_test: account.insecure_local_test(),
        identities: Vec::new(),
        signatures: Vec::new(),
        signature_position: hermod_protocol::SignaturePosition::default(),
    }
}

pub(crate) fn mailbox_summary(account: &AccountId, mailbox: StoredMailbox) -> MailboxSummary {
    MailboxSummary {
        id: mailbox.id.0,
        account: account.to_string(),
        display_name: hermod_imap::display_mailbox_name(&mailbox.name),
        name: mailbox.name,
        delimiter: mailbox.delimiter,
        special_use: mailbox.special_use,
        message_count: mailbox.message_count,
        unread_count: mailbox.unread_count,
        synced: true,
    }
}

pub(crate) fn message_summary(message: hermod_store::MessageSummary) -> MessageSummary {
    MessageSummary {
        id: message.id.0,
        date: message.envelope.date.unwrap_or(message.internal_date),
        subject: message.envelope.subject,
        from: message.envelope.from,
        flags: message.flags.iter().map(str::to_owned).collect(),
        size: message.size,
        has_attachments: message.has_attachments,
    }
}

/// What the engine found out about a message beyond its content.
pub(crate) struct Verdicts {
    pub(crate) security: MessageSecurity,
    pub(crate) header_protection: Option<hermod_protocol::HeaderProtectionSummary>,
    pub(crate) authentication: hermod_protocol::MessageAuthentication,
}

pub(crate) fn display_message(
    id: MessageId,
    state: MessageState,
    message: hermod_mime::DisplayMessage,
    verdicts: Verdicts,
) -> DisplayMessage {
    let headers = message.headers;
    let mailboxes = message.mailboxes;
    DisplayMessage {
        id: id.0,
        account: state.location.account.to_string(),
        mailbox: state.location.mailbox_name,
        flags: state.flags.iter().map(str::to_owned).collect(),
        subject: headers.subject,
        from: headers.from,
        to: headers.to,
        cc: headers.cc,
        from_mailboxes: mailboxes.from,
        to_mailboxes: mailboxes.to,
        cc_mailboxes: mailboxes.cc,
        date: headers.date,
        body_text: message.body_text,
        sanitized_html: message.sanitized_html,
        attachments: message
            .attachments
            .into_iter()
            .map(|attachment| AttachmentSummary {
                part: attachment.part,
                filename: attachment.filename,
                mime_type: attachment.mime_type,
                size: attachment.size,
            })
            .collect(),
        security: verdicts.security,
        header_protection: verdicts.header_protection,
        authentication: verdicts.authentication,
        // Set by the caller, which handles the remote images.
        remote_images: hermod_protocol::RemoteImages::default(),
        idn_sender: None,
        download_size: None,
        // Set by the caller, which decides whether the Markdown is the user's own.
        own_markdown: false,
    }
}
