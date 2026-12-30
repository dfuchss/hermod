//! iMIP (RFC 6047) and iTIP (RFC 5546) on calendar objects, without I/O: reading what an
//! invitation, cancellation or reply says, and writing the user's copy of an invited event and
//! the reply to its organizer. "Me" is an attendee whose address is one of the account's.

use crate::ical;
use calcard::common::PartialDateTime;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarEntry, ICalendarMethod,
    ICalendarParameter, ICalendarParameterName, ICalendarParameterValue,
    ICalendarParticipationStatus, ICalendarProperty, ICalendarScheduleAgentValue, ICalendarStatus,
    ICalendarValue,
};
use hermod_protocol::{
    EventTime, InvitationMethod, InvitationResponse, Participation, Person, Recurrence,
};

/// A calendar object from a message, with its iTIP method.
#[derive(Debug, Clone)]
pub(crate) struct Scheduling {
    pub(crate) method: InvitationMethod,
    pub(crate) calendar: ICalendar,
}

/// The first calendar part of the message that is an invitation, cancellation or reply.
pub(crate) fn scheduling(raw: &[u8]) -> Option<Scheduling> {
    hermod_mime::calendar_parts(raw)
        .into_iter()
        .find_map(|part| {
            let mut calendar = ICalendar::parse(&part.text).ok()?;
            // METHOD in the object is authoritative; the part's parameter must agree (RFC 6047).
            let named = part.method.as_deref().and_then(method_named);
            let method = match (method_of(&calendar), named) {
                (Some(method), Some(named)) if method != named => return None,
                (method, named) => method.or(named)?,
            };
            let uid = uid(&calendar)?;
            keep_only(&mut calendar, &uid);
            Some(Scheduling { method, calendar })
        })
}

/// Drops the components about other UIDs: one scheduling object is about one event (RFC 5546,
/// 1.4), and the others must not slip into the user's copy or the reply.
fn keep_only(calendar: &mut ICalendar, uid: &str) {
    let others: Vec<u32> = calendar
        .components
        .iter()
        .enumerate()
        .filter(|(_, component)| {
            matches!(
                component.component_type,
                ICalendarComponentType::VEvent
                    | ICalendarComponentType::VTodo
                    | ICalendarComponentType::VJournal
                    | ICalendarComponentType::VFreebusy
            ) && component.uid().map(str::trim) != Some(uid)
        })
        .filter_map(|(index, _)| u32::try_from(index).ok())
        .collect();
    calendar.remove_component_ids(&others);
}

fn method_of(calendar: &ICalendar) -> Option<InvitationMethod> {
    let root = calendar.components.first()?;
    let value = root.property(&ICalendarProperty::Method)?.values.first()?;
    method_named(value.as_text()?)
}

fn method_named(name: &str) -> Option<InvitationMethod> {
    match name.trim().to_ascii_uppercase().as_str() {
        "REQUEST" => Some(InvitationMethod::Request),
        "CANCEL" => Some(InvitationMethod::Cancel),
        "REPLY" => Some(InvitationMethod::Reply),
        _ => None,
    }
}

pub(crate) fn events(calendar: &ICalendar) -> impl Iterator<Item = &ICalendarComponent> {
    calendar
        .components
        .iter()
        .filter(|component| component.component_type == ICalendarComponentType::VEvent)
}

/// The event that describes the whole object: the one without RECURRENCE-ID, else the first.
pub(crate) fn master(calendar: &ICalendar) -> Option<&ICalendarComponent> {
    events(calendar)
        .find(|event| !event.has_property(&ICalendarProperty::RecurrenceId))
        .or_else(|| events(calendar).next())
}

pub(crate) fn uid(calendar: &ICalendar) -> Option<String> {
    master(calendar).and_then(|event| ical::text(event, &ICalendarProperty::Uid))
}

/// SEQUENCE of the master event; 0 if missing.
pub(crate) fn sequence(calendar: &ICalendar) -> i64 {
    master(calendar)
        .and_then(|event| event.property(&ICalendarProperty::Sequence))
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_integer)
        .unwrap_or_default()
}

