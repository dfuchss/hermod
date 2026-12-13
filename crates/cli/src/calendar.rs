//! `calendar …`: the synced calendars, the agenda, and invitations in stored mail. The CLI
//! knows no time zone: times are UTC, floating times and all-day dates as they are written.

use crate::{CliError, output};
use clap::{Subcommand, ValueEnum};
use hermod_engine::{
    AccountId, AgendaItem, AgendaQuery, CalendarId, CancelAction, Connector, Engine, EventStatus,
    EventTime, Invitation, InvitationMethod, InvitationResponse, MessageId, Participation, Person,
};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use std::io::Write;

const DAY: i64 = 86_400;

#[derive(Debug, Subcommand)]
pub enum CalendarCommand {
    /// List the synced calendars
    List,
    /// The events of a range of days, by day (times in UTC)
    Agenda {
        /// First day, YYYY-MM-DD [default: today]
        #[arg(long)]
        from: Option<String>,
        /// Number of days
        #[arg(long, default_value_t = 14, value_parser = clap::value_parser!(u16).range(1..=366))]
        days: u16,
    },
    /// Show the invitation, cancellation or reply in a stored message
    Invitation { message_id: i64 },
    /// Answer the invitation in a stored message: puts your copy into the calendar and queues
    /// the reply to the organizer (sent with the next `sync`)
    Respond {
        message_id: i64,
        response: Answer,
        /// Calendar for a new event (see `calendar list`) [default: the first]
        #[arg(long)]
        calendar: Option<i64>,
        /// Update the stored event even though Hermod can't verify the organizer sent it
        #[arg(long)]
        unverified: bool,
    },
    /// Apply the cancellation in a stored message to the event in your calendar
    Cancel {
        message_id: i64,
        action: Cancellation,
        /// Apply it even though Hermod can't verify the organizer sent it
        #[arg(long)]
        unverified: bool,
    },
    /// Apply an attendee's reply in a stored message to your own event
    ApplyReply {
        message_id: i64,
        /// Apply it even though Hermod can't verify the attendee sent it
        #[arg(long)]
        unverified: bool,
    },
}

/// An answer to an invitation.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Answer {
    Accept,
    Tentative,
    Decline,
}

/// What to do with a cancelled event.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Cancellation {
    /// Delete it from the calendar
    Remove,
    /// Keep it, marked as cancelled
    Mark,
}

/// The calendar commands.
pub(crate) async fn run<C: Connector>(
    engine: &Engine<C>,
    command: CalendarCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        CalendarCommand::List => {
            for calendar in engine.calendars().await? {
                writeln!(
                    out,
                    "{:>6}  {} ({}, {} events)",
                    calendar.id,
                    output::one_line(&calendar.name),
                    calendar.account,
                    calendar.event_count
                )?;
            }
            Ok(())
        }
        CalendarCommand::Agenda { from, days } => {
            let query = agenda_query(from.as_deref(), days)?;
            agenda(out, &engine.agenda(query).await?)
        }
        CalendarCommand::Invitation { message_id } => {
            match engine.invitation(MessageId(message_id), 0).await? {
                Some(invitation) => show_invitation(out, &invitation),
                None => Err(CliError::Usage(format!(
                    "message {message_id} holds no invitation"
                ))),
            }
        }
        command => act(engine, command, out).await,
    }
}

