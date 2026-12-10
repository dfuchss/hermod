//! The engine façade for invitations in mail (iMIP): what a message's invitation, cancellation
//! or reply says, compared with the user's calendars; answering an invitation (the copy in the
//! calendar first, guarded by its version, then the reply through the outbox); and applying a
//! cancellation or an attendee's reply. Nothing happens without one of these calls: reading a
//! message never changes a calendar.

use crate::calendar::now;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::imip::{self, Scheduling};
use calcard::icalendar::ICalendar;
use hermod_core::calendar::CalendarId;
use hermod_core::{AccountId, MessageId};
use hermod_mime::{Draft, Mailbox, ReplyKind};
use hermod_protocol::{
    AgendaItem, AgendaQuery, CancelAction, EventStatus, Invitation, InvitationMethod,
    InvitationResponse, Participation, Person, Recurrence, StoredCopy,
};
use hermod_store::{StoredCalendar, StoredEvent};

/// Other events listed as conflicts at most.
const MAX_CONFLICTS: usize = 5;

/// The scheduling object of a message and who is asking.
struct Found {
    message: MessageId,
    scheduling: Scheduling,
    uid: String,
    /// The account the message is in.
    account: AccountId,
    /// The account's own addresses, lowercase.
    me: Vec<String>,
    /// The `From` addresses of the message, lowercase.
    senders: Vec<String>,
}

/// The user's answer to an invitation, to mail to the organizer.
struct Answer {
    me: Person,
    organizer: Person,
    response: InvitationResponse,
    /// The iCalendar reply.
    reply: String,
}

/// The copy of the event in the user's calendars.
struct Stored {
    event: StoredEvent,
    calendar: StoredCalendar,
    object: ICalendar,
}

impl<C: Connector> Engine<C> {
    /// The invitation, cancellation or reply in the message, if it has one; conflicts are
    /// looked up for a viewer `utc_offset` seconds east of UTC (for floating times).
    pub async fn invitation(
        &self,
        message: MessageId,
        utc_offset: i32,
    ) -> Result<Option<Invitation>, Error> {
        let Some(found) = self.found(message).await? else {
            return Ok(None);
        };
        let stored = self.stored(&found.uid).await?;
        let mut invitation = describe(&found);
        if let Some(stored) = &stored {
            let sequence = imip::sequence(&stored.object);
            invitation.outdated = sequence > invitation.sequence;
            invitation.stored = Some(stored_copy(&found, stored, sequence));
        }
        if let Some(time) = invitation.time {
            invitation.conflicts = self.conflicts(&found.uid, time, utc_offset).await?;
        }
        Ok(Some(invitation))
    }

    /// Answers the invitation in the message: puts the user's copy with the answer into their
    /// calendar (updating the stored copy, guarded by its version; a new one goes to
    /// `calendar`, else the first calendar; a declined event that is not stored stays out),
    /// then queues the reply to the organizer, sent from the account the message is in.
    pub async fn respond_to_invitation(
        &self,
        message: MessageId,
        response: InvitationResponse,
        calendar: Option<CalendarId>,
    ) -> Result<(), Error> {
        let found = self.expect(message, InvitationMethod::Request).await?;
        let invitation = &found.scheduling.calendar;
        let me = imip::attendee(invitation, &found.me)
            .and_then(imip::person)
            .ok_or_else(|| {
                refused("you are not among the attendees, so there is nothing to answer")
            })?;
        let organizer = imip::organizer(invitation)
            .ok_or_else(|| refused("the invitation names no organizer to answer"))?;
        let stored = self.stored(&found.uid).await?;
        if let Some(stored) = stored {
            self.update_copy(&found, &stored, &me.email, response)
                .await?;
        } else if response != InvitationResponse::Decline {
            let copy = imip::calendar_copy(invitation, &me.email, response)
                .ok_or_else(|| refused("you are not among the attendees"))?;
            let calendar = self.target_calendar(calendar).await?;
            self.save_event(calendar, None, copy).await?;
        }
        let reply = imip::reply(invitation, &me.email, response, now())
            .ok_or_else(|| refused("you are not among the attendees"))?;
        let answer = Answer {
            me,
            organizer,
            response,
            reply,
        };
        self.send_reply(&found, &answer).await
    }