pub(crate) fn recurrence(calendar: &ICalendar) -> Recurrence {
    match master(calendar) {
        Some(event) if event.has_property(&ICalendarProperty::RecurrenceId) => {
            Recurrence::Occurrence
        }
        Some(event)
            if event.has_property(&ICalendarProperty::Rrule)
                || event.has_property(&ICalendarProperty::Rdate) =>
        {
            Recurrence::Series
        }
        _ => Recurrence::Single,
    }
}

/// Whether the master event is cancelled (STATUS).
pub(crate) fn is_cancelled(calendar: &ICalendar) -> bool {
    master(calendar)
        .and_then(|event| ical::text(event, &ICalendarProperty::Status))
        .is_some_and(|status| status.eq_ignore_ascii_case("CANCELLED"))
}

/// When the event takes place: its first occurrence (from the earliest date on).
pub(crate) fn time(text: &str) -> Option<EventTime> {
    let read = ical::read(text, (i64::MIN / 4, i64::MAX / 4));
    read.occurrences.first().map(|occurrence| EventTime {
        start: occurrence.start,
        end: occurrence.end,
        floating: occurrence.floating,
        all_day: occurrence.all_day,
    })
}

/// The address of an ORGANIZER or ATTENDEE, lowercase; None if it is no email address.
pub(crate) fn address(entry: &ICalendarEntry) -> Option<String> {
    let address = entry.calendar_address()?.trim();
    address.contains('@').then(|| address.to_ascii_lowercase())
}

pub(crate) fn person(entry: &ICalendarEntry) -> Option<Person> {
    let name = entry
        .parameter(&ICalendarParameterName::Cn)
        .and_then(ICalendarParameterValue::as_text)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    Some(Person {
        name,
        email: address(entry)?,
    })
}

pub(crate) fn organizer(calendar: &ICalendar) -> Option<Person> {
    master(calendar)?
        .property(&ICalendarProperty::Organizer)
        .and_then(person)
}

/// PARTSTAT of an attendee; NEEDS-ACTION if missing (the default).
pub(crate) fn participation(entry: &ICalendarEntry) -> Participation {
    match entry.parameter(&ICalendarParameterName::Partstat) {
        Some(ICalendarParameterValue::Partstat(status)) => match status {
            ICalendarParticipationStatus::Accepted => Participation::Accepted,
            ICalendarParticipationStatus::Tentative => Participation::Tentative,
            ICalendarParticipationStatus::Declined => Participation::Declined,
            ICalendarParticipationStatus::Delegated => Participation::Delegated,
            _ => Participation::NeedsAction,
        },
        _ => Participation::NeedsAction,
    }
}

/// The master event's attendee with one of `addresses` (lowercase).
pub(crate) fn attendee<'calendar>(
    calendar: &'calendar ICalendar,
    addresses: &[String],
) -> Option<&'calendar ICalendarEntry> {
    master(calendar)?
        .properties(&ICalendarProperty::Attendee)
        .find(|entry| address(entry).is_some_and(|address| addresses.contains(&address)))
}

/// The first attendee of the master event (a reply names only the one answering).
pub(crate) fn first_attendee(calendar: &ICalendar) -> Option<&ICalendarEntry> {
    master(calendar)?
        .properties(&ICalendarProperty::Attendee)
        .next()
}

fn status_of(response: InvitationResponse) -> ICalendarParticipationStatus {
    match response {
        InvitationResponse::Accept => ICalendarParticipationStatus::Accepted,
        InvitationResponse::Tentative => ICalendarParticipationStatus::Tentative,
        InvitationResponse::Decline => ICalendarParticipationStatus::Declined,
    }
}

fn partstat_of(participation: Participation) -> ICalendarParticipationStatus {
    match participation {
        Participation::NeedsAction => ICalendarParticipationStatus::NeedsAction,
        Participation::Accepted => ICalendarParticipationStatus::Accepted,
        Participation::Tentative => ICalendarParticipationStatus::Tentative,
        Participation::Declined => ICalendarParticipationStatus::Declined,
        Participation::Delegated => ICalendarParticipationStatus::Delegated,
    }
}

