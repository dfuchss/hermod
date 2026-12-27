//! The organizer's side of iTIP (RFC 5546) over iMIP (RFC 6047), without I/O: the attendees
//! of the user's own event, what a change means for them (who is invited, who gets the changed
//! event, who is removed), the SEQUENCE it gets, and the REQUEST and CANCEL mail that tells
//! them. "Me" is any of the user's own addresses (lowercase).
//!
//! Hermod schedules by mail itself: the stored event marks its ORGANIZER and every ATTENDEE
//! with SCHEDULE-AGENT=CLIENT (RFC 6638, 7.1), so a CalDAV server with scheduling sends no
//! invitations or cancellations of its own, and an attendee never hears twice.
//!
//! A change is significant (and raises SEQUENCE by one over what the attendees last heard) if
//! it changes the time, the repetition, the title, the place, the notes, the status, the
//! changed occurrences or who is invited. Every significant change sends the whole object (the
//! series with its changed occurrences) to every attendee; anything else (a reminder, an
//! attendee's answer) sends nothing and keeps SEQUENCE, so answers to the last invitation
//! still apply.

use crate::error::Error;
use crate::event_edit;
use crate::imip;
use crate::operations::OutgoingMail;
use calcard::common::PartialDateTime;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarEntry, ICalendarMethod,
    ICalendarParameter, ICalendarParameterName, ICalendarParticipationStatus, ICalendarProperty,
    ICalendarScheduleAgentValue, ICalendarStatus, ICalendarValue, Uri,
};
use hermod_core::AccountId;
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::Person;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

const PRODID: &str = "-//Hermod//Hermod Mail//EN";

/// Properties whose change is significant for the attendees (RFC 5546, 2.1.4; plus what they
/// read in the invitation).
const SIGNIFICANT: [ICalendarProperty; 10] = [
    ICalendarProperty::Dtstart,
    ICalendarProperty::Dtend,
    ICalendarProperty::Duration,
    ICalendarProperty::Rrule,
    ICalendarProperty::Rdate,
    ICalendarProperty::Exdate,
    ICalendarProperty::Summary,
    ICalendarProperty::Location,
    ICalendarProperty::Description,
    ICalendarProperty::Status,
];

/// Properties a CANCEL keeps of the event (RFC 5546, 3.2.5); ATTENDEE only those told.
const CANCEL_PROPERTIES: [ICalendarProperty; 11] = [
    ICalendarProperty::Uid,
    ICalendarProperty::RecurrenceId,
    ICalendarProperty::Dtstart,
    ICalendarProperty::Dtend,
    ICalendarProperty::Duration,
    ICalendarProperty::Rrule,
    ICalendarProperty::Rdate,
    ICalendarProperty::Exdate,
    ICalendarProperty::Summary,
    ICalendarProperty::Location,
    ICalendarProperty::Organizer,
];

/// What a change of the event sends, compared with what the attendees last heard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The change is significant: SEQUENCE goes up and every attendee gets the event.
    pub(crate) significant: bool,
    /// Attendees who hear of the event for the first time.
    pub(crate) invited: Vec<Person>,
    /// Attendees who heard of it before and get the changed event.
    pub(crate) updated: Vec<Person>,
    /// Attendees no longer invited, who get a cancellation.
    pub(crate) removed: Vec<Person>,
}

/// Who the organizer's mail comes from: the mail account and its sender.
#[derive(Debug, Clone)]
pub(crate) struct Sender {
    pub(crate) account: AccountId,
    pub(crate) from: Mailbox,
}

impl Sender {
    pub(crate) fn person(&self) -> Person {
        Person {
            name: self.from.name.clone(),
            email: self.from.email.to_ascii_lowercase(),
        }
    }
}

/// Mail for the outbox, kept with the queued change of the event until the server has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InvitationMail {
    /// The mail account it goes out from.
    pub(crate) account: AccountId,
    pub(crate) mail: OutgoingMail,
}

/// The attendees of every event of the object that are not the user, each once, in order.
pub(crate) fn others(calendar: &ICalendar, me: &[String]) -> Vec<Person> {
    let mut found: Vec<Person> = Vec::new();
    for person in imip::events(calendar)
        .flat_map(|event| event.properties(&ICalendarProperty::Attendee))
        .filter_map(imip::person)
    {
        if !me.contains(&person.email) && !found.iter().any(|known| known.email == person.email) {
            found.push(person);
        }
    }
    found
}

