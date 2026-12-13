//! The engine façade for the event editor: an event (or one occurrence) with the fields the
//! editor shows and whether the user may change it; creating, changing and deleting events,
//! a whole series or one occurrence; and answering an invitation in the calendar, for the
//! series or one occurrence. Changes go through `save_event`/`delete_event` (the op queue);
//! answers go through the calendar backend (see `invitations.rs`).
//!
//! Hermod does not send invitations or updates to attendees yet, so the user's own event with
//! other attendees is locked: changing it here would leave them with an outdated copy.

use crate::calendar::{Respond, now};
use crate::connector::Connector;
use crate::dav_queue::{self, Item};
use crate::engine::Engine;
use crate::error::Error;
use crate::event_edit;
use crate::ical::{self, Instance};
use crate::imip;
use crate::invitations::{Answer, ReplyMail, refused};
use calcard::icalendar::{ICalendar, ICalendarProperty};
use hermod_core::AccountId;
use hermod_core::calendar::{CalendarId, EventId};
use hermod_protocol::{Attendee, EventDetails, EventDraft, InvitationResponse, OccurrenceRef};
use hermod_store::{StoredCalendar, StoredEvent};

/// Why a change is refused for someone else's event.
const INVITED: &str = "You were invited to this event; only its organizer can change it.";
/// Why a change is refused for the user's event with attendees.
const ATTENDEES: &str = "This event has attendees, and Hermod cannot send them updates yet; \
     change it in another calendar app so they are told.";
/// Why a deletion is refused for the user's event with attendees.
const ATTENDEES_DELETE: &str = "This event has attendees, and Hermod cannot send them a \
     cancellation yet; delete it in another calendar app so they are told.";

/// Why an event with attendees does not move.
const NOT_MOVABLE: &str = "This event has attendees. Moving it could tell them it was \
     cancelled, so move it in another calendar app.";

/// A stored event with its calendar and parsed object.
struct Loaded {
    event: StoredEvent,
    calendar: StoredCalendar,
    object: ICalendar,
}

impl<C: Connector> Engine<C> {
    /// The event, or one occurrence of it (`occurrence`), with the fields the editor shows.
    pub async fn event_details(
        &self,
        event: EventId,
        occurrence: Option<OccurrenceRef>,
    ) -> Result<EventDetails, Error> {
        let loaded = self.load_event(event).await?;
        let instance = instance(&loaded, occurrence)?;
        let draft = event_edit::draft(&loaded.event.ical, loaded.calendar.id.0, instance.as_ref())
            .ok_or_else(|| Error::InvalidEvent("the event cannot be read".to_owned()))?;
        let me = self.all_own_addresses();
        let pending = self
            .store
            .try_run(move |store| dav_queue::is_pending(store, Item::Event(event)))
            .await?;
        let master = imip::master(&loaded.object);
        let attendees: Vec<Attendee> = master.map_or_else(Vec::new, |event| {
            event
                .properties(&ICalendarProperty::Attendee)
                .filter_map(|entry| {
                    Some(Attendee {
                        person: imip::person(entry)?,
                        participation: imip::participation(entry),
                    })
                })
                .collect()
        });
        let organizer = imip::organizer(&loaded.object);
        let invited = organizer
            .as_ref()
            .is_some_and(|organizer| !me.contains(&organizer.email));
        Ok(EventDetails {
            event: event.0,
            calendar_name: loaded
                .calendar
                .display_name
                .clone()
                .unwrap_or_else(|| loaded.calendar.remote_id.clone()),
            recurring: master.is_some_and(ical::is_recurring),
            changed_occurrence: instance.as_ref().is_some_and(|instance| {
                event_edit::master_index(&loaded.object) != Some(instance.component)
            }),
            my_participation: invited
                .then(|| imip::attendee(&loaded.object, &me).map(imip::participation))
                .flatten(),
            locked: locked(&loaded, &me).map(str::to_owned),
            organizer,
            attendees,
            draft,
            pending,
        })
    }

    /// Creates an event from the editor's fields.
    pub async fn create_event(&self, draft: &EventDraft) -> Result<EventId, Error> {
        let draft = with_weekday(draft);
        let text = event_edit::new_event(&draft, now()).map_err(Error::InvalidEvent)?;
        self.save_event(CalendarId(draft.calendar), None, text)
            .await
    }