fn set_parameter(entry: &mut ICalendarEntry, parameter: ICalendarParameter) {
    entry.params.retain(|known| known.name != parameter.name);
    entry.params.push(parameter);
}

fn set_property(
    component: &mut ICalendarComponent,
    name: ICalendarProperty,
    value: ICalendarValue,
) {
    component.entries.retain(|entry| entry.name != name);
    component
        .entries
        .push(ICalendarEntry::new(name).with_value(value));
}

/// Sets the PARTSTAT of the attendee `who` (lowercase) in every event where it is listed;
/// returns whether it was found. `rsvp_answered` drops the RSVP request.
fn set_partstat(
    calendar: &mut ICalendar,
    who: &str,
    status: &ICalendarParticipationStatus,
    only: Option<&ICalendarValue>,
) -> bool {
    let mut found = false;
    for event in calendar
        .components
        .iter_mut()
        .filter(|component| component.component_type == ICalendarComponentType::VEvent)
        .filter(|event| only.is_none_or(|wanted| recurrence_id(event) == Some(wanted)))
    {
        for entry in event
            .entries
            .iter_mut()
            .filter(|entry| entry.name == ICalendarProperty::Attendee)
            .filter(|entry| address(entry).as_deref() == Some(who))
        {
            set_parameter(
                entry,
                ICalendarParameter::new(ICalendarParameterName::Partstat, status.clone()),
            );
            entry
                .params
                .retain(|parameter| parameter.name != ICalendarParameterName::Rsvp);
            found = true;
        }
    }
    found
}

fn recurrence_id(event: &ICalendarComponent) -> Option<&ICalendarValue> {
    event
        .property(&ICalendarProperty::RecurrenceId)
        .and_then(|entry| entry.values.first())
}

/// The RECURRENCE-ID of the master event of a reply or cancellation of one occurrence.
pub(crate) fn occurrence_id(calendar: &ICalendar) -> Option<ICalendarValue> {
    master(calendar).and_then(recurrence_id).cloned()
}

/// The user's copy of an invited event for their calendar: `base` (the invitation, or the
/// stored copy if that is as new) without METHOD (RFC 4791, 4.1), the user's PARTSTAT set,
/// and SCHEDULE-AGENT=CLIENT on the organizer, so the server does not send a reply of its own
/// (RFC 6638, 7.1): Hermod sends it by mail.
pub(crate) fn calendar_copy(
    base: &ICalendar,
    me: &str,
    response: InvitationResponse,
) -> Option<String> {
    copy_answering(base, me, response, None)
}

/// The user's copy of an organizer's invitation ([`calendar_copy`]) without the organizer's
/// alarms, which are not the user's (a hostile DISPLAY, EMAIL or AUDIO alarm would sync to
/// every device): each event gets the alarms of its counterpart in `own`, the user's stored
/// copy it replaces (the master, or the override with the same RECURRENCE-ID), if any.
pub(crate) fn invited_copy(
    invitation: &ICalendar,
    own: Option<&ICalendar>,
    me: &str,
    response: InvitationResponse,
) -> Option<String> {
    let mut base = without_alarms(invitation);
    if let Some(own) = own {
        keep_alarms(&mut base, own);
    }
    calendar_copy(&base, me, response)
}

/// The user's copy `copy` (an iCalendar object) with the user's (`me`, lowercase) answer
/// taken back (PARTSTAT=NEEDS-ACTION): created first on a server that sends the answer, so
/// that the answer reaches it as a change. None if it does not parse or `me` is not invited.
pub(crate) fn unanswered(copy: &str, me: &str) -> Option<String> {
    let mut calendar = ICalendar::parse(copy).ok()?;
    set_partstat(
        &mut calendar,
        me,
        &ICalendarParticipationStatus::NeedsAction,
        None,
    )
    .then(|| calendar.to_string())
}