/// What changing the event from `base` (as its attendees last heard of it; None: they heard
/// nothing) to `new` sends.
pub(crate) fn plan(base: Option<&ICalendar>, new: &ICalendar, me: &[String]) -> Plan {
    let before = base.map_or_else(Vec::new, |base| others(base, me));
    let after = others(new, me);
    let listed =
        |people: &[Person], person: &Person| people.iter().any(|known| known.email == person.email);
    let removed: Vec<Person> = before
        .iter()
        .filter(|person| !listed(&after, person))
        .cloned()
        .collect();
    let added = after.iter().any(|person| !listed(&before, person));
    let significant = added || !removed.is_empty() || base.is_none_or(|base| changed(base, new));
    if !significant {
        return Plan::default();
    }
    let (updated, invited) = after
        .into_iter()
        .partition(|person| listed(&before, person));
    Plan {
        significant,
        invited,
        updated,
        removed,
    }
}

/// Whether a significant property or the set of events (the changed occurrences) differs.
fn changed(base: &ICalendar, new: &ICalendar) -> bool {
    let key = |event: &ICalendarComponent| {
        event
            .property(&ICalendarProperty::RecurrenceId)
            .and_then(|entry| entry.values.first())
            .cloned()
    };
    let old: Vec<&ICalendarComponent> = imip::events(base).collect();
    let current: Vec<&ICalendarComponent> = imip::events(new).collect();
    if old.len() != current.len() {
        return true;
    }
    current.iter().any(|event| {
        let Some(before) = old.iter().find(|before| key(before) == key(event)) else {
            return true;
        };
        SIGNIFICANT.iter().any(|property| {
            let then: Vec<&ICalendarEntry> = before.properties(property).collect();
            let now: Vec<&ICalendarEntry> = event.properties(property).collect();
            then != now
        })
    })
}

/// The highest SEQUENCE of the object's events: other clients raise that of a changed
/// occurrence alone, and the attendees ignore a later mail with a lower one (RFC 5546, 2.1.4).
fn highest_sequence(calendar: &ICalendar) -> i64 {
    imip::events(calendar)
        .filter_map(|event| event.property(&ICalendarProperty::Sequence))
        .filter_map(|entry| entry.values.first()?.as_integer())
        .max()
        .unwrap_or_default()
}

/// The SEQUENCE after a change from `base`: above all of its events for a significant change,
/// else the same (a new event starts at 0).
fn sequence_after(base: Option<&ICalendar>, significant: bool) -> i64 {
    match base {
        Some(base) if significant => highest_sequence(base) + 1,
        Some(base) => imip::sequence(base),
        None => 0,
    }
}

fn events_mut(calendar: &mut ICalendar) -> impl Iterator<Item = &mut ICalendarComponent> {
    calendar
        .components
        .iter_mut()
        .filter(|component| component.component_type == ICalendarComponentType::VEvent)
}

fn set_property(
    component: &mut ICalendarComponent,
    name: ICalendarProperty,
    value: ICalendarValue,
) {
    let position = component
        .entries
        .iter()
        .position(|entry| entry.name == name);
    component.entries.retain(|entry| entry.name != name);
    let at = position
        .unwrap_or(component.entries.len())
        .min(component.entries.len());
    component
        .entries
        .insert(at, ICalendarEntry::new(name).with_value(value));
}

fn set_parameter(entry: &mut ICalendarEntry, parameter: ICalendarParameter) {
    entry.params.retain(|known| known.name != parameter.name);
    entry.params.push(parameter);
}

/// SEQUENCE of every event of the object.
pub(crate) fn set_sequence(calendar: &mut ICalendar, sequence: i64) {
    for event in events_mut(calendar) {
        set_property(
            event,
            ICalendarProperty::Sequence,
            ICalendarValue::Integer(sequence),
        );
    }
}

/// Sets the SEQUENCE of every event after a change from `base` (see [`sequence_after`]), at
/// least `least`.
pub(crate) fn follow_sequence(
    calendar: &mut ICalendar,
    base: Option<&ICalendar>,
    significant: bool,
    least: i64,
) {
    set_sequence(calendar, sequence_after(base, significant).max(least));
    if let Some(base) = base.filter(|_| !significant) {
        keep_occurrence_sequences(calendar, base, least);
    }
}