    /// Applies the cancellation in the message to the cancelled event in the user's calendar:
    /// deletes it or marks it cancelled, if the cancellation comes from the event's organizer
    /// and is not older than the stored copy.
    pub async fn apply_cancellation(
        &self,
        message: MessageId,
        action: CancelAction,
    ) -> Result<(), Error> {
        let found = self.expect(message, InvitationMethod::Cancel).await?;
        let cancellation = &found.scheduling.calendar;
        if imip::recurrence(cancellation) == Recurrence::Occurrence {
            return Err(refused(
                "only one occurrence is cancelled; Hermod cannot change single occurrences yet",
            ));
        }
        let stored = self
            .stored(&found.uid)
            .await?
            .ok_or_else(|| refused("the cancelled event is not in your calendars"))?;
        let organizer = imip::organizer(cancellation).map(|person| person.email);
        if organizer.is_none()
            || organizer != imip::organizer(&stored.object).map(|person| person.email)
        {
            return Err(refused(
                "the cancellation does not come from the organizer of the event in your calendar",
            ));
        }
        if imip::sequence(cancellation) < imip::sequence(&stored.object) {
            return Err(refused("the event was updated after this cancellation"));
        }
        match action {
            CancelAction::Remove => self.delete_event(stored.event.id).await,
            CancelAction::MarkCancelled => {
                let cancelled = imip::mark_cancelled(&stored.object);
                self.save_event(stored.calendar.id, Some(stored.event.id), cancelled)
                    .await
                    .map(|_| ())
            }
        }
    }

    /// Applies an attendee's reply in the message to the user's own event: the attendee's
    /// answer is written into it, guarded by its version.
    pub async fn apply_reply(&self, message: MessageId) -> Result<(), Error> {
        let found = self.expect(message, InvitationMethod::Reply).await?;
        let reply = &found.scheduling.calendar;
        let replier = imip::first_attendee(reply)
            .and_then(|entry| Some((imip::person(entry)?, imip::participation(entry))))
            .ok_or_else(|| refused("the reply names no attendee"))?;
        let stored = self
            .stored(&found.uid)
            .await?
            .ok_or_else(|| refused("the event is not in your calendars"))?;
        let organizer = imip::organizer(&stored.object).map(|person| person.email);
        if !organizer.is_some_and(|organizer| found.me.contains(&organizer)) {
            return Err(refused("you are not the organizer of this event"));
        }
        if imip::sequence(reply) < imip::sequence(&stored.object) {
            return Err(refused("the event was updated after this reply"));
        }
        let occurrence = imip::occurrence_id(reply);
        let updated = imip::apply_answer(
            &stored.object,
            &replier.0.email,
            replier.1,
            occurrence.as_ref(),
        )
        .ok_or_else(|| refused("the replying attendee is not invited to the event"))?;
        self.save_event(stored.calendar.id, Some(stored.event.id), updated)
            .await
            .map(|_| ())
    }

    /// The scheduling object of the message and who is asking; None if it has none.
    async fn found(&self, message: MessageId) -> Result<Option<Found>, Error> {
        let raw = self.raw_message(message).await?;
        let location = self
            .store
            .run(move |store| store.message_location(message))
            .await?;
        let me = Self::own_addresses(&self.account(&location.account)?);
        let parsed = tokio::task::spawn_blocking(move || {
            let senders: Vec<String> = hermod_mime::sender_addresses(&raw)
                .into_iter()
                .map(|sender| sender.to_ascii_lowercase())
                .collect();
            imip::scheduling(&raw).map(|scheduling| (scheduling, senders))
        })
        .await
        .map_err(|error| Error::StoreTask(error.to_string()))?;
        Ok(parsed.and_then(|(scheduling, senders)| {
            Some(Found {
                uid: imip::uid(&scheduling.calendar)?,
                scheduling,
                message,
                account: location.account,
                me,
                senders,
            })
        }))
    }