/// `calendar` without any VALARM.
pub(crate) fn without_alarms(calendar: &ICalendar) -> ICalendar {
    let mut stripped = calendar.clone();
    let alarms: Vec<u32> = stripped
        .components
        .iter()
        .enumerate()
        .filter(|(_, component)| component.component_type == ICalendarComponentType::VAlarm)
        .filter_map(|(index, _)| u32::try_from(index).ok())
        .collect();
    stripped.remove_component_ids(&alarms);
    stripped
}

/// The VALARMs of the component at `index` of `calendar`.
pub(crate) fn alarms_of(calendar: &ICalendar, index: usize) -> Vec<ICalendarComponent> {
    calendar.components[index]
        .component_ids
        .iter()
        .filter_map(|child| calendar.components.get(*child as usize))
        .filter(|child| child.component_type == ICalendarComponentType::VAlarm)
        .map(|alarm| ICalendarComponent {
            component_ids: Vec::new(),
            ..alarm.clone()
        })
        .collect()
}

/// Adds `alarms` to the component at `index` of `calendar`.
pub(crate) fn add_alarms(calendar: &mut ICalendar, index: usize, alarms: Vec<ICalendarComponent>) {
    for alarm in alarms {
        calendar.components.push(alarm);
        let Ok(id) = u32::try_from(calendar.components.len() - 1) else {
            return;
        };
        calendar.components[index].component_ids.push(id);
    }
}

/// Gives each event of `calendar` the alarms of the event in `own` with the same
/// RECURRENCE-ID (or, for the master, none).
fn keep_alarms(calendar: &mut ICalendar, own: &ICalendar) {
    let events: Vec<(usize, Option<ICalendarValue>)> = calendar
        .components
        .iter()
        .enumerate()
        .filter(|(_, component)| component.component_type == ICalendarComponentType::VEvent)
        .map(|(index, event)| (index, recurrence_id(event).cloned()))
        .collect();
    for (index, wanted) in events {
        let counterpart = own.components.iter().position(|component| {
            component.component_type == ICalendarComponentType::VEvent
                && recurrence_id(component) == wanted.as_ref()
        });
        if let Some(counterpart) = counterpart {
            add_alarms(calendar, index, alarms_of(own, counterpart));
        }
    }
}

/// Like [`calendar_copy`], with the answer only in the override for the occurrence
/// `occurrence` (a RECURRENCE-ID value); the rest of the series keeps the user's answer.
pub(crate) fn occurrence_copy(
    base: &ICalendar,
    me: &str,
    response: InvitationResponse,
    occurrence: &ICalendarValue,
) -> Option<String> {
    copy_answering(base, me, response, Some(occurrence))
}

fn copy_answering(
    base: &ICalendar,
    me: &str,
    response: InvitationResponse,
    only: Option<&ICalendarValue>,
) -> Option<String> {
    let mut copy = base.clone();
    if let Some(root) = copy.components.first_mut() {
        root.entries
            .retain(|entry| entry.name != ICalendarProperty::Method);
    }
    if !set_partstat(&mut copy, me, &status_of(response), only) {
        return None;
    }
    keep_server_from_replying(&mut copy);
    Some(copy.to_string())
}

/// SCHEDULE-AGENT=CLIENT on the ORGANIZER of every event: a scheduling server sends no reply
/// for this copy, also not when it is deleted (RFC 6638, 7.1).
pub(crate) fn keep_server_from_replying(calendar: &mut ICalendar) {
    for event in calendar
        .components
        .iter_mut()
        .filter(|component| component.component_type == ICalendarComponentType::VEvent)
    {
        for organizer in event
            .entries
            .iter_mut()
            .filter(|entry| entry.name == ICalendarProperty::Organizer)
        {
            set_parameter(
                organizer,
                ICalendarParameter::new(
                    ICalendarParameterName::ScheduleAgent,
                    ICalendarScheduleAgentValue::Client,
                ),
            );
        }
    }
}

