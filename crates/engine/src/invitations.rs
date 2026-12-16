//! The engine façade for invitations in mail (iMIP): what a message's invitation, cancellation
//! or reply says, compared with the user's calendars; answering an invitation (through the
//! calendar backend: the copy in the calendar, guarded by its version, then the reply as the
//! backend asks, here through the outbox); and applying a
//! cancellation or an attendee's reply. Nothing happens without one of these calls: reading a
//! message never changes a calendar.
//!
//! ORGANIZER and ATTENDEE are whatever the sender wrote. So a message that would change an
//! event already in the calendars (a cancellation, an attendee's answer, an update of the
//! event) acts only if it provably comes from that person: its only `From` address is theirs
//! and its domain is authenticated ([`crate::remote_images::domain_verified`]). Anything else
//! needs the user's explicit override (`allow_unverified`). A new invitation changes nothing
//! stored and works as before, with the sender mismatch warning.

use crate::agenda::writable_calendar;
use crate::calendar::Respond;
use crate::connector::Connector;
use crate::dav_actor::DavCommand;
use crate::dav_queue::{self, Item};
use crate::engine::Engine;
use crate::error::Error;
use crate::event_edit;
use crate::imip::{self, Scheduling};
use crate::organizer;
use calcard::icalendar::{ICalendar, ICalendarProperty};
use hermod_core::calendar::CalendarId;
use hermod_core::{AccountId, MessageId};
use hermod_mime::{Draft, Mailbox, ReplyKind};
use hermod_protocol::unix_now;
use hermod_protocol::{
    AgendaItem, AgendaQuery, CancelAction, EventStatus, Invitation, InvitationMethod,
    InvitationResponse, Participation, Person, Recurrence, StoredCopy,
};
use hermod_store::{StoredCalendar, StoredEvent};
use tokio::sync::oneshot;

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
pub(crate) struct Answer {
    pub(crate) me: Person,
    pub(crate) organizer: Person,
    pub(crate) response: InvitationResponse,
    /// The iCalendar reply.
    pub(crate) reply: String,
}

