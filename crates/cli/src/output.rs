//! Plain-text rendering of accounts, messages and events.
//!
//! Everything from mail or a server is untrusted: printed raw, control characters could drive
//! the terminal (escape sequences rewrite the title, set the clipboard via OSC 52, fake
//! output). [`one_line`] and [`multi_line`] replace them.

use hermod_engine::{
    Config, DavAccountSummary, DavCollectionKind, DisplayMessage, EngineEvent, Incoming,
    MessageSummary, RecipientSuggestion, SuggestionSource,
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

/// `address book` or `calendar`.
pub(crate) fn kind_name(kind: DavCollectionKind) -> &'static str {
    match kind {
        DavCollectionKind::AddressBook => "address book",
        DavCollectionKind::Calendar => "calendar",
    }
}

/// Every address book and calendar of the DAV accounts: synced or not, with its URL; a
/// calendar by the name the user gave it in Hermod, if any (see `CalendarOverride`).
pub(crate) fn dav_collections(
    out: &mut dyn Write,
    accounts: &[DavAccountSummary],
) -> Result<(), crate::CliError> {
    for account in accounts {
        writeln!(out, "{}", account.id)?;
        for collection in &account.collections {
            let kind = kind_name(collection.kind);
            let mut marks = Vec::new();
            if !collection.synced {
                marks.push("not synced");
            }
            if collection.server_read_only {
                marks.push("read-only");
            } else if collection.read_only {
                // The user's own setting, made in the app's settings.
                marks.push("read-only in Hermod");
            }
            if collection.default {
                marks.push("default");
            }
            let marks = if marks.is_empty() {
                String::new()
            } else {
                format!(" ({})", marks.join(", "))
            };
            writeln!(
                out,
                "  [{}] {kind}\t{}{marks}\t{}",
                if collection.synced { 'x' } else { ' ' },
                one_line(&collection.name),
                one_line(&collection.href)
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
    // Always a verdict, and a blank line after it, so a body cannot pass itself off as one.
    write_security(out, &message.security)?;
    writeln!(out)?;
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

fn connection(
    out: &mut dyn Write,
    account: &str,
    state: hermod_engine::ConnectionState,
    retry_seconds: Option<u64>,
) -> io::Result<()> {
    match retry_seconds {
        Some(seconds) => writeln!(out, "{account}: {state:?}, retrying in {seconds} s"),
        None => writeln!(out, "{account}: {state:?}"),
    }
}

fn mailbox_synced(
    out: &mut dyn Write,
    account: &str,
    mailbox: &str,
    counts: &hermod_engine::SyncCounts,
) -> io::Result<()> {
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

pub(crate) fn event(out: &mut dyn Write, event: &EngineEvent) -> io::Result<()> {
    match event {
        EngineEvent::SyncStarted { .. }
        | EngineEvent::SyncFinished { .. }
        | EngineEvent::NewMail { .. }
        | EngineEvent::EventReminders { .. } => Ok(()),
        EngineEvent::MailboxSynced {
            account,
            mailbox,
            counts,
        } => mailbox_synced(out, account, mailbox, counts),
        EngineEvent::SyncFailed { account, error } => {
            writeln!(out, "{account}: sync failed: {}", one_line(error))
        }
        EngineEvent::ConnectionChanged {
            account,
            state,
            retry_seconds,
        } => connection(out, account, *state, *retry_seconds),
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
            "{account}: a message could not be downloaded: {}",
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
        | EngineEvent::DavRedirected { .. }
        | EngineEvent::CollectionSyncFailed { .. }
        | EngineEvent::DavChangesSaved { .. }
        | EngineEvent::DavConflict { .. } => dav_event(out, event),
        EngineEvent::RuleDisabled { .. } | EngineEvent::RulesFailed { .. } => {
            rule_event(out, event)
        }
    }
}

fn rule_event(out: &mut dyn Write, event: &EngineEvent) -> io::Result<()> {
    match event {
        EngineEvent::RuleDisabled { rule, reason } => writeln!(
            out,
            "the rule {} was turned off: {}",
            one_line(rule),
            one_line(reason)
        ),
        EngineEvent::RulesFailed { account, error } => writeln!(
            out,
            "{account}: the rules could not run on new mail: {}",
            one_line(error)
        ),
        _ => Ok(()),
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
        EngineEvent::DavRedirected { account, from, to } => writeln!(
            out,
            "{account}: {from} sends contacts and calendars to {}; to use it, run `dav` with that address",
            one_line(to)
        ),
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
        EngineEvent::DavChangesSaved { account, saved } => {
            writeln!(out, "{account}: {saved} changes saved on the server")
        }
        EngineEvent::DavConflict { account, title } => writeln!(
            out,
            "{account}: {} was not saved: changed or refused on the server; choose which version to keep",
            one_line(title)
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

/// The verdict of a message on its own (`verify`): the bracketed lines, then the details of an
/// S/MIME signer's certificate.
pub(crate) fn security(
    out: &mut dyn Write,
    security: &hermod_protocol::MessageSecurity,
) -> Result<(), crate::CliError> {
    use hermod_protocol::{CertificateChain, RevocationStatus};
    write_security(out, security)?;
    let Some(signature) = &security.signature else {
        return Ok(());
    };
    if let Some(fingerprint) = &signature.fingerprint {
        writeln!(out, "fingerprint: {}", one_line(fingerprint))?;
    }
    if let Some(certificate) = &signature.certificate {
        let chain = match certificate.chain {
            CertificateChain::Trusted => "issued by a CA you trust",
            CertificateChain::Untrusted => "not issued by a CA you trust",
            CertificateChain::Expired => "expired",
            CertificateChain::Revoked => "revoked",
            CertificateChain::Unchecked => "not checked",
        };
        writeln!(out, "chain: {chain}")?;
        if let Some(issuer) = &certificate.issuer {
            writeln!(out, "issuer: {}", one_line(issuer))?;
        }
        match &certificate.revocation {
            RevocationStatus::Checked => writeln!(out, "revocation: checked")?,
            RevocationStatus::Off => writeln!(out, "revocation: not checked (offline)")?,
            RevocationStatus::Unavailable { reason } => writeln!(
                out,
                "revocation: could not be checked: {}",
                one_line(reason)
            )?,
        }
    }
    Ok(())
}

/// The fingerprints of imported certificates.
pub(crate) fn imported(
    out: &mut dyn Write,
    fingerprints: &[String],
) -> Result<(), crate::CliError> {
    for fingerprint in fingerprints {
        writeln!(out, "imported {}", one_line(fingerprint))?;
    }
    if fingerprints.is_empty() {
        writeln!(out, "nothing new imported")?;
    }
    Ok(())
}

/// One line per certificate: fingerprint, chain validity, email addresses and issuer.
pub(crate) fn certificates(
    out: &mut dyn Write,
    certificates: &[hermod_gpg::Key],
) -> Result<(), crate::CliError> {
    use hermod_gpg::Validity;
    for certificate in certificates {
        let validity = match certificate.validity {
            Validity::Full | Validity::Ultimate => "valid",
            Validity::Expired => "expired",
            Validity::Revoked => "revoked",
            Validity::Invalid | Validity::Disabled => "invalid",
            _ => "not trusted",
        };
        let emails: Vec<&str> = certificate
            .user_ids
            .iter()
            .map(|user_id| user_id.email.as_str())
            .collect();
        writeln!(
            out,
            "{}	{validity}	{}	{}{}",
            one_line(&certificate.fingerprint),
            one_line(&emails.join(", ")),
            one_line(certificate.issuer.as_deref().unwrap_or("")),
            if certificate.is_secret { "	[own]" } else { "" }
        )?;
    }
    Ok(())
}

/// The verdict as bracketed lines before the body, labelled with its scheme; always at least
/// one line, so unsigned mail says so.
fn write_security(
    out: &mut dyn Write,
    security: &hermod_protocol::MessageSecurity,
) -> std::io::Result<()> {
    use hermod_protocol::{EncryptionSummary, SignatureLevel};
    let scheme = security
        .encryption_scheme
        .map_or(String::new(), |scheme| format!("{} ", scheme.label()));
    match &security.encryption {
        EncryptionSummary::None if security.signature.is_none() => {
            writeln!(out, "[not signed, not encrypted]")?;
        }
        EncryptionSummary::None => {}
        EncryptionSummary::Decrypted => {
            writeln!(out, "[{scheme}encrypted; decrypted for this view]")?;
        }
        EncryptionSummary::Locked { reason, .. } => {
            writeln!(
                out,
                "[{scheme}encrypted; not decrypted: {}]",
                one_line(reason)
            )?;
        }
        EncryptionSummary::NotAutomatic => writeln!(
            out,
            "[contains encrypted parts that are not decrypted automatically]"
        )?,
    }
    let Some(signature) = &security.signature else {
        if security.encryption != EncryptionSummary::None {
            writeln!(out, "[not signed]")?;
        }
        return Ok(());
    };
    let level = match signature.level {
        SignatureLevel::Verified => "verified signature",
        SignatureLevel::Warning => "signature with a warning",
        SignatureLevel::Invalid => "INVALID signature",
    };
    let signer = signature.signer.as_deref().unwrap_or("unknown signer");
    writeln!(
        out,
        "[{} {level} by {}: {}]",
        signature.scheme.label(),
        one_line(signer),
        one_line(&signature.reason)
    )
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
    fn unsigned_mail_says_so() {
        use hermod_protocol::{EncryptionSummary, MessageSecurity};
        let verdict = |security: &MessageSecurity| {
            let mut out = Vec::new();
            write_security(&mut out, security).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(
            verdict(&MessageSecurity::default()),
            "[not signed, not encrypted]\n"
        );
        let decrypted = MessageSecurity {
            encryption: EncryptionSummary::Decrypted,
            ..MessageSecurity::default()
        };
        assert_eq!(
            verdict(&decrypted),
            "[encrypted; decrypted for this view]\n[not signed]\n"
        );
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