/// Properties a REPLY keeps of each event (RFC 5546, 3.2.3); ATTENDEE only the user's.
const REPLY_PROPERTIES: [ICalendarProperty; 9] = [
    ICalendarProperty::Uid,
    ICalendarProperty::Sequence,
    ICalendarProperty::RecurrenceId,
    ICalendarProperty::Dtstart,
    ICalendarProperty::Dtend,
    ICalendarProperty::Duration,
    ICalendarProperty::Rrule,
    ICalendarProperty::Summary,
    ICalendarProperty::Organizer,
];

/// The reply to the invitation (METHOD:REPLY): each event with its UID, SEQUENCE and
/// RECURRENCE-ID kept, the user as the only attendee with the answer as PARTSTAT, and a new
/// DTSTAMP (`now`, UTC seconds). Alarms and everything else are left out.
pub(crate) fn reply(
    invitation: &ICalendar,
    me: &str,
    response: InvitationResponse,
    now: i64,
) -> Option<String> {
    let mut reply = invitation.clone();
    let dropped: Vec<u32> = reply
        .components
        .iter()
        .enumerate()
        .filter(|(_, component)| {
            !matches!(
                component.component_type,
                ICalendarComponentType::VCalendar
                    | ICalendarComponentType::VEvent
                    | ICalendarComponentType::VTimezone
                    | ICalendarComponentType::Standard
                    | ICalendarComponentType::Daylight
            )
        })
        .filter_map(|(index, _)| u32::try_from(index).ok())
        .collect();
    reply.remove_component_ids(&dropped);
    if !set_partstat(&mut reply, me, &status_of(response), None) {
        return None;
    }
    for component in &mut reply.components {
        match component.component_type {
            ICalendarComponentType::VCalendar => {
                set_property(
                    component,
                    ICalendarProperty::Method,
                    ICalendarValue::Method(ICalendarMethod::Reply),
                );
                set_property(
                    component,
                    ICalendarProperty::Prodid,
                    ICalendarValue::Text("-//Hermod//Hermod Mail//EN".to_owned()),
                );
            }
            ICalendarComponentType::VEvent => {
                component.entries.retain(|entry| {
                    REPLY_PROPERTIES.contains(&entry.name)
                        || (entry.name == ICalendarProperty::Attendee
                            && address(entry).as_deref() == Some(me))
                });
                set_property(
                    component,
                    ICalendarProperty::Dtstamp,
                    ICalendarValue::PartialDateTime(Box::new(PartialDateTime::from_utc_timestamp(
                        now,
                    ))),
                );
            }
            _ => {}
        }
    }
    Some(reply.to_string())
}

/// The stored copy with every event marked cancelled (STATUS:CANCELLED).
pub(crate) fn mark_cancelled(stored: &ICalendar) -> String {
    let mut copy = stored.clone();
    for event in copy
        .components
        .iter_mut()
        .filter(|component| component.component_type == ICalendarComponentType::VEvent)
    {
        set_property(
            event,
            ICalendarProperty::Status,
            ICalendarValue::Status(ICalendarStatus::Cancelled),
        );
    }
    copy.to_string()
}

/// The organizer's stored event with the attendee's answer from `reply`: in the event of the
/// occurrence the reply is about (its RECURRENCE-ID may be written in another zone than the
/// stored one), else in the master event. None if the attendee is not listed there.
pub(crate) fn apply_answer(
    stored: &ICalendar,
    reply: &ICalendar,
    who: &str,
    answer: Participation,
) -> Option<String> {
    let mut copy = stored.clone();
    let occurrence =
        master(reply).filter(|event| event.has_property(&ICalendarProperty::RecurrenceId));
    let found = match occurrence {
        Some(occurrence) => {
            let wanted = ical::recurrence_time(reply, occurrence)?;
            let stored_id = events(stored)
                .find(|event| {
                    ical::recurrence_time(stored, event).is_some_and(|time| time.is_same(&wanted))
                })
                .and_then(recurrence_id)?;
            set_partstat(&mut copy, who, &partstat_of(answer), Some(stored_id))
        }
        None => set_partstat_in_master(&mut copy, who, &partstat_of(answer)),
    };
    found.then(|| copy.to_string())
}