/// The commands that change a calendar.
async fn act<C: Connector>(
    engine: &Engine<C>,
    command: CalendarCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        CalendarCommand::Respond {
            message_id,
            response,
            calendar,
            unverified,
        } => {
            let response = match response {
                Answer::Accept => InvitationResponse::Accept,
                Answer::Tentative => InvitationResponse::Tentative,
                Answer::Decline => InvitationResponse::Decline,
            };
            engine
                .respond_to_invitation(
                    MessageId(message_id),
                    response,
                    calendar.map(CalendarId),
                    unverified,
                )
                .await?;
            writeln!(
                out,
                "Answered; the calendar server sends the reply, or it waits in the outbox for the next `sync`."
            )?;
        }
        CalendarCommand::Cancel {
            message_id,
            action,
            unverified,
        } => {
            let action = match action {
                Cancellation::Remove => CancelAction::Remove,
                Cancellation::Mark => CancelAction::MarkCancelled,
            };
            engine
                .apply_cancellation(MessageId(message_id), action, unverified)
                .await?;
            writeln!(out, "Cancellation applied.")?;
            save_changes(engine, out).await?;
        }
        CalendarCommand::ApplyReply {
            message_id,
            unverified,
        } => {
            engine
                .apply_reply(MessageId(message_id), unverified)
                .await?;
            writeln!(out, "Reply applied to your event.")?;
            save_changes(engine, out).await?;
        }
        CalendarCommand::List
        | CalendarCommand::Agenda { .. }
        | CalendarCommand::Invitation { .. } => {}
    }
    // The answer may have started the account's actor (to send the reply); it ends here.
    engine.shutdown().await;
    Ok(())
}

/// Saves the calendar changes on the servers now; offline they wait for the next `sync`.
async fn save_changes<C: Connector>(
    engine: &Engine<C>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    for account in engine.dav_accounts().await? {
        let Ok(id) = AccountId::new(account.id) else {
            continue;
        };
        if let Err(error) = engine.replay_dav(&id).await {
            writeln!(
                out,
                "{id}: not saved on the server yet ({}); it is with the next `sync`.",
                output::one_line(&error.to_string())
            )?;
        }
    }
    Ok(())
}

/// `days` days from `from` (today if None), UTC.
fn agenda_query(from: Option<&str>, days: u16) -> Result<AgendaQuery, CliError> {
    let start = if let Some(day) = from {
        let date: Date = day
            .parse()
            .map_err(|_| CliError::Usage(format!("{day:?} is no date like 2027-03-10")))?;
        date.to_zoned_datetime(TimeZone::UTC)
            .map_err(|error| CliError::Usage(error.to_string()))?
            .timestamp()
            .as_second()
    } else {
        let now = jiff::Timestamp::now().as_second();
        now - now.rem_euclid(DAY)
    };
    let end = start + i64::from(days) * DAY;
    Ok(AgendaQuery {
        start,
        end,
        local_start: start,
        local_end: end,
    })
}

/// The agenda by day: a heading per day, then its events.
fn agenda(out: &mut dyn Write, items: &[AgendaItem]) -> Result<(), CliError> {
    if items.is_empty() {
        writeln!(out, "No events.")?;
    }
    let mut day = None;
    for item in items {
        let this_day = item.start.div_euclid(DAY);
        if day != Some(this_day) {
            writeln!(out, "{}", format(item.start, "%a %Y-%m-%d"))?;
            day = Some(this_day);
        }
        let time = if item.all_day {
            "all day    ".to_owned()
        } else {
            format!(
                "{}-{}",
                format(item.start, "%H:%M"),
                format(item.end, "%H:%M")
            )
        };
        let status = match item.status {
            EventStatus::Confirmed => "",
            EventStatus::Tentative => " [tentative]",
            EventStatus::Cancelled => " [cancelled]",
        };
        let location = item
            .location
            .as_deref()
            .map_or_else(String::new, |location| {
                format!(" @ {}", output::one_line(location))
            });
        writeln!(
            out,
            "  {time}  {}{location} ({}){status}",
            output::one_line(item.summary.as_deref().unwrap_or("(no title)")),
            output::one_line(&item.calendar_name),
        )?;
    }
    Ok(())
}

fn format(seconds: i64, pattern: &str) -> String {
    jiff::Timestamp::from_second(seconds).map_or_else(
        |_| seconds.to_string(),
        |time| time.strftime(pattern).to_string(),
    )
}

