//! Plain-text rendering of accounts, messages and events.
//!
//! Everything from mail or a server is untrusted: printed raw, control characters could drive
//! the terminal (escape sequences rewrite the title, set the clipboard via OSC 52, fake
//! output). [`one_line`] and [`multi_line`] replace them.

use hermod_engine::{
    Config, DavAccountSummary, DisplayMessage, EngineEvent, Incoming, MessageSummary,
    RecipientSuggestion, SuggestionSource,
};
use std::io::{self, Write};

pub(crate) fn accounts(out: &mut dyn Write, config: &Config) -> Result<(), crate::CliError> {
    for account in &config.accounts {
        let (protocol, port, security) = match &account.incoming {
            Incoming::Imap(server) => ("IMAP", server.port, server.security),
            Incoming::Pop3(server) => ("POP3", server.port, server.security),
        };
        writeln!(
            out,
            "{}\t{}@{}:{} ({protocol}, {security:?})",
            account.id,
            account.username(),
            account.host(),
            port
        )?;
    }
    Ok(())
}

/// Each contacts account with its address books and how many contacts they hold.
pub(crate) fn dav_accounts(
    out: &mut dyn Write,
    accounts: &[DavAccountSummary],
) -> Result<(), crate::CliError> {
    for account in accounts {
        let synced = match (account.sync_contacts, account.sync_calendars) {
            (true, true) => "contacts and calendars",
            (true, false) => "contacts",
            (false, true) => "calendars",
            (false, false) => "nothing",
        };
        writeln!(
            out,
            "{}\t{} at {} ({synced})",
            account.id,
            one_line(&account.username),
            one_line(&account.url)
        )?;
        for book in &account.address_books {
            writeln!(
                out,
                "  {:>6}  {} ({} contacts)",
                book.id,
                one_line(&book.name),
                book.contact_count
            )?;
        }
        for calendar in &account.calendars {
            writeln!(
                out,
                "  {:>6}  {} ({} events, calendar)",
                calendar.id,
                one_line(&calendar.name),
                calendar.event_count
            )?;
        }
    }
    Ok(())
}

/// One line per suggested recipient: `Name <address>` and where it comes from.
pub(crate) fn suggestions(
    out: &mut dyn Write,
    suggestions: &[RecipientSuggestion],
) -> Result<(), crate::CliError> {
    for suggestion in suggestions {
        let source = match suggestion.source {
            SuggestionSource::Contact => "contact",
            SuggestionSource::Mail => "mail",
        };
        let email = one_line(&suggestion.email);
        match &suggestion.name {
            Some(name) => writeln!(out, "{} <{email}>	({source})", one_line(name))?,
            None => writeln!(out, "{email}	({source})")?,
        }
    }
    Ok(())
}

/// One line per message: id, date, `N` for unread, sender and subject.
pub(crate) fn message_lines(
    out: &mut dyn Write,
    messages: &[MessageSummary],
) -> Result<(), crate::CliError> {
    for message in messages {
        let unread = if message.flags.iter().any(|flag| flag == "\\Seen") {
            ' '
        } else {
            'N'
        };
        writeln!(
            out,
            "{:>6}  {}  {unread}  {:<30.30}  {}",
            message.id,
            format_date(message.date),
            one_line(message.from.as_deref().unwrap_or("")),
            one_line(message.subject.as_deref().unwrap_or("(no subject)"))
        )?;
    }
    Ok(())
}

pub(crate) fn message(
    out: &mut dyn Write,
    message: &DisplayMessage,
) -> Result<(), crate::CliError> {
    let headers = [
        ("From", message.from.clone()),
        ("To", message.to.clone()),
        ("Cc", message.cc.clone()),
        ("Date", message.date.map(format_date)),
        ("Subject", message.subject.clone()),
    ];
    for (name, value) in headers {
        if let Some(value) = value {
            writeln!(out, "{name}: {}", one_line(&value))?;
        }
    }
    writeln!(out)?;
    write_security(out, &message.security)?;
    writeln!(out, "{}", multi_line(message.body_text.trim_end()))?;
    for attachment in &message.attachments {
        writeln!(
            out,
            "[attachment] {} ({}, {} bytes)",
            one_line(attachment.filename.as_deref().unwrap_or("unnamed")),
            one_line(&attachment.mime_type),
            attachment.size
        )?;
    }
    Ok(())
}