/// Gives the changed occurrences the SEQUENCE they have in `base` (at least `least`): after a
/// change nobody is told of, theirs may stay above that of the series.
fn keep_occurrence_sequences(calendar: &mut ICalendar, base: &ICalendar, least: i64) {
    for event in events_mut(calendar) {
        let Some(id) = event.property(&ICalendarProperty::RecurrenceId) else {
            continue;
        };
        let kept = imip::events(base)
            .find(|before| {
                before
                    .property(&ICalendarProperty::RecurrenceId)
                    .is_some_and(|known| known.values == id.values)
            })
            .and_then(|before| before.property(&ICalendarProperty::Sequence))
            .and_then(|entry| entry.values.first()?.as_integer());
        if let Some(sequence) = kept {
            set_property(
                event,
                ICalendarProperty::Sequence,
                ICalendarValue::Integer(sequence.max(least)),
            );
        }
    }
}

/// A name without line breaks or other control characters (from a contact or typed).
fn clean(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// An ORGANIZER or ATTENDEE entry for `person`.
fn address_entry(name: ICalendarProperty, person: &Person) -> ICalendarEntry {
    let mut entry = ICalendarEntry::new(name).with_value(ICalendarValue::Uri(Uri::Location(
        format!("mailto:{}", person.email.trim()),
    )));
    if let Some(cn) = person
        .name
        .as_deref()
        .map(clean)
        .filter(|cn| !cn.is_empty())
    {
        entry.add_param(ICalendarParameter::new(ICalendarParameterName::Cn, cn));
    }
    entry
}

/// Makes `attendees` the ATTENDEEs of every event of the object (series and changed
/// occurrences alike): someone already listed in an event keeps their entry there (with their
/// answer); someone new is asked to answer (PARTSTAT=NEEDS-ACTION, RSVP=TRUE).
pub(crate) fn set_attendees(calendar: &mut ICalendar, attendees: &[Person]) {
    for event in events_mut(calendar) {
        let old: Vec<ICalendarEntry> = event
            .entries
            .iter()
            .filter(|entry| entry.name == ICalendarProperty::Attendee)
            .cloned()
            .collect();
        let position = event
            .entries
            .iter()
            .position(|entry| entry.name == ICalendarProperty::Attendee);
        event
            .entries
            .retain(|entry| entry.name != ICalendarProperty::Attendee);
        let mut listed: Vec<String> = Vec::new();
        let mut entries = Vec::new();
        for person in attendees {
            let email = person.email.trim().to_ascii_lowercase();
            if listed.contains(&email) {
                continue;
            }
            listed.push(email.clone());
            let kept = old
                .iter()
                .find(|entry| imip::address(entry).as_deref() == Some(email.as_str()))
                .cloned();
            entries.push(kept.unwrap_or_else(|| {
                let mut entry = address_entry(ICalendarProperty::Attendee, person);
                entry.add_param(ICalendarParameter::new(
                    ICalendarParameterName::Partstat,
                    ICalendarParticipationStatus::NeedsAction,
                ));
                entry.add_param(ICalendarParameter::new(ICalendarParameterName::Rsvp, true));
                entry
            }));
        }
        let at = position
            .unwrap_or(event.entries.len())
            .min(event.entries.len());
        event.entries.splice(at..at, entries);
    }
}

/// Names `organizer` as the ORGANIZER of every event of the object that has none.
pub(crate) fn set_organizer(calendar: &mut ICalendar, organizer: &Person) {
    for event in events_mut(calendar) {
        if !event.has_property(&ICalendarProperty::Organizer) {
            event
                .entries
                .push(address_entry(ICalendarProperty::Organizer, organizer));
        }
    }
}

/// SCHEDULE-AGENT=CLIENT on the ORGANIZER and every ATTENDEE: Hermod mails the invitations,
/// so a scheduling server sends none of its own (RFC 6638, 7.1).
pub(crate) fn client_schedules(calendar: &mut ICalendar) {
    for event in events_mut(calendar) {
        for entry in event.entries.iter_mut().filter(|entry| {
            matches!(
                entry.name,
                ICalendarProperty::Organizer | ICalendarProperty::Attendee
            )
        }) {
            set_parameter(entry, client_agent());
        }
    }
}

/// SCHEDULE-AGENT=CLIENT, which [`client_schedules`] writes.
fn client_agent() -> ICalendarParameter {
    ICalendarParameter::new(
        ICalendarParameterName::ScheduleAgent,
        ICalendarScheduleAgentValue::Client,
    )
}

/// Whether the ORGANIZER or an ATTENDEE of an event has SCHEDULE-AGENT=CLIENT: whoever wrote
/// it tells the attendees, the server does not (RFC 6638, 7.1).
pub(crate) fn client_scheduled(calendar: &ICalendar) -> bool {
    let agent = client_agent();
    imip::events(calendar).any(|event| {
        event.entries.iter().any(|entry| {
            matches!(
                entry.name,
                ICalendarProperty::Organizer | ICalendarProperty::Attendee
            ) && entry.params.contains(&agent)
        })
    })
}

/// Drops SCHEDULE-AGENT=CLIENT from the ORGANIZER and every ATTENDEE: the server delivers the
/// invitations (RFC 6638 scheduling).
pub(crate) fn server_schedules(calendar: &mut ICalendar) {
    let agent = client_agent();
    for event in events_mut(calendar) {
        for entry in event.entries.iter_mut().filter(|entry| {
            matches!(
                entry.name,
                ICalendarProperty::Organizer | ICalendarProperty::Attendee
            )
        }) {
            entry.params.retain(|parameter| *parameter != agent);
        }
    }
}

/// `text` (an iCalendar object) without SCHEDULE-AGENT=CLIENT (see [`server_schedules`]);
/// unchanged if it does not parse.
pub(crate) fn without_client_agent(text: &str) -> String {
    ICalendar::parse(text).map_or_else(
        |_| text.to_owned(),
        |mut calendar| {
            server_schedules(&mut calendar);
            calendar.to_string()
        },
    )
}

/// Drops what is not for the attendees: other clients' private (X-) and unknown properties,
/// COMMENT and ATTACH (which may point at files only the user can reach).
fn without_private_properties(calendar: &mut ICalendar) {
    for component in &mut calendar.components {
        component.entries.retain(|entry| {
            !matches!(
                entry.name,
                ICalendarProperty::Other(_)
                    | ICalendarProperty::Comment
                    | ICalendarProperty::Attach
            )
        });
    }
}

/// Drops the CalDAV scheduling parameters (RFC 6638), which are for the server, not for mail.
fn without_scheduling_parameters(calendar: &mut ICalendar) {
    for component in &mut calendar.components {
        for entry in &mut component.entries {
            entry.params.retain(|parameter| {
                !matches!(
                    parameter.name,
                    ICalendarParameterName::ScheduleAgent
                        | ICalendarParameterName::ScheduleStatus
                        | ICalendarParameterName::ScheduleForceSend
                )
            });
        }
    }
}

fn set_method(calendar: &mut ICalendar, method: ICalendarMethod) {
    if let Some(root) = calendar.components.first_mut() {
        set_property(
            root,
            ICalendarProperty::Method,
            ICalendarValue::Method(method),
        );
        set_property(
            root,
            ICalendarProperty::Prodid,
            ICalendarValue::Text(PRODID.to_owned()),
        );
    }
}

/// The REQUEST for the event: the whole object (series and changed occurrences) without the
/// organizer's alarms.
pub(crate) fn request(calendar: &ICalendar) -> String {
    let mut request = imip::without_alarms(calendar);
    without_scheduling_parameters(&mut request);
    without_private_properties(&mut request);
    set_method(&mut request, ICalendarMethod::Request);
    request.to_string()
}

/// The CANCEL of the whole series for `whom`: with STATUS:CANCELLED if the event is gone
/// (`deleted`), without it if only they are no longer invited (RFC 5546, 3.2.5). None if the
/// object has no event.
pub(crate) fn cancel(
    calendar: &ICalendar,
    whom: &[Person],
    deleted: bool,
    sequence: i64,
    now: i64,
) -> Option<String> {
    let mut cancel = imip::without_alarms(calendar);
    let master = event_edit::master_index(&cancel).or_else(|| {
        cancel
            .components
            .iter()
            .position(|component| component.component_type == ICalendarComponentType::VEvent)
    })?;
    let dropped: Vec<u32> = cancel
        .components
        .iter()
        .enumerate()
        .filter(|(index, component)| {
            component.component_type == ICalendarComponentType::VEvent && *index != master
        })
        .filter_map(|(index, _)| u32::try_from(index).ok())
        .collect();
    cancel.remove_component_ids(&dropped);
    without_scheduling_parameters(&mut cancel);
    without_private_properties(&mut cancel);
    set_method(&mut cancel, ICalendarMethod::Cancel);
    let told: Vec<String> = whom.iter().map(|person| person.email.clone()).collect();
    let event = events_mut(&mut cancel).next()?;
    event.entries.retain(|entry| {
        CANCEL_PROPERTIES.contains(&entry.name)
            || (entry.name == ICalendarProperty::Attendee
                && imip::address(entry).is_some_and(|address| told.contains(&address)))
    });
    for person in whom {
        let listed = event
            .properties(&ICalendarProperty::Attendee)
            .any(|entry| imip::address(entry).as_deref() == Some(person.email.as_str()));
        if !listed {
            event
                .entries
                .push(address_entry(ICalendarProperty::Attendee, person));
        }
    }
    set_property(
        event,
        ICalendarProperty::Sequence,
        ICalendarValue::Integer(sequence),
    );
    set_property(
        event,
        ICalendarProperty::Dtstamp,
        ICalendarValue::PartialDateTime(Box::new(PartialDateTime::from_utc_timestamp(now))),
    );
    if deleted {
        set_property(
            event,
            ICalendarProperty::Status,
            ICalendarValue::Status(ICalendarStatus::Cancelled),
        );
    }
    Some(cancel.to_string())
}

/// The mail a change sends (see [`plan`]): the REQUEST to the newly invited and, apart, to
/// those invited before, and the CANCEL to those removed. `event` is the object as saved.
pub(crate) fn change_mail(
    sender: &Sender,
    plan: &Plan,
    event: &ICalendar,
    now: i64,
) -> Result<Vec<InvitationMail>, Error> {
    let mut mail = Vec::new();
    if !plan.significant {
        return Ok(mail);
    }
    let summary = summary(event);
    let organizer = sender_name(sender);
    let details = details(event);
    let request = request(event);
    if !plan.invited.is_empty() {
        let body = format!("{organizer} invites you to “{summary}”.\n\n{details}");
        mail.push(compose(
            sender,
            &Message {
                to: &plan.invited,
                subject: format!("Invitation: {summary}"),
                body,
                method: "REQUEST",
                calendar: &request,
            },
        )?);
    }
    if !plan.updated.is_empty() {
        let body = format!("{organizer} changed “{summary}”.\n\n{details}");
        mail.push(compose(
            sender,
            &Message {
                to: &plan.updated,
                subject: format!("Updated invitation: {summary}"),
                body,
                method: "REQUEST",
                calendar: &request,
            },
        )?);
    }
    if !plan.removed.is_empty() {
        let sequence = imip::sequence(event);
        let cancel = cancel(event, &plan.removed, false, sequence, now)
            .ok_or_else(|| Error::InvalidEvent("the event cannot be read".to_owned()))?;
        let body = format!("{organizer} removed you from “{summary}”.\n\n{details}");
        mail.push(compose(
            sender,
            &Message {
                to: &plan.removed,
                subject: format!("Cancelled: {summary}"),
                body,
                method: "CANCEL",
                calendar: &cancel,
            },
        )?);
    }
    Ok(mail)
}

/// The CANCEL to everyone in `whom` for the deleted event (`event` as they last heard of it),
/// with SEQUENCE one higher.
pub(crate) fn deletion_mail(
    sender: &Sender,
    whom: &[Person],
    event: &ICalendar,
    now: i64,
) -> Result<Vec<InvitationMail>, Error> {
    if whom.is_empty() {
        return Ok(Vec::new());
    }
    let summary = summary(event);
    let sequence = highest_sequence(event) + 1;
    let cancel = cancel(event, whom, true, sequence, now)
        .ok_or_else(|| Error::InvalidEvent("the event cannot be read".to_owned()))?;
    let body = format!(
        "{} cancelled “{summary}”.\n\n{}",
        sender_name(sender),
        details(event)
    );
    Ok(vec![compose(
        sender,
        &Message {
            to: whom,
            subject: format!("Cancelled: {summary}"),
            body,
            method: "CANCEL",
            calendar: &cancel,
        },
    )?])
}

fn sender_name(sender: &Sender) -> String {
    sender
        .from
        .name
        .as_deref()
        .map(clean)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| sender.from.email.clone())
}