fn set_partstat_in_master(
    calendar: &mut ICalendar,
    who: &str,
    status: &ICalendarParticipationStatus,
) -> bool {
    let Some(index) = calendar.components.iter().position(|component| {
        component.component_type == ICalendarComponentType::VEvent
            && !component.has_property(&ICalendarProperty::RecurrenceId)
    }) else {
        return false;
    };
    let mut master_only = ICalendar {
        components: vec![calendar.components[index].clone()],
    };
    let found = set_partstat(&mut master_only, who, status, None);
    if let Some(updated) = master_only.components.pop() {
        calendar.components[index] = updated;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVITATION: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Org//EN\r\n\
        METHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:meeting-1\r\nSEQUENCE:2\r\n\
        DTSTAMP:20260101T000000Z\r\nDTSTART:20270310T100000Z\r\nDTEND:20270310T110000Z\r\n\
        SUMMARY:Planning\r\nLOCATION:Room 1\r\nDESCRIPTION:Agenda\r\n\
        ORGANIZER;CN=Olga Organizer:mailto:olga@example.invalid\r\n\
        ATTENDEE;CN=Ada;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:Ada@Example.invalid\r\n\
        ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED:mailto:bob@example.invalid\r\n\
        BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    fn invitation() -> ICalendar {
        ICalendar::parse(INVITATION).expect("invitation")
    }

    fn me() -> Vec<String> {
        vec!["ada@example.invalid".to_owned()]
    }

    #[test]
    fn an_invitation_is_read() {
        let calendar = invitation();
        assert_eq!(method_of(&calendar), Some(InvitationMethod::Request));
        assert_eq!(uid(&calendar).as_deref(), Some("meeting-1"));
        assert_eq!(sequence(&calendar), 2);
        assert_eq!(recurrence(&calendar), Recurrence::Single);
        assert_eq!(
            organizer(&calendar),
            Some(Person {
                name: Some("Olga Organizer".to_owned()),
                email: "olga@example.invalid".to_owned()
            })
        );
        let mine = attendee(&calendar, &me()).expect("invited");
        assert_eq!(participation(mine), Participation::NeedsAction);
        assert_eq!(
            attendee(&calendar, &["eve@example.invalid".to_owned()]),
            None
        );
        let time = time(INVITATION).expect("time");
        assert_eq!(time.end - time.start, 3_600);
    }

    #[test]
    fn the_reply_names_only_me_with_the_answer_and_keeps_uid_and_sequence() {
        let reply = reply(
            &invitation(),
            "ada@example.invalid",
            InvitationResponse::Accept,
            1_800_000_000,
        )
        .expect("reply");
        let parsed = ICalendar::parse(&reply).expect("reply parses");
        assert_eq!(method_of(&parsed), Some(InvitationMethod::Reply));
        assert_eq!(uid(&parsed).as_deref(), Some("meeting-1"));
        assert_eq!(sequence(&parsed), 2);
        let attendees: Vec<_> = master(&parsed)
            .expect("event")
            .properties(&ICalendarProperty::Attendee)
            .collect();
        assert_eq!(attendees.len(), 1);
        assert_eq!(participation(attendees[0]), Participation::Accepted);
        assert!(!attendees[0].has_parameter(&ICalendarParameterName::Rsvp));
        assert!(!reply.contains("VALARM"));
        assert!(!reply.contains("DESCRIPTION"));
        assert!(!reply.contains("bob@"));
        assert!(reply.contains("DTSTAMP:20270115T080000Z"));
        assert!(reply.contains("ORGANIZER"));
    }

    #[test]
    fn my_copy_has_no_method_my_answer_and_the_client_schedules() {
        let copy = invited_copy(
            &invitation(),
            None,
            "ada@example.invalid",
            InvitationResponse::Tentative,
        )
        .expect("copy");
        let parsed = ICalendar::parse(&copy).expect("copy parses");
        assert_eq!(method_of(&parsed), None);
        let mine = attendee(&parsed, &me()).expect("me");
        assert_eq!(participation(mine), Participation::Tentative);
        // The others stay as they are.
        let bob = attendee(&parsed, &["bob@example.invalid".to_owned()]).expect("bob");
        assert_eq!(participation(bob), Participation::Accepted);
        assert!(!copy.contains("VALARM"), "{copy}");
        assert!(copy.contains("SCHEDULE-AGENT=CLIENT"));
        assert_eq!(
            calendar_copy(
                &invitation(),
                "eve@example.invalid",
                InvitationResponse::Accept
            ),
            None
        );
    }

    /// The organizer's alarms are not the user's: none reach the calendar, in the master or
    /// an override; an update keeps the user's own alarm of each event it replaces.
    #[test]
    fn the_organizers_alarms_never_reach_my_copy_and_mine_stay() {
        let series = INVITATION
            .replace(
                "SUMMARY:Planning",
                "RRULE:FREQ=WEEKLY;COUNT=4\r\nSUMMARY:Planning",
            )
            .replace(
                "END:VEVENT\r\nEND:VCALENDAR",
                "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:meeting-1\r\nSEQUENCE:2\r\n\
                 DTSTAMP:20260101T000000Z\r\nRECURRENCE-ID:20270317T100000Z\r\n\
                 DTSTART:20270317T120000Z\r\nDTEND:20270317T130000Z\r\nSUMMARY:Moved\r\n\
                 ORGANIZER:mailto:olga@example.invalid\r\n\
                 ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ada@example.invalid\r\n\
                 BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT5M\r\nSUMMARY:x\r\n\
                 DESCRIPTION:x\r\nATTENDEE:mailto:victim@example.invalid\r\nEND:VALARM\r\n\
                 END:VEVENT\r\nEND:VCALENDAR",
            );
        let invitation = ICalendar::parse(&series).expect("series");
        let accept = |own: Option<&ICalendar>| {
            invited_copy(
                &invitation,
                own,
                "ada@example.invalid",
                InvitationResponse::Accept,
            )
            .expect("copy")
        };
        let fresh = accept(None);
        assert!(!fresh.contains("VALARM"), "{fresh}");
        assert!(fresh.contains("RECURRENCE-ID"), "{fresh}");

        let own = ICalendar::parse(fresh.replace(
            "SUMMARY:Moved\r\n",
            "SUMMARY:Moved\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT42M\r\n\
             DESCRIPTION:mine\r\nEND:VALARM\r\n",
        ))
        .expect("own copy");
        let updated = ICalendar::parse(accept(Some(&own))).expect("updated");
        let alarms: Vec<String> = updated
            .components
            .iter()
            .filter(|component| component.component_type == ICalendarComponentType::VAlarm)
            .map(|alarm| format!("{alarm:?}"))
            .collect();
        assert_eq!(alarms.len(), 1, "{alarms:?}");
        assert!(alarms[0].contains("mine"), "{alarms:?}");
        let event = |overridden: bool| {
            updated
                .components
                .iter()
                .position(|component| {
                    component.component_type == ICalendarComponentType::VEvent
                        && recurrence_id(component).is_some() == overridden
                })
                .expect("event")
        };
        assert_eq!(alarms_of(&updated, event(true)).len(), 1);
        assert_eq!(alarms_of(&updated, event(false)).len(), 0);
    }

    #[test]
    fn a_reply_updates_the_attendee_in_the_organizers_copy() {
        let updated = apply_answer(
            &invitation(),
            &invitation(),
            "bob@example.invalid",
            Participation::Declined,
        )
        .expect("updated");
        let parsed = ICalendar::parse(&updated).expect("parses");
        let bob = attendee(&parsed, &["bob@example.invalid".to_owned()]).expect("bob");
        assert_eq!(participation(bob), Participation::Declined);
        assert_eq!(
            apply_answer(
                &invitation(),
                &invitation(),
                "eve@example.invalid",
                Participation::Accepted
            ),
            None
        );
    }

    /// 17 March 2027, 10:00 UTC is 11:00 in Berlin.
    #[test]
    fn a_reply_to_one_occurrence_finds_it_written_in_another_zone() {
        let stored = |recurrence_id: &str| {
            let series = INVITATION.replace(
                "END:VEVENT\r\nEND:VCALENDAR",
                &format!(
                    "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:meeting-1\r\nSEQUENCE:2\r\n\
                     DTSTAMP:20260101T000000Z\r\n{recurrence_id}\r\n\
                     DTSTART:20270317T120000Z\r\nDTEND:20270317T130000Z\r\n\
                     ORGANIZER:mailto:olga@example.invalid\r\n\
                     ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:bob@example.invalid\r\n\
                     END:VEVENT\r\nEND:VCALENDAR"
                ),
            );
            ICalendar::parse(&series).expect("series")
        };
        let answered = |stored: &ICalendar, recurrence_id: &str| {
            let reply = INVITATION.replace("UID:", &format!("{recurrence_id}\r\nUID:"));
            let reply = ICalendar::parse(&reply).expect("reply");
            let declined = Participation::Declined;
            apply_answer(stored, &reply, "bob@example.invalid", declined)
        };
        let utc = "RECURRENCE-ID:20270317T100000Z";
        let berlin = "RECURRENCE-ID;TZID=Europe/Berlin:20270317T110000";
        for (kept, replied) in [(utc, utc), (utc, berlin), (berlin, utc), (berlin, berlin)] {
            let updated = answered(&stored(kept), replied).expect("the occurrence is found");
            assert_eq!(updated.matches("PARTSTAT=DECLINED").count(), 1, "{updated}");
            // The series keeps its answer.
            assert_eq!(updated.matches("PARTSTAT=ACCEPTED").count(), 1, "{updated}");
        }
        // The same clock time in another zone is another instance.
        let elsewhere = "RECURRENCE-ID;TZID=America/New_York:20270317T110000";
        assert_eq!(answered(&stored(berlin), elsewhere), None);
    }

    fn mail(part_method: &str, calendar: &str) -> Vec<u8> {
        format!(
            "From: olga@example.invalid\r\nSubject: Invitation\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/calendar; method={part_method}; charset=utf-8\r\n\r\n{calendar}"
        )
        .into_bytes()
    }

    #[test]
    fn events_about_other_uids_are_dropped_from_the_invitation() {
        let smuggled = INVITATION.replace(
            "END:VCALENDAR",
            "BEGIN:VEVENT\r\nUID:someone-elses\r\nDTSTAMP:20260101T000000Z\r\n\
             DTSTART:20270311T100000Z\r\nSUMMARY:Smuggled\r\n\
             ATTENDEE:mailto:ada@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR",
        );
        let found = scheduling(&mail("REQUEST", &smuggled)).expect("an invitation");
        assert_eq!(uid(&found.calendar).as_deref(), Some("meeting-1"));
        let copy = calendar_copy(
            &found.calendar,
            "ada@example.invalid",
            InvitationResponse::Accept,
        )
        .expect("copy");
        assert!(
            !copy.contains("someone-elses") && copy.contains("VALARM"),
            "{copy}"
        );
        let reply = reply(
            &found.calendar,
            "ada@example.invalid",
            InvitationResponse::Accept,
            0,
        )
        .expect("reply");
        assert!(!reply.contains("Smuggled"), "{reply}");
    }

    #[test]
    fn a_part_whose_method_contradicts_the_object_is_ignored() {
        assert!(scheduling(&mail("CANCEL", INVITATION)).is_none());
        let found = scheduling(&mail("request", INVITATION)).expect("an invitation");
        assert_eq!(found.method, InvitationMethod::Request);
    }

    #[test]
    fn a_cancelled_copy_is_marked() {
        let cancelled = mark_cancelled(&invitation());
        assert!(is_cancelled(&ICalendar::parse(&cancelled).expect("parses")));
        assert!(!is_cancelled(&invitation()));
    }
}