    /// Changes the event to the editor's fields: the whole series (`occurrence` None), or one
    /// occurrence of it. A new calendar moves the event (made anew there, deleted here).
    pub async fn update_event(
        &self,
        event: EventId,
        occurrence: Option<OccurrenceRef>,
        draft: &EventDraft,
    ) -> Result<(), Error> {
        let loaded = self.load_event(event).await?;
        self.check_editable(&loaded)?;
        let draft = with_weekday(draft);
        let instance = instance(&loaded, occurrence)?;
        let text = &loaded.event.ical;
        let changed = match &instance {
            Some(instance) if instance.recurrence_id.is_some() => {
                event_edit::edit_occurrence(text, instance, &draft, now())
            }
            _ => event_edit::edit_series(text, &draft, now()),
        }
        .map_err(Error::InvalidEvent)?;
        if draft.calendar == loaded.calendar.id.0 {
            return self
                .save_event(loaded.calendar.id, Some(event), changed)
                .await
                .map(drop);
        }
        if instance.is_some_and(|instance| instance.recurrence_id.is_some()) {
            return Err(Error::InvalidEvent(
                "one occurrence cannot move to another calendar; move the whole series".to_owned(),
            ));
        }
        self.save_event(loaded.calendar.id, Some(event), changed)
            .await?;
        self.move_event(event, CalendarId(draft.calendar))
            .await
            .map(drop)
            .map_err(|error| {
                Error::DavChange(format!(
                    "Your changes were saved, but the event was not moved: {error}"
                ))
            })
    }

    /// Moves the event (a repeating one as the whole series) into another calendar, also one
    /// of another DAV account: here at once; on the servers it is made in the target first, and
    /// only then deleted from the source (see `dav_move.rs`). Events with attendees stay, as
    /// the server could tell the attendees it was cancelled. Returns the event's new id.
    pub async fn move_event(&self, event: EventId, calendar: CalendarId) -> Result<EventId, Error> {
        let loaded = self.load_event(event).await?;
        if !loaded.calendar.read_only && shared(&loaded, &self.all_own_addresses()) {
            return Err(Error::DavChange(NOT_MOVABLE.to_owned()));
        }
        let accounts = self.dav_account_ids();
        let moved = self
            .store
            .try_run(move |store| {
                crate::dav_move::move_item(store, Item::Event(event), calendar.0, &accounts)
            })
            .await?;
        self.nudge_after_move(&moved).await;
        match moved.copy {
            Item::Event(id) => Ok(id),
            Item::Contact(_) => Err(Error::InvalidEvent("the move made no event".to_owned())),
        }
    }

    /// Deletes one occurrence of a series (the whole event if it was the last one).
    pub async fn delete_event_occurrence(
        &self,
        event: EventId,
        occurrence: OccurrenceRef,
    ) -> Result<(), Error> {
        let loaded = self.load_event(event).await?;
        self.check_editable(&loaded)?;
        let instance = instance(&loaded, Some(occurrence))?
            .filter(|instance| instance.recurrence_id.is_some())
            .ok_or_else(|| Error::InvalidEvent("the event does not repeat".to_owned()))?;
        let changed = event_edit::delete_occurrence(&loaded.event.ical, &instance, now())
            .map_err(Error::InvalidEvent)?;
        if !event_edit::has_occurrences(&changed) {
            return self.delete_event(event).await;
        }
        self.save_event(loaded.calendar.id, Some(event), changed)
            .await
            .map(drop)
    }