/// The event's title on one line; "Event" if it has none.
fn summary(event: &ICalendar) -> String {
    imip::master(event)
        .and_then(|master| crate::ical::text(master, &ICalendarProperty::Summary))
        .map(|summary| clean(&summary.split_whitespace().collect::<Vec<_>>().join(" ")))
        .filter(|summary| !summary.is_empty())
        .unwrap_or_else(|| "Event".to_owned())
}

/// When and where, and the notes, for the readable part.
fn details(event: &ICalendar) -> String {
    let Some(draft) = event_edit::draft(&event.to_string(), 0, None) else {
        return String::new();
    };
    let day = |text: &str| text.split('T').next().unwrap_or(text).to_owned();
    let time = |text: &str| text.split('T').nth(1).unwrap_or_default().to_owned();
    let mut when = if draft.all_day {
        if draft.start == draft.end {
            draft.start.clone()
        } else {
            format!("{} – {}", draft.start, draft.end)
        }
    } else if day(&draft.start) == day(&draft.end) {
        format!(
            "{} {} – {}",
            day(&draft.start),
            time(&draft.start),
            time(&draft.end)
        )
    } else {
        format!(
            "{} {} – {} {}",
            day(&draft.start),
            time(&draft.start),
            day(&draft.end),
            time(&draft.end)
        )
    };
    if let Some(zone) = &draft.time_zone {
        let _ = write!(when, " ({zone})");
    }
    if draft.repeat.is_some() || draft.custom_repeat {
        when.push_str(", repeating");
    }
    let mut text = format!("When: {when}\n");
    if !draft.location.is_empty() {
        let _ = writeln!(text, "\nWhere: {}", clean(&draft.location));
    }
    if !draft.description.is_empty() {
        let _ = writeln!(text, "\n{}", draft.description);
    }
    text
}

