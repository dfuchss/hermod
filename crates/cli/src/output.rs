//! Plain-text rendering of accounts, messages and events.

use hermod_engine::{Config, DisplayMessage, EngineEvent, MessageSummary};
use std::io::{self, Write};

pub(crate) fn accounts(out: &mut dyn Write, config: &Config) -> Result<(), crate::CliError> {
    for account in &config.accounts {
        let imap = &account.imap;
        writeln!(
            out,
            "{}\t{}@{}:{} ({:?})",
            account.id, imap.username, imap.host, imap.port, imap.security
        )?;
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
            message.from.as_deref().unwrap_or(""),
            message.subject.as_deref().unwrap_or("(no subject)")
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
            writeln!(out, "{name}: {value}")?;
        }
    }
    writeln!(out)?;
    if message.encrypted {
        writeln!(out, "[encrypted message; decryption comes later]")?;
    }
    writeln!(out, "{}", message.body_text.trim_end())?;
    for attachment in &message.attachments {
        writeln!(
            out,
            "[attachment] {} ({}, {} bytes)",
            attachment.filename.as_deref().unwrap_or("unnamed"),
            attachment.mime_type,
            attachment.size
        )?;
    }
    Ok(())
}

pub(crate) fn event(out: &mut dyn Write, event: &EngineEvent) -> io::Result<()> {
    match event {
        EngineEvent::SyncStarted { .. } | EngineEvent::SyncFinished { .. } => Ok(()),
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
                "{account}: {mailbox}: {} new, {} flag changes, {} removed{reset}",
                counts.new_messages, counts.flag_changes, counts.removed
            )
        }
        EngineEvent::SyncFailed { account, error } => {
            writeln!(out, "{account}: sync failed: {error}")
        }
        EngineEvent::IdleFailed { account, error } => {
            writeln!(out, "{account}: IDLE connection failed: {error}")
        }
        EngineEvent::OperationFailed { account, error } => {
            writeln!(out, "{account}: a local change was dropped: {error}")
        }
        EngineEvent::MessageSent { account } => writeln!(out, "{account}: message sent"),
    }
}

/// `YYYY-MM-DD HH:MM` in UTC.
fn format_date(unix_seconds: i64) -> String {
    chrono::DateTime::from_timestamp(unix_seconds, 0).map_or_else(
        || unix_seconds.to_string(),
        |date| date.format("%Y-%m-%d %H:%M").to_string(),
    )
}