pub(crate) fn event(out: &mut dyn Write, event: &EngineEvent) -> io::Result<()> {
    match event {
        EngineEvent::SyncStarted { .. }
        | EngineEvent::SyncFinished { .. }
        | EngineEvent::NewMail { .. } => Ok(()),
        EngineEvent::MailboxSynced {
            account,
            mailbox,
            counts,
        } => {
            let reset = if counts.reset {
                " (UIDVALIDITY changed: reset and downloaded again)"
            } else {
                ""
            };
            writeln!(
                out,
                "{account}: {}: {} new, {} flag changes, {} removed{reset}",
                one_line(mailbox),
                counts.new_messages,
                counts.flag_changes,
                counts.removed
            )
        }
        EngineEvent::SyncFailed { account, error } => {
            writeln!(out, "{account}: sync failed: {}", one_line(error))
        }
        EngineEvent::IdleFailed { account, error } => {
            writeln!(
                out,
                "{account}: IDLE connection failed: {}",
                one_line(error)
            )
        }
        EngineEvent::OperationFailed { account, error } => {
            writeln!(
                out,
                "{account}: a local change was dropped: {}",
                one_line(error)
            )
        }
        EngineEvent::DownloadFailed { account, error } => writeln!(
            out,
            "{account}: a message could not be downloaded (tried again next time): {}",
            one_line(error)
        ),
        EngineEvent::MessageSent { account } => writeln!(out, "{account}: message sent"),
        EngineEvent::SendFailed { account, error } => writeln!(
            out,
            "{account}: a message was not sent and waits in the outbox: {}",
            one_line(error)
        ),
        EngineEvent::ContactsSynced { .. }
        | EngineEvent::CalendarSynced { .. }
        | EngineEvent::DavSyncFinished { .. }
        | EngineEvent::DavSyncFailed { .. }
        | EngineEvent::CollectionSyncFailed { .. } => dav_event(out, event),
    }
}

fn dav_event(out: &mut dyn Write, event: &EngineEvent) -> io::Result<()> {
    match event {
        EngineEvent::ContactsSynced {
            account,
            address_book: collection,
            counts,
        }
        | EngineEvent::CalendarSynced {
            account,
            calendar: collection,
            counts,
        } => {
            let reset = if counts.reset {
                " (the server lost the sync state: compared everything)"
            } else {
                ""
            };
            writeln!(
                out,
                "{account}: {}: {} new or changed, {} removed, {} unreadable{reset}",
                one_line(collection),
                counts.changed,
                counts.removed,
                counts.skipped
            )
        }
        EngineEvent::DavSyncFailed { account, error } => {
            writeln!(out, "{account}: sync failed: {}", one_line(error))
        }
        EngineEvent::CollectionSyncFailed {
            account,
            collection,
            error,
        } => writeln!(
            out,
            "{account}: {} failed (tried again next time): {}",
            one_line(collection),
            one_line(error)
        ),
        _ => Ok(()),
    }
}

/// `text` with every control character (C0, DEL, C1) replaced by U+FFFD, line breaks and tabs
/// included: for one-line fields such as a subject.
pub(crate) fn one_line(text: &str) -> String {
    replace_controls(text, &[])
}

/// Like [`one_line`] but keeps line breaks and tabs: for a body.
fn multi_line(text: &str) -> String {
    replace_controls(text, &['\n', '\t'])
}

fn replace_controls(text: &str, allowed: &[char]) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() && !allowed.contains(&character) {
                char::REPLACEMENT_CHARACTER
            } else {
                character
            }
        })
        .collect()
}

/// `YYYY-MM-DD HH:MM` in UTC.
fn format_date(unix_seconds: i64) -> String {
    jiff::Timestamp::from_second(unix_seconds).map_or_else(
        |_| unix_seconds.to_string(),
        |date| date.strftime("%Y-%m-%d %H:%M").to_string(),
    )
}

/// The `OpenPGP` verdict as bracketed lines before the body.
fn write_security(
    out: &mut dyn Write,
    security: &hermod_protocol::MessageSecurity,
) -> std::io::Result<()> {
    use hermod_protocol::{EncryptionSummary, SignatureLevel};
    match &security.encryption {
        EncryptionSummary::None => {}
        EncryptionSummary::Decrypted => writeln!(out, "[encrypted; decrypted for this view]")?,
        EncryptionSummary::Locked { reason, .. } => {
            writeln!(out, "[encrypted; not decrypted: {}]", one_line(reason))?;
        }
        EncryptionSummary::NotAutomatic => writeln!(
            out,
            "[contains encrypted parts that are not decrypted automatically]"
        )?,
    }
    if let Some(signature) = &security.signature {
        let level = match signature.level {
            SignatureLevel::Verified => "verified signature",
            SignatureLevel::Warning => "signature with a warning",
            SignatureLevel::Invalid => "INVALID signature",
        };
        let signer = signature.signer.as_deref().unwrap_or("unknown signer");
        writeln!(
            out,
            "[{level} by {}: {}]",
            one_line(signer),
            one_line(&signature.reason)
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_shown_in_utc() {
        assert_eq!(format_date(1_796_731_200), "2026-12-08 12:00");
        assert_eq!(format_date(i64::MAX), i64::MAX.to_string());
    }

    #[test]
    fn terminal_controls_are_replaced() {
        let hostile = "a\u{1b}]52;c;ZXZpbA==\u{7}b\u{9b}2Jc\r\nd\te\u{7f}";
        assert_eq!(
            one_line(hostile),
            "a\u{fffd}]52;c;ZXZpbA==\u{fffd}b\u{fffd}2Jc\u{fffd}\u{fffd}d\u{fffd}e\u{fffd}"
        );
        assert_eq!(
            multi_line(hostile),
            "a\u{fffd}]52;c;ZXZpbA==\u{fffd}b\u{fffd}2Jc\u{fffd}\nd\te\u{fffd}"
        );
        assert_eq!(one_line("Grüße 🌧"), "Grüße 🌧");
    }
}