/// One iTIP mail: to whom, its subject and readable text, and the calendar with its method.
struct Message<'a> {
    to: &'a [Person],
    subject: String,
    body: String,
    method: &'a str,
    calendar: &'a str,
}

fn compose(sender: &Sender, message: &Message<'_>) -> Result<InvitationMail, Error> {
    let draft = Draft {
        from: Some(sender.from.clone()),
        to: message
            .to
            .iter()
            .map(|person| Mailbox {
                name: person
                    .name
                    .as_deref()
                    .map(clean)
                    .filter(|name| !name.is_empty()),
                email: person.email.clone(),
            })
            .collect(),
        subject: message.subject.clone(),
        body_markdown: message.body.clone(),
        ..Draft::default()
    };
    let composed = hermod_mime::compose_with_calendar(&draft, message.method, message.calendar)?;
    Ok(InvitationMail {
        account: sender.account.clone(),
        mail: crate::outbox::outgoing_mail(composed, false)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENT: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Org//EN\r\n\
        BEGIN:VEVENT\r\nUID:meeting-1\r\nSEQUENCE:2\r\nDTSTAMP:20260101T000000Z\r\n\
        DTSTART:20270310T100000Z\r\nDTEND:20270310T110000Z\r\nSUMMARY:Planning\r\n\
        LOCATION:Room 1\r\n\
        ORGANIZER;CN=Ada:mailto:ada@example.invalid\r\n\
        ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED:mailto:bob@example.invalid\r\n\
        ATTENDEE;CN=Cleo;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:cleo@example.invalid\r\n\
        BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nDESCRIPTION:x\r\nEND:VALARM\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    fn parsed(text: &str) -> ICalendar {
        ICalendar::parse(text).expect("parses")
    }

    /// The text with its long lines joined again (RFC 5545 folds them at 75 octets).
    fn unfolded(text: &str) -> String {
        text.replace("\r\n ", "").replace("\n ", "")
    }

    fn me() -> Vec<String> {
        vec!["ada@example.invalid".to_owned()]
    }

    fn person(name: &str, email: &str) -> Person {
        Person {
            name: Some(name.to_owned()),
            email: email.to_owned(),
        }
    }

    fn emails(people: &[Person]) -> Vec<&str> {
        people.iter().map(|person| person.email.as_str()).collect()
    }

    fn sender() -> Sender {
        Sender {
            account: AccountId::new("work").expect("account"),
            from: Mailbox {
                name: Some("Ada Lovelace".to_owned()),
                email: "ada@example.invalid".to_owned(),
            },
        }
    }

    #[test]
    fn a_new_event_invites_everyone_but_me() {
        let mut event = parsed(EVENT);
        set_attendees(
            &mut event,
            &[
                person("Bob", "bob@example.invalid"),
                person("Me", "ada@example.invalid"),
            ],
        );
        let plan = plan(None, &event, &me());
        assert!(plan.significant);
        assert_eq!(emails(&plan.invited), ["bob@example.invalid"]);
        assert!(plan.updated.is_empty() && plan.removed.is_empty());
    }

    #[test]
    fn a_reminder_or_an_answer_is_no_significant_change() {
        let base = parsed(EVENT);
        let changed = parsed(
            &EVENT
                .replace("TRIGGER:-PT15M", "TRIGGER:-PT1H")
                .replace("PARTSTAT=NEEDS-ACTION;RSVP=TRUE", "PARTSTAT=DECLINED")
                .replace("SEQUENCE:2", "SEQUENCE:3"),
        );
        let plan = plan(Some(&base), &changed, &me());
        assert_eq!(plan, Plan::default());
        assert_eq!(sequence_after(Some(&base), plan.significant), 2);
    }

    #[test]
    fn a_new_time_updates_everyone_and_raises_the_sequence() {
        let base = parsed(EVENT);
        let moved = parsed(&EVENT.replace("T100000Z", "T120000Z"));
        let plan = plan(Some(&base), &moved, &me());
        assert!(plan.significant);
        assert_eq!(plan.invited, Vec::new());
        assert_eq!(
            emails(&plan.updated),
            ["bob@example.invalid", "cleo@example.invalid"]
        );
        assert_eq!(sequence_after(Some(&base), plan.significant), 3);
        let renamed = parsed(&EVENT.replace("Room 1", "Room 2"));
        assert!(super::plan(Some(&base), &renamed, &me()).significant);
    }

    #[test]
    fn a_change_goes_above_the_sequence_of_a_changed_occurrence() {
        let base = parsed(&EVENT.replace(
            "END:VEVENT\r\nEND:VCALENDAR",
            "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:meeting-1\r\nSEQUENCE:5\r\n\
             RECURRENCE-ID:20270317T100000Z\r\nDTSTART:20270317T130000Z\r\n\
             END:VEVENT\r\nEND:VCALENDAR",
        ));
        assert_eq!(sequence_after(Some(&base), true), 6);
        // Nobody is told: the answers to the last invitation still count.
        assert_eq!(sequence_after(Some(&base), false), 2);
        let mut changed = base.clone();
        set_sequence(&mut changed, 3);
        follow_sequence(&mut changed, Some(&base), false, 0);
        assert_eq!(imip::sequence(&changed), 2);
        assert_eq!(sequence_after(Some(&changed), true), 6);
    }

    #[test]
    fn added_and_removed_attendees_are_told_apart() {
        let base = parsed(EVENT);
        let mut changed = base.clone();
        set_attendees(
            &mut changed,
            &[
                person("Bob", "Bob@Example.invalid"),
                person("Dora", "dora@example.invalid"),
            ],
        );
        let text = unfolded(&changed.to_string());
        assert!(
            text.contains("PARTSTAT=ACCEPTED"),
            "Bob keeps his answer: {text}"
        );
        assert!(
            text.contains("RSVP=TRUE:mailto:dora@example.invalid"),
            "{text}"
        );
        assert!(!text.contains("cleo@"), "{text}");
        let plan = plan(Some(&base), &changed, &me());
        assert_eq!(emails(&plan.invited), ["dora@example.invalid"]);
        assert_eq!(emails(&plan.updated), ["bob@example.invalid"]);
        assert_eq!(emails(&plan.removed), ["cleo@example.invalid"]);
    }

    #[test]
    fn the_stored_event_keeps_the_server_from_scheduling() {
        let mut event =
            parsed(&EVENT.replace("ORGANIZER;CN=Ada:mailto:ada@example.invalid\r\n", ""));
        set_organizer(&mut event, &sender().person());
        client_schedules(&mut event);
        let text = unfolded(&event.to_string());
        assert!(
            text.contains(
                "ORGANIZER;CN=\"Ada Lovelace\";SCHEDULE-AGENT=CLIENT:mailto:ada@example.invalid"
            ),
            "{text}"
        );
        assert_eq!(text.matches("SCHEDULE-AGENT=CLIENT").count(), 3, "{text}");
        assert_eq!(
            imip::organizer(&event).map(|organizer| organizer.email),
            Some("ada@example.invalid".to_owned())
        );
        // The mail does not carry the server's parameters, nor my alarm.
        let request = unfolded(&request(&event));
        assert!(request.contains("METHOD:REQUEST"), "{request}");
        assert!(!request.contains("SCHEDULE-AGENT"), "{request}");
        assert!(!request.contains("VALARM"), "{request}");
        // On a server that schedules, the stamp goes again.
        assert!(client_scheduled(&event));
        server_schedules(&mut event);
        assert!(!client_scheduled(&event));
        assert!(!event.to_string().contains("SCHEDULE-AGENT"));
    }

    #[test]
    fn the_mail_carries_no_private_properties_comments_or_attachments() {
        let private = EVENT.replace(
            "LOCATION",
            "X-APPLE-TRAVEL-ADVISORY-BEHAVIOR:AUTOMATIC\r\nX-MOZ-GENERATION:3\r\n\
             COMMENT:only for me\r\nATTACH:file:///home/ada/notes.pdf\r\nLOCATION",
        );
        let event = ICalendar::parse(&private).expect("event");
        assert!(event.to_string().contains("X-MOZ-GENERATION"));
        for text in [
            request(&event),
            cancel(&event, &[], true, 1, 0).expect("cancel"),
        ] {
            let text = unfolded(&text);
            for dropped in ["X-APPLE", "X-MOZ", "COMMENT", "ATTACH"] {
                assert!(!text.contains(dropped), "{dropped}: {text}");
            }
            assert!(text.contains("LOCATION"), "{text}");
        }
    }

    #[test]
    fn a_cancellation_names_only_those_told_and_marks_a_deleted_event() {
        let series = EVENT
            .replace("LOCATION", "RRULE:FREQ=WEEKLY;COUNT=3\r\nLOCATION")
            .replace(
                "END:VEVENT\r\nEND:VCALENDAR",
                "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:meeting-1\r\nRECURRENCE-ID:20270317T100000Z\r\n\
             DTSTART:20270317T130000Z\r\nDTEND:20270317T140000Z\r\nSUMMARY:Moved\r\n\
             ATTENDEE:mailto:cleo@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR",
            );
        let event = parsed(&series);
        let cleo = [person("Cleo", "cleo@example.invalid")];
        let removed = unfolded(&cancel(&event, &cleo, false, 3, 0).expect("cancel"));
        assert!(removed.contains("METHOD:CANCEL"), "{removed}");
        assert!(removed.contains("SEQUENCE:3"), "{removed}");
        assert!(removed.contains("RRULE"), "the whole series: {removed}");
        assert!(!removed.contains("RECURRENCE-ID"), "{removed}");
        assert!(!removed.contains("bob@"), "{removed}");
        assert!(!removed.contains("STATUS"), "{removed}");
        assert!(!removed.contains("VALARM"), "{removed}");
        let deleted = cancel(&event, &cleo, true, 3, 0).expect("cancel");
        assert!(deleted.contains("STATUS:CANCELLED"), "{deleted}");
    }

    #[test]
    fn the_mail_has_a_readable_part_and_the_calendar_with_its_method() {
        let base = parsed(EVENT);
        let mut changed = parsed(&EVENT.replace("T100000Z", "T120000Z"));
        set_attendees(
            &mut changed,
            &[
                person("Bob", "bob@example.invalid"),
                person("Dora", "dora@example.invalid"),
            ],
        );
        let plan = plan(Some(&base), &changed, &me());
        let mail = change_mail(&sender(), &plan, &changed, 0).expect("mail");
        assert_eq!(mail.len(), 3);
        assert_eq!(mail[0].mail.recipients, ["dora@example.invalid"]);
        assert!(mail[0].mail.raw.contains("Subject: Invitation: Planning"));
        assert!(
            mail[0].mail.raw.contains("invites you to"),
            "{}",
            mail[0].mail.raw
        );
        assert_eq!(mail[1].mail.recipients, ["bob@example.invalid"]);
        assert!(
            mail[1]
                .mail
                .raw
                .contains("Subject: Updated invitation: Planning")
        );
        assert_eq!(mail[2].mail.recipients, ["cleo@example.invalid"]);
        let parts = hermod_mime::calendar_parts(mail[2].mail.raw.as_bytes());
        assert_eq!(parts[0].method.as_deref(), Some("CANCEL"));
        let parts = hermod_mime::calendar_parts(mail[0].mail.raw.as_bytes());
        assert_eq!(parts[0].method.as_deref(), Some("REQUEST"));
        assert!(unfolded(&parts[0].text).contains("dora@example.invalid"));
        assert_eq!(mail[0].account.as_str(), "work");
    }

    #[test]
    fn deleting_cancels_for_everyone_with_the_sequence_raised() {
        let base = parsed(EVENT);
        let deletion = deletion_mail(&sender(), &others(&base, &me()), &base, 0).expect("deletion");
        assert_eq!(deletion.len(), 1);
        assert_eq!(
            deletion[0].mail.recipients,
            ["bob@example.invalid", "cleo@example.invalid"]
        );
        let parts = hermod_mime::calendar_parts(deletion[0].mail.raw.as_bytes());
        assert!(parts[0].text.contains("SEQUENCE:3"), "{}", parts[0].text);
        assert!(
            parts[0].text.contains("STATUS:CANCELLED"),
            "{}",
            parts[0].text
        );
    }
}
