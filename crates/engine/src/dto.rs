//! Mapping store and MIME types onto the UI's protocol types.

use crate::config::AccountConfig;
use crate::crypto::Protection;
use crate::engine::SendOptions;
use hermod_core::{AccountId, MessageId};
use hermod_mime::{Draft, Mailbox, OutgoingAttachment, format_mailboxes, parse_mailboxes};
use hermod_protocol::{
    AccountSummary, AttachmentSummary, ComposeDraft, DisplayMessage, DraftAttachment, DraftOrigin,
    EncryptionChoice, MailboxSummary, MessageSecurity, MessageSummary,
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
        in_all_unread: false,
    }
}

pub(crate) fn message_summary(message: hermod_store::MessageSummary) -> MessageSummary {
    MessageSummary {
        id: message.id.0,
        date: message.envelope.date.unwrap_or(message.internal_date),
        subject: message.envelope.subject,
        from: message.envelope.from,
        to: message.envelope.to,
        flags: message.flags.iter().map(str::to_owned).collect(),
        size: message.size,
        has_attachments: message.has_attachments,
        mailbox: Some(message.mailbox.0),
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

/// The compose window's fields of `draft` from `account`, sent or saved with `options`: the
/// inverse of [`draft_of`] and [`send_options`]. The original counts as unencrypted mail and
/// the draft as no edit of refused mail; callers that know better change those fields.
pub fn compose_draft(account: String, draft: Draft, options: SendOptions) -> ComposeDraft {
    let SendOptions {
        original,
        protection:
            Protection {
                scheme,
                sign,
                encrypt,
            },
        draft: saved,
        unencrypted_chosen,
        signature,
    } = options;
    ComposeDraft {
        account,
        from: draft.from.map(|from| from.email),
        to: format_mailboxes(&draft.to),
        cc: format_mailboxes(&draft.cc),
        bcc: format_mailboxes(&draft.bcc),
        subject: draft.subject,
        body_markdown: draft.body_markdown,
        html_alternative: draft.html_alternative,
        in_reply_to: draft.in_reply_to,
        references: draft.references,
        attachments: draft
            .attachments
            .into_iter()
            .map(|attachment| DraftAttachment {
                filename: attachment.filename,
                mime_type: attachment.mime_type,
                data: attachment.data,
            })
            .collect(),
        original: original.map(|(message, kind)| DraftOrigin {
            message: message.0,
            kind,
            encrypted: false,
        }),
        replaces_failed: None,
        scheme,
        sign,
        encrypt,
        encryption_choice: EncryptionChoice::of(unencrypted_chosen),
        draft: saved,
        signed: signature,
    }
}

/// The draft of the compose window's fields.
pub fn draft_of(compose: ComposeDraft) -> Draft {
    Draft {
        from: compose.from.map(|email| Mailbox { name: None, email }),
        to: parse_mailboxes(&compose.to),
        cc: parse_mailboxes(&compose.cc),
        bcc: parse_mailboxes(&compose.bcc),
        subject: compose.subject,
        body_markdown: compose.body_markdown,
        html_alternative: compose.html_alternative,
        attachments: compose
            .attachments
            .into_iter()
            .map(|attachment| OutgoingAttachment {
                filename: attachment.filename,
                mime_type: attachment.mime_type,
                data: attachment.data,
            })
            .collect(),
        in_reply_to: compose.in_reply_to,
        references: compose.references,
    }
}

/// How the compose window's draft is sent; its saved draft goes once it is.
pub fn send_options(compose: &ComposeDraft) -> SendOptions {
    SendOptions {
        original: compose
            .original
            .map(|origin| (MessageId(origin.message), origin.kind)),
        protection: Protection {
            scheme: compose.scheme,
            sign: compose.sign,
            encrypt: compose.encrypt,
        },
        draft: compose.draft,
        unencrypted_chosen: !(compose.encrypt || compose.encryption_choice.is_automatic()),
        signature: compose.signed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_protocol::{DraftSigned, ProtectionScheme, ReplyKind};

    /// Fields that every mapping keeps: a compose window's draft goes to the engine and comes
    /// back the same.
    #[test]
    fn compose_fields_round_trip_through_the_engine_types() {
        let compose = ComposeDraft {
            account: "work".to_owned(),
            from: Some("me@example.org".to_owned()),
            to: "Ann <ann@example.org>, bob@example.org".to_owned(),
            cc: "carol@example.org".to_owned(),
            bcc: "dave@example.org".to_owned(),
            subject: "Re: Plan".to_owned(),
            body_markdown: "Fine.\n".to_owned(),
            html_alternative: true,
            in_reply_to: Some("plan@example.org".to_owned()),
            references: vec!["plan@example.org".to_owned()],
            attachments: vec![DraftAttachment {
                filename: "plan.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                data: b"%PDF".to_vec(),
            }],
            original: Some(DraftOrigin {
                message: 7,
                kind: ReplyKind::ReplyAll,
                encrypted: false,
            }),
            replaces_failed: None,
            scheme: ProtectionScheme::Smime,
            sign: true,
            encrypt: false,
            encryption_choice: EncryptionChoice::Unencrypted,
            draft: Some(3),
            signed: DraftSigned::OwnBlock(2),
        };
        let options = send_options(&compose);
        assert!(options.unencrypted_chosen);
        assert_eq!(options.original, Some((MessageId(7), ReplyKind::ReplyAll)));
        let back = compose_draft("work".to_owned(), draft_of(compose.clone()), options);
        assert_eq!(back, compose);
    }
}