fn show_invitation(out: &mut dyn Write, invitation: &Invitation) -> Result<(), CliError> {
    let kind = match invitation.method {
        InvitationMethod::Request => "Invitation",
        InvitationMethod::Cancel => "Cancellation",
        InvitationMethod::Reply => "Reply",
    };
    let summary = invitation.summary.as_deref().unwrap_or("(no title)");
    writeln!(out, "{kind}: {}", output::one_line(summary))?;
    if let Some(time) = invitation.time {
        writeln!(out, "When: {}", when(time))?;
    }
    if let Some(location) = &invitation.location {
        writeln!(out, "Where: {}", output::one_line(location))?;
    }
    if let Some(organizer) = &invitation.organizer {
        writeln!(out, "Organizer: {}", person(organizer))?;
    }
    if invitation.sender_mismatch {
        writeln!(
            out,
            "Warning: sent by {}, not by {}",
            output::one_line(invitation.sender.as_deref().unwrap_or("nobody")),
            if invitation.method == InvitationMethod::Reply {
                "the attendee"
            } else {
                "the organizer"
            }
        )?;
    }
    if invitation.unverified {
        writeln!(
            out,
            "Warning: Hermod can't verify this came from {}; acting on it needs --unverified",
            if invitation.method == InvitationMethod::Reply {
                "the attendee"
            } else {
                "the organizer"
            }
        )?;
    }
    if let (Some(replier), Some(answer)) = (&invitation.replier, invitation.reply) {
        writeln!(out, "Answer: {} {}", person(replier), participation(answer))?;
    }
    match (&invitation.me, invitation.my_participation) {
        (Some(me), Some(status)) => writeln!(
            out,
            "You: {} ({})",
            output::one_line(&me.email),
            participation(status)
        )?,
        _ if invitation.method == InvitationMethod::Request => {
            writeln!(out, "You are not among the attendees.")?;
        }
        _ => {}
    }
    show_calendar_state(out, invitation)
}

fn show_calendar_state(out: &mut dyn Write, invitation: &Invitation) -> Result<(), CliError> {
    match &invitation.stored {
        Some(stored) => writeln!(
            out,
            "In calendar {}{}{}",
            output::one_line(&stored.calendar_name),
            stored.participation.map_or_else(String::new, |status| {
                format!(", {}", participation(status))
            }),
            if stored.cancelled { ", cancelled" } else { "" }
        )?,
        None => writeln!(out, "Not in your calendars.")?,
    }
    if invitation.outdated {
        writeln!(out, "Outdated: your calendar has a newer version.")?;
    }
    for conflict in &invitation.conflicts {
        writeln!(
            out,
            "Conflicts with: {} ({})",
            output::one_line(conflict.summary.as_deref().unwrap_or("(no title)")),
            format(conflict.start, "%Y-%m-%d %H:%M")
        )?;
    }
    Ok(())
}

fn when(time: EventTime) -> String {
    if time.all_day {
        let last = (time.end - DAY).max(time.start);
        if last == time.start {
            return format!("{} (all day)", format(time.start, "%a %Y-%m-%d"));
        }
        return format!(
            "{} to {} (all day)",
            format(time.start, "%a %Y-%m-%d"),
            format(last, "%a %Y-%m-%d")
        );
    }
    let zone = if time.floating { "local time" } else { "UTC" };
    format!(
        "{} to {} ({zone})",
        format(time.start, "%a %Y-%m-%d %H:%M"),
        format(time.end, "%H:%M")
    )
}

fn person(person: &Person) -> String {
    match &person.name {
        Some(name) => format!(
            "{} <{}>",
            output::one_line(name),
            output::one_line(&person.email)
        ),
        None => output::one_line(&person.email),
    }
}

fn participation(status: Participation) -> &'static str {
    match status {
        Participation::NeedsAction => "not answered",
        Participation::Accepted => "accepted",
        Participation::Tentative => "tentative",
        Participation::Declined => "declined",
        Participation::Delegated => "delegated",
    }
}