/// Where a reply mail goes out from: the account, the message it answers (if any) and the
/// event's title.
pub(crate) struct ReplyMail<'a> {
    pub(crate) account: &'a AccountId,
    pub(crate) message: Option<MessageId>,
    pub(crate) summary: &'a str,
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
        if stored.is_none() {
            invitation.target_calendar = self
                .invitation_calendar_id(&found.account)
                .await?
                .map(|calendar| calendar.0);
        }
        if let Some(stored) = &stored {
            let sequence = imip::sequence(&stored.object);
            invitation.outdated = sequence > invitation.sequence;
            invitation.stored = Some(stored_copy(&found, stored, sequence));
            invitation.unverified = changes_stored(&found, stored)
                && !self
                    .sent_by_verified(&found, expected_sender(&found).as_ref())
                    .await?;
        }
        if let Some(time) = invitation.time {
            invitation.conflicts = self.conflicts(&found.uid, time, utc_offset).await?;
        }
        if found.scheduling.method == InvitationMethod::Request
            && let Some(me) = &invitation.me
        {
            invitation.server_answers = self.server_answers(&me.email, stored.as_ref()).await?;
        }
        Ok(Some(invitation))
    }

    /// The calendars whose server sends `me`'s answer (see [`Invitation::server_answers`]):
    /// the stored copy's calendar if it does for that copy (never a read-only one), else
    /// (nothing stored) each writable calendar of the DAV accounts whose server does.
    async fn server_answers(&self, me: &str, stored: Option<&Stored>) -> Result<Vec<i64>, Error> {
        let choices = self.invitation_choices();
        let candidates: Vec<CalendarId> = match stored {
            Some(stored) if stored.calendar.read_only => Vec::new(),
            Some(stored) => vec![stored.calendar.id],
            None => self
                .calendars()
                .await?
                .iter()
                .filter(|calendar| !calendar.read_only)
                .map(|calendar| CalendarId(calendar.id))
                .collect(),
        };
        let object = stored.map(|stored| stored.object.clone());
        let me = me.to_owned();
        self.store
            .try_run(move |store| {
                let mut answering = Vec::new();
                for calendar in candidates {
                    let mode = crate::events::scheduling_of(store, calendar, &choices)?;
                    if crate::events::replies_by_server(&mode, &me, object.as_ref()) {
                        answering.push(calendar.0);
                    }
                }
                Ok(answering)
            })
            .await
    }

    /// Answers the invitation in the message: puts the user's copy with the answer into their
    /// calendar (updating the stored copy, guarded by its version; a new one goes to
    /// `calendar`, else the first calendar; a declined event that is not stored stays out),
    /// then queues the reply to the organizer, sent from the account the message is in. An
    /// update of a stored event from a sender Hermod cannot verify needs `allow_unverified`.
    pub async fn respond_to_invitation(
        &self,
        message: MessageId,
        response: InvitationResponse,
        calendar: Option<CalendarId>,
        allow_unverified: bool,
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
        let reply = imip::reply(invitation, &me.email, response, unix_now())
            .ok_or_else(|| refused("you are not among the attendees"))?;
        let stored = self.stored(&found.uid).await?;
        let summary = summary_of(invitation);
        let mail = ReplyMail {
            account: &found.account,
            message: Some(found.message),
            summary: &summary,
        };
        if declined_by_mail_only(stored.as_ref(), response) {
            let answer = Answer {
                me,
                organizer,
                response,
                reply,
            };
            return self.send_reply(&mail, &answer).await;
        }
        let respond = if let Some(stored) = stored {
            let copy = updated_copy(&found, &stored, &me.email, response)?;
            if changes_stored(&found, &stored) {
                self.require_verified(&found, allow_unverified).await?;
            }
            Respond {
                me: me.email.clone(),
                calendar: stored.calendar,
                event: Some(stored.event),
                uid: found.uid.clone(),
                copy: Some(copy),
                unanswered: None,
                reply,
            }
        } else {
            let calendar = self.target_calendar(calendar, &found.account).await?;
            self.new_copy(&found, (&me.email, response), calendar, reply)
                .await?
        };
        let Some(reply) = self.respond_through_backend(respond).await? else {
            return Ok(());
        };
        let answer = Answer {
            me,
            organizer,
            response,
            reply,
        };
        self.send_reply(&mail, &answer).await
    }

    /// The answer to an invitation not in the calendar yet: a copy with the answer for
    /// `calendar` (none for a decline, which stays out).
    async fn new_copy(
        &self,
        found: &Found,
        (me, response): (&str, InvitationResponse),
        calendar: CalendarId,
        reply: String,
    ) -> Result<Respond, Error> {
        let invitation = &found.scheduling.calendar;
        let copy = (response != InvitationResponse::Decline)
            .then(|| imip::invited_copy(invitation, None, me, response))
            .map(|copy| copy.ok_or_else(|| refused("you are not among the attendees")))
            .transpose()?;
        let calendar = self
            .store
            .run(move |store| store.calendar(calendar))
            .await?;
        Ok(Respond {
            me: me.to_owned(),
            calendar,
            event: None,
            uid: found.uid.clone(),
            copy,
            unanswered: None,
            reply,
        })
    }

    /// Answers through the calendar backend of the event's account (online: the answer must
    /// reach the organizer as it is stored); returns the reply still to mail, if any.
    pub(crate) async fn respond_through_backend(
        &self,
        respond: Respond,
    ) -> Result<Option<String>, Error> {
        let overrides = self.calendar_overrides();
        let choices = self.invitation_choices();
        let calendar = respond.calendar.id;
        let event = respond.event.as_ref().map(|event| event.id);
        let stored = respond
            .event
            .as_ref()
            .and_then(|event| ICalendar::parse(&event.ical).ok());
        let me = respond.me.clone();
        let mode = self
            .store
            .try_run(move |store| {
                writable_calendar(store, calendar, &overrides)?;
                if let Some(event) = event
                    && dav_queue::is_pending(store, Item::Event(event))?
                {
                    return Err(refused(
                        "a change to this event still waits to be saved on the server; \
                         answer once it is saved",
                    ));
                }
                crate::events::scheduling_of(store, calendar, &choices)
            })
            .await?;
        // The server can send the answer only from a copy it gets (a declined invitation
        // that is not stored gets none): else Hermod mails it.
        let by_server =
            respond.copy.is_some() && crate::events::replies_by_server(&mode, &me, stored.as_ref());
        let mut respond = respond;
        if by_server {
            respond.copy = respond
                .copy
                .map(|copy| organizer::without_client_agent(&copy));
            // A new copy goes in unanswered first: the server then replies to the change.
            if respond.event.is_none() {
                respond.unanswered = respond
                    .copy
                    .as_deref()
                    .and_then(|copy| imip::unanswered(copy, &me.to_ascii_lowercase()));
            }
        }
        let account = respond.calendar.account.clone();
        let (reply, response) = oneshot::channel();
        let command = DavCommand::Respond {
            respond: Box::new(respond),
            reply,
        };
        self.send_dav_command(&account, command).await?;
        let reply = response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))??;
        Ok(reply.filter(|_| !by_server))
    }

    /// Applies the cancellation in the message to the cancelled event in the user's calendar:
    /// deletes it or marks it cancelled, if the cancellation comes from the event's organizer
    /// (verified, or `allow_unverified`) and is not older than the stored copy.
    pub async fn apply_cancellation(
        &self,
        message: MessageId,
        action: CancelAction,
        allow_unverified: bool,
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
        // The user's own event (say, the Sent copy of a cancellation Hermod mailed, or one
        // forged in the user's name): applying it would cancel the event for every attendee.
        if organizer.is_some_and(|organizer| found.me.contains(&organizer)) {
            return Err(refused(
                "you organize this event; delete or change it in your calendar instead",
            ));
        }
        if imip::sequence(cancellation) < imip::sequence(&stored.object) {
            return Err(refused("the event was updated after this cancellation"));
        }
        self.require_verified(&found, allow_unverified).await?;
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
    /// answer is written into it, guarded by its version, if the reply comes from that
    /// attendee (verified, or `allow_unverified`).
    pub async fn apply_reply(
        &self,
        message: MessageId,
        allow_unverified: bool,
    ) -> Result<(), Error> {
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
        self.require_verified(&found, allow_unverified).await?;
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

    /// Whether the message provably comes from `expected`: its only `From` address, in an
    /// authenticated domain (looked up once if it was not yet).
    async fn sent_by_verified(
        &self,
        found: &Found,
        expected: Option<&Person>,
    ) -> Result<bool, Error> {
        let Some(expected) = expected else {
            return Ok(false);
        };
        if found.senders.as_slice() != std::slice::from_ref(&expected.email) {
            return Ok(false);
        }
        let authentication = self.verify_domain(found.message).await?;
        Ok(crate::remote_images::domain_verified(&authentication))
    }

    /// Refuses to change a stored event for a message not provably from the organizer (or the
    /// replying attendee), unless the user overrode that.
    async fn require_verified(&self, found: &Found, allow_unverified: bool) -> Result<(), Error> {
        let expected = expected_sender(found);
        if allow_unverified || self.sent_by_verified(found, expected.as_ref()).await? {
            return Ok(());
        }
        let who = expected.map_or_else(|| "the organizer".to_owned(), |person| person.email);
        Err(Error::Invitation(format!(
            "Hermod can't verify this came from {who}, so it does not change your calendar on \
             its own; act on it only if you are sure"
        )))
    }

    /// The scheduling object of the message and who is asking; None if it has none.
    async fn found(&self, message: MessageId) -> Result<Option<Found>, Error> {
        let raw = match self.raw_message(message).await {
            // Not downloaded yet, or too large to read: no invitation to show.
            Err(Error::NotDownloaded(_) | Error::TooLargeToOpen(_)) => return Ok(None),
            raw => raw?,
        };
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

    /// The event with the UID in the calendars of the DAV accounts, its calendar as the user
    /// set it up (read-only also if made so in Hermod, the user's name).
    async fn stored(&self, uid: &str) -> Result<Option<Stored>, Error> {
        let uid = uid.to_owned();
        let overrides = self.calendar_overrides();
        let found = self
            .store
            .run(move |store| {
                for event in store.events_by_uid(&uid)? {
                    let calendar = store.calendar(event.calendar)?;
                    if overrides.has_account(&calendar.account) {
                        return Ok(Some((event, overrides.apply(calendar))));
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

    /// `requested`, else the calendar the mail account `account` chose for invitations (if it
    /// can take the event), else the default or first calendar of the DAV accounts.
    async fn target_calendar(
        &self,
        requested: Option<CalendarId>,
        account: &AccountId,
    ) -> Result<CalendarId, Error> {
        if let Some(calendar) = requested {
            return Ok(calendar);
        }
        if let Some(calendar) = self.invitation_calendar_id(account).await? {
            return Ok(calendar);
        }
        crate::dav_collections::preferred_calendar(&self.calendars().await?)
            .map(CalendarId)
            .ok_or_else(|| {
                refused(
                    "there is no calendar to put the event in; add a DAV account with calendars",
                )
            })
    }

    /// Queues the reply mail to the organizer from the account.
    pub(crate) async fn send_reply(
        &self,
        mail: &ReplyMail<'_>,
        answer: &Answer,
    ) -> Result<(), Error> {
        let config = self.account(mail.account)?;
        let (Some(sender), Some(_)) = (&config.sender, &config.smtp) else {
            return Err(Error::NotSendingAccount(mail.account.to_string()));
        };
        let summary = mail.summary;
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
            mail.account,
            composed,
            mail.message.map(|message| (message, ReplyKind::Reply)),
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

pub(crate) fn refused(reason: &str) -> Error {
    Error::Invitation(reason.to_owned())
}

/// The title of the invitation's event.
fn summary_of(calendar: &ICalendar) -> String {
    imip::master(calendar)
        .and_then(|event| crate::ical::text(event, &ICalendarProperty::Summary))
        .unwrap_or_else(|| "Invitation".to_owned())
}

/// The stored copy with the user's answer: based on the invitation if it is newer, else on
/// the stored copy (which may hold more, e.g. later overrides). An invitation of one
/// occurrence of a stored series becomes (or replaces) the series' override for it.
fn updated_copy(
    found: &Found,
    stored: &Stored,
    me: &str,
    response: InvitationResponse,
) -> Result<String, Error> {
    let invitation = &found.scheduling.calendar;
    // Only the organizer may change the event: anyone else could take over any event in the
    // calendar by its UID.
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
        let occurrence = imip::occurrence_id(invitation)
            .ok_or_else(|| refused("the invitation names no occurrence"))?;
        let merged = event_edit::merge_override(&stored.object, invitation)
            .ok_or_else(|| refused("the occurrence cannot be added to the series"))?;
        return imip::occurrence_copy(&merged, me, response, &occurrence)
            .ok_or_else(|| refused("you are not among the attendees of this occurrence"));
    }
    // The same version: the stored copy, with the user's own alarms, stays as it is; a newer
    // one replaces it without the organizer's alarms but with the user's.
    let own = Some(&stored.object);
    let copy = if stored_sequence == imip::sequence(invitation) {
        imip::calendar_copy(&stored.object, me, response)
    } else {
        imip::invited_copy(invitation, own, me, response)
    };
    copy.or_else(|| imip::invited_copy(invitation, own, me, response))
        .ok_or_else(|| refused("you are not among the attendees"))
}

/// Who should have sent the message: the organizer, or for a reply the attendee answering.
fn expected_sender(found: &Found) -> Option<Person> {
    let calendar = &found.scheduling.calendar;
    match found.scheduling.method {
        InvitationMethod::Reply => imip::first_attendee(calendar).and_then(imip::person),
        InvitationMethod::Request | InvitationMethod::Cancel => imip::organizer(calendar),
    }
}

/// Whether acting on the message changes the stored event: a cancellation, an attendee's
/// answer, or an invitation newer than the stored copy or bringing an occurrence into it (an
/// answer to the same version keeps the stored event as it is).
fn changes_stored(found: &Found, stored: &Stored) -> bool {
    let calendar = &found.scheduling.calendar;
    match found.scheduling.method {
        InvitationMethod::Cancel | InvitationMethod::Reply => true,
        InvitationMethod::Request => {
            imip::sequence(calendar) > imip::sequence(&stored.object)
                || (imip::recurrence(calendar) == Recurrence::Occurrence
                    && imip::recurrence(&stored.object) != Recurrence::Occurrence)
        }
    }
}

/// Whether answering `response` only mails the reply: a decline of an invitation that is not
/// in the calendars (it stays out) or whose copy is in a read-only one (that stays as it is),
/// also without a calendar Hermod can write to.
fn declined_by_mail_only(stored: Option<&Stored>, response: InvitationResponse) -> bool {
    response == InvitationResponse::Decline && stored.is_none_or(|stored| stored.calendar.read_only)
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
    let expected = expected_sender(found);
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
        unverified: false,
        conflicts: Vec::new(),
        target_calendar: None,
        server_answers: Vec::new(),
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