    async fn expect(&self, message: MessageId, method: InvitationMethod) -> Result<Found, Error> {
        self.found(message)
            .await?
            .filter(|found| found.scheduling.method == method)
            .ok_or_else(|| {
                refused(match method {
                    InvitationMethod::Request => "the message holds no invitation",
                    InvitationMethod::Cancel => "the message holds no cancellation",
                    InvitationMethod::Reply => "the message holds no reply to an invitation",
                })
            })
    }

    /// The event with the UID in the calendars of the DAV accounts.
    async fn stored(&self, uid: &str) -> Result<Option<Stored>, Error> {
        let uid = uid.to_owned();
        let accounts = self.dav_account_ids();
        let found = self
            .store
            .run(move |store| {
                for event in store.events_by_uid(&uid)? {
                    let calendar = store.calendar(event.calendar)?;
                    if accounts.contains(&calendar.account) {
                        return Ok(Some((event, calendar)));
                    }
                }
                Ok(None)
            })
            .await?;
        Ok(found.and_then(|(event, calendar)| {
            let object = ICalendar::parse(&event.ical).ok()?;
            Some(Stored {
                event,
                calendar,
                object,
            })
        }))
    }

    /// Updates the stored copy with the user's answer: based on the invitation if it is newer,
    /// else on the stored copy (which may hold more, e.g. later overrides).
    async fn update_copy(
        &self,
        found: &Found,
        stored: &Stored,
        me: &str,
        response: InvitationResponse,
    ) -> Result<(), Error> {
        let invitation = &found.scheduling.calendar;
        // Only the organizer may change the event: anyone else could take over any event
        // in the calendar by its UID.
        let organizer = imip::organizer(invitation).map(|person| person.email);
        if organizer.is_none()
            || organizer != imip::organizer(&stored.object).map(|person| person.email)
        {
            return Err(refused(
                "the invitation does not come from the organizer of the event in your calendar",
            ));
        }
        let stored_sequence = imip::sequence(&stored.object);
        if stored_sequence > imip::sequence(invitation) {
            return Err(refused(
                "the event in your calendar is newer than this invitation",
            ));
        }
        if imip::recurrence(invitation) == Recurrence::Occurrence
            && imip::recurrence(&stored.object) != Recurrence::Occurrence
        {
            return Err(refused(
                "the invitation is about one occurrence of a series in your calendar; Hermod \
                 cannot change single occurrences yet",
            ));
        }
        let base = if stored_sequence == imip::sequence(invitation) {
            &stored.object
        } else {
            invitation
        };
        let copy = imip::calendar_copy(base, me, response)
            .or_else(|| imip::calendar_copy(invitation, me, response))
            .ok_or_else(|| refused("you are not among the attendees"))?;
        self.save_event(stored.calendar.id, Some(stored.event.id), copy)
            .await
            .map(|_| ())
    }

    /// `requested`, else the first calendar of the DAV accounts.
    async fn target_calendar(&self, requested: Option<CalendarId>) -> Result<CalendarId, Error> {
        if let Some(calendar) = requested {
            return Ok(calendar);
        }
        self.calendars()
            .await?
            .first()
            .map(|calendar| CalendarId(calendar.id))
            .ok_or_else(|| {
                refused(
                    "there is no calendar to put the event in; add a DAV account with calendars",
                )
            })
    }

    /// Queues the reply mail to the organizer from the account the invitation came to.
    async fn send_reply(&self, found: &Found, answer: &Answer) -> Result<(), Error> {
        let config = self.account(&found.account)?;
        let (Some(sender), Some(_)) = (&config.sender, &config.smtp) else {
            return Err(Error::NotSendingAccount(found.account.to_string()));
        };
        let summary = imip::master(&found.scheduling.calendar)
            .and_then(|event| {
                crate::ical::text(event, &calcard::icalendar::ICalendarProperty::Summary)
            })
            .unwrap_or_else(|| "Invitation".to_owned());
        let (verb, prefix) = match answer.response {
            InvitationResponse::Accept => ("accepted", "Accepted"),
            InvitationResponse::Tentative => ("tentatively accepted", "Tentative"),
            InvitationResponse::Decline => ("declined", "Declined"),
        };
        let name = sender.name.clone().or_else(|| answer.me.name.clone());
        let draft = Draft {
            from: Some(Mailbox {
                name: name.clone(),
                email: sender.email.clone(),
            }),
            to: vec![Mailbox {
                name: answer.organizer.name.clone(),
                email: answer.organizer.email.clone(),
            }],
            subject: format!("{prefix}: {summary}"),
            body_markdown: format!(
                "{} has {verb} the invitation \"{summary}\".\n",
                name.as_deref().unwrap_or(&answer.me.email)
            ),
            ..Draft::default()
        };
        let composed = hermod_mime::compose_with_calendar(&draft, "REPLY", &answer.reply)?;
        self.enqueue(
            &found.account,
            composed,
            Some((found.message, ReplyKind::Reply)),
            None,
        )
        .await
    }