    /// Answers the invitation in the calendar: for the whole series, or (`occurrence`) one
    /// occurrence of it, whose reply names the occurrence (RECURRENCE-ID) and whose answer
    /// goes into an override in the user's copy.
    pub async fn respond_to_event(
        &self,
        event: EventId,
        occurrence: Option<OccurrenceRef>,
        response: InvitationResponse,
    ) -> Result<(), Error> {
        let loaded = self.load_event(event).await?;
        let addresses = self.all_own_addresses();
        let me = imip::attendee(&loaded.object, &addresses)
            .and_then(imip::person)
            .ok_or_else(|| {
                refused("you are not among the attendees, so there is nothing to answer")
            })?;
        let organizer = imip::organizer(&loaded.object)
            .filter(|organizer| !addresses.contains(&organizer.email))
            .ok_or_else(|| refused("you organize this event; there is nothing to answer"))?;
        let instance =
            instance(&loaded, occurrence)?.filter(|instance| instance.recurrence_id.is_some());
        let (copy, reply) = answered(&loaded, instance.as_ref(), &me.email, response)?;
        let summary = ical_summary(&loaded.object);
        let sending = self.sending_account(&me.email)?;
        let respond = Respond {
            uid: loaded.event.uid.clone().unwrap_or_default(),
            calendar: loaded.calendar,
            event: Some(loaded.event),
            copy: Some(copy),
            reply,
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
        let mail = ReplyMail {
            account: &sending,
            message: None,
            summary: &summary,
        };
        self.send_reply(&mail, &answer).await
    }

    async fn load_event(&self, event: EventId) -> Result<Loaded, Error> {
        let (event, calendar) = self
            .store
            .run(move |store| {
                let event = store.event(event)?;
                let calendar = store.calendar(event.calendar)?;
                Ok((event, calendar))
            })
            .await?;
        let object = ICalendar::parse(&event.ical).map_err(|_| {
            Error::InvalidEvent("the event is no valid iCalendar object".to_owned())
        })?;
        Ok(Loaded {
            event,
            calendar,
            object,
        })
    }

    /// Refuses deleting the user's own event with other attendees: they would not be told.
    /// An event that cannot be read is no one's invitation and may go.
    pub(crate) async fn check_deletable(&self, event: EventId) -> Result<(), Error> {
        let Ok(loaded) = self.load_event(event).await else {
            return Ok(());
        };
        if locked(&loaded, &self.all_own_addresses()) == Some(ATTENDEES) {
            return Err(Error::DavChange(ATTENDEES_DELETE.to_owned()));
        }
        Ok(())
    }

    fn check_editable(&self, loaded: &Loaded) -> Result<(), Error> {
        match locked(loaded, &self.all_own_addresses()) {
            Some(reason) => Err(Error::DavChange(reason.to_owned())),
            None => Ok(()),
        }
    }

    /// The own addresses of every mail account, lowercase.
    fn all_own_addresses(&self) -> Vec<String> {
        self.accounts()
            .iter()
            .filter_map(|summary| {
                AccountId::new(summary.id.clone())
                    .ok()
                    .and_then(|id| self.account(&id).ok())
            })
            .flat_map(|account| Self::own_addresses(&account))
            .collect()
    }

    /// The mail account that has `address` (lowercase) and can send.
    fn sending_account(&self, address: &str) -> Result<AccountId, Error> {
        self.accounts()
            .iter()
            .filter_map(|summary| {
                AccountId::new(summary.id.clone())
                    .ok()
                    .and_then(|id| self.account(&id).ok())
            })
            .find(|account| {
                account.sender.is_some()
                    && account.smtp.is_some()
                    && Self::own_addresses(account)
                        .iter()
                        .any(|own| own == address)
            })
            .map(|account| account.id)
            .ok_or_else(|| {
                refused("no mail account that can send has the address you were invited at")
            })
    }
}

/// The occurrence asked for; an error if the event has none at that time.
fn instance(loaded: &Loaded, occurrence: Option<OccurrenceRef>) -> Result<Option<Instance>, Error> {
    occurrence
        .map(|occurrence| {
            ical::instance_at(&loaded.event.ical, occurrence.start, occurrence.floating).ok_or_else(
                || Error::InvalidEvent("the event has no occurrence at that time".to_owned()),
            )
        })
        .transpose()
}

/// Why the user cannot change the event; None if they can.
fn locked(loaded: &Loaded, me: &[String]) -> Option<&'static str> {
    if loaded.calendar.read_only {
        return Some("This calendar is read-only on the server.");
    }
    let organizer = imip::organizer(&loaded.object)?;
    if !me.contains(&organizer.email) {
        return Some(INVITED);
    }
    let others = imip::master(&loaded.object)?
        .properties(&ICalendarProperty::Attendee)
        .filter_map(imip::person)
        .any(|attendee| !me.contains(&attendee.email));
    others.then_some(ATTENDEES)
}

/// Whether others take part in the event, so that deleting it in one calendar could tell
/// them it was cancelled: an organizer that is not the user, or an attendee in the series or
/// in any changed occurrence, with or without an organizer.
fn shared(loaded: &Loaded, me: &[String]) -> bool {
    imip::organizer(&loaded.object).is_some_and(|organizer| !me.contains(&organizer.email))
        || imip::events(&loaded.object)
            .flat_map(|event| event.properties(&ICalendarProperty::Attendee))
            .filter_map(imip::person)
            .any(|attendee| !me.contains(&attendee.email))
}

/// The user's copy with the answer and the reply: for the series, or for one occurrence.
fn answered(
    loaded: &Loaded,
    instance: Option<&Instance>,
    me: &str,
    response: InvitationResponse,
) -> Result<(String, String), Error> {
    let not_invited = || refused("you are not among the attendees");
    let Some(instance) = instance else {
        let copy = imip::calendar_copy(&loaded.object, me, response).ok_or_else(not_invited)?;
        let reply = imip::reply(&loaded.object, me, response, now()).ok_or_else(not_invited)?;
        return Ok((copy, reply));
    };
    let (with_override, occurrence) =
        event_edit::with_override(&loaded.event.ical, instance).map_err(Error::InvalidEvent)?;
    let copy =
        imip::occurrence_copy(&with_override, me, response, &occurrence).ok_or_else(not_invited)?;
    let single = event_edit::only_occurrence(&with_override, &occurrence);
    let reply = imip::reply(&single, me, response, now()).ok_or_else(not_invited)?;
    Ok((copy, reply))
}

fn ical_summary(object: &ICalendar) -> String {
    imip::master(object)
        .and_then(|event| ical::text(event, &ICalendarProperty::Summary))
        .unwrap_or_else(|| "Event".to_owned())
}

/// A weekly rule without days repeats on the start's weekday.
fn with_weekday(draft: &EventDraft) -> EventDraft {
    let mut draft = draft.clone();
    let day = event_edit::start_weekday(&draft);
    if let Some(repeat) = &mut draft.repeat
        && repeat.frequency == hermod_protocol::Frequency::Weekly
        && repeat.weekdays.is_empty()
        && let Some(day) = day
    {
        repeat.weekdays.push(day);
    }
    draft
}