    /// Other events overlapping `time` (the same UID left out), for a viewer `utc_offset`
    /// seconds east of UTC.
    async fn conflicts(
        &self,
        uid: &str,
        time: hermod_protocol::EventTime,
        utc_offset: i32,
    ) -> Result<Vec<AgendaItem>, Error> {
        let offset = i64::from(utc_offset);
        let query = if time.floating {
            AgendaQuery {
                start: time.start - offset,
                end: time.end - offset,
                local_start: time.start,
                local_end: time.end,
            }
        } else {
            AgendaQuery {
                start: time.start,
                end: time.end,
                local_start: time.start + offset,
                local_end: time.end + offset,
            }
        };
        let uid = uid.to_owned();
        let same: Vec<i64> = self
            .store
            .run(move |store| store.events_by_uid(&uid))
            .await?
            .into_iter()
            .map(|event| event.id.0)
            .collect();
        let mut items = self.agenda(query).await?;
        items.retain(|item| !same.contains(&item.event) && item.status != EventStatus::Cancelled);
        items.truncate(MAX_CONFLICTS);
        Ok(items)
    }
}

fn refused(reason: &str) -> Error {
    Error::Invitation(reason.to_owned())
}

/// What the scheduling object says, before it is compared with the calendars.
fn describe(found: &Found) -> Invitation {
    let calendar = &found.scheduling.calendar;
    let master = imip::master(calendar);
    let text = |property| master.and_then(|event| crate::ical::text(event, &property));
    let organizer = imip::organizer(calendar);
    let mine = imip::attendee(calendar, &found.me);
    let replier = (found.scheduling.method == InvitationMethod::Reply)
        .then(|| imip::first_attendee(calendar))
        .flatten();
    // Who should have sent it: the organizer, or for a reply the attendee answering.
    let expected = match found.scheduling.method {
        InvitationMethod::Reply => replier.and_then(imip::person),
        _ => organizer.clone(),
    };
    Invitation {
        method: found.scheduling.method,
        uid: found.uid.clone(),
        sequence: imip::sequence(calendar),
        summary: text(calcard::icalendar::ICalendarProperty::Summary),
        location: text(calcard::icalendar::ICalendarProperty::Location),
        time: imip::time(&calendar.to_string()),
        recurrence: imip::recurrence(calendar),
        sender_mismatch: !expected.is_some_and(|person| found.senders.contains(&person.email)),
        sender: found.senders.first().cloned(),
        organizer,
        me: mine.and_then(imip::person),
        my_participation: mine.map(imip::participation),
        replier: replier.and_then(imip::person),
        reply: replier.map(imip::participation),
        stored: None,
        outdated: false,
        conflicts: Vec::new(),
    }
}

fn stored_copy(found: &Found, stored: &Stored, sequence: i64) -> StoredCopy {
    let participation: Option<Participation> = match found.scheduling.method {
        InvitationMethod::Reply => imip::first_attendee(&found.scheduling.calendar)
            .and_then(imip::person)
            .and_then(|replier| imip::attendee(&stored.object, &[replier.email]))
            .map(imip::participation),
        _ => imip::attendee(&stored.object, &found.me).map(imip::participation),
    };
    StoredCopy {
        event: stored.event.id.0,
        calendar: stored.calendar.id.0,
        calendar_name: stored
            .calendar
            .display_name
            .clone()
            .unwrap_or_else(|| stored.calendar.remote_id.clone()),
        sequence,
        participation,
        cancelled: imip::is_cancelled(&stored.object),
    }
}
