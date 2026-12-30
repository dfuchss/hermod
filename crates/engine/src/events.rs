//! The engine façade for the event editor: an event (or one occurrence) with the fields the
//! editor shows and whether the user may change it; creating, changing and deleting events,
//! a whole series or one occurrence; and answering an invitation in the calendar, for the
//! series or one occurrence. Changes go through `save_event`/`delete_event` (the op queue);
//! answers go through the calendar backend (see `invitations.rs`).
//!
//! The user's own event with attendees (its ORGANIZER is one of the user's addresses) tells
//! them of every change by mail (see `organizer.rs`): the mail waits with the queued change
//! and goes to the outbox once the server has the change. Someone else's invitation cannot be
//! changed here, and nothing is ever sent for it but the user's answer.

use crate::calendar::Respond;
use crate::connector::Connector;
use crate::dav_queue::{self, Invitations, Item, Rebuild as _};
use crate::engine::Engine;
use crate::error::Error;
use crate::event_edit;
use crate::ical::{self, Instance};
use crate::imip;
use crate::invitations::{Answer, ReplyMail, refused};
use crate::organizer::{self, InvitationMail, Plan, Sender};
use calcard::icalendar::{ICalendar, ICalendarProperty};
use hermod_core::AccountId;
use hermod_core::calendar::{CalendarId, EventId, Scheduling};
use hermod_mime::Mailbox;
use hermod_protocol::unix_now;
use hermod_protocol::{
    AnswerSender, Attendee, EventDetails, EventDraft, InvitationPlan, InvitationResponse,
    InvitationsBy, OccurrenceRef, Person,
};
use hermod_store::{Store, StoredCalendar, StoredEvent};

/// Why a change is refused for someone else's event.
const INVITED: &str = "You were invited to this event; only its organizer can change it.";

/// Why an event with attendees does not move.
const NOT_MOVABLE: &str = "This event has attendees. Moving it could tell them it was \
     cancelled, so move it in another calendar app.";

/// A stored event with its calendar (as the user set it up, see `calendar_overrides.rs`) and
/// parsed object.
struct Loaded {
    event: StoredEvent,
    calendar: StoredCalendar,
    /// The user made the calendar read-only in Hermod.
    read_only_here: bool,
    object: ICalendar,
    /// Who tells the attendees for the calendar's account.
    scheduling: Mode,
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
        let me = self.all_own_addresses().await?;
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
        let invited = invited(&loaded.object, &me);
        let by_server = invited
            && imip::attendee(&loaded.object, &me)
                .and_then(imip::person)
                .is_some_and(|mine| {
                    replies_by_server(&loaded.scheduling, &mine.email, Some(&loaded.object))
                });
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
            answered_by: if loaded.calendar.read_only {
                AnswerSender::DeclineOnly
            } else if by_server {
                AnswerSender::Server
            } else {
                AnswerSender::Hermod
            },
        })
    }

    /// Creates an event from the editor's fields; with attendees, the user organizes it and
    /// they are invited once the server has it.
    pub async fn create_event(&self, draft: &EventDraft) -> Result<EventId, Error> {
        let change = self.created(draft).await?;
        self.save_change(change).await
    }

    /// Changes the event to the editor's fields: the whole series (`occurrence` None), or one
    /// occurrence of it. A new calendar moves the event (made anew there, deleted here). The
    /// user's own event with attendees tells them of a significant change once the server has
    /// it.
    pub async fn update_event(
        &self,
        event: EventId,
        occurrence: Option<OccurrenceRef>,
        draft: &EventDraft,
    ) -> Result<(), Error> {
        let loaded = self.load_event(event).await?;
        self.check_editable(&loaded).await?;
        let (change, one_occurrence) = self.updated(&loaded, occurrence, draft)?;
        if draft.calendar == loaded.calendar.id.0 {
            return self.save_change(change).await.map(drop);
        }
        if one_occurrence {
            return Err(Error::InvalidEvent(
                "one occurrence cannot move to another calendar; move the whole series".to_owned(),
            ));
        }
        // Refused before anything is saved: a save first would tell the attendees of a change
        // the user never confirmed, and the move would be refused anyway.
        let me = self.all_own_addresses().await?;
        let changed = ICalendar::parse(&change.text).map_err(|_| {
            Error::InvalidEvent("the event is no valid iCalendar object".to_owned())
        })?;
        if shared(&loaded.object, &me) || shared(&changed, &me) {
            return Err(Error::DavChange(NOT_MOVABLE.to_owned()));
        }
        self.save_change(change).await?;
        self.move_event(event, CalendarId(draft.calendar))
            .await
            .map(drop)
            .map_err(|error| {
                Error::DavChange(format!(
                    "Your changes were saved, but the event was not moved: {error}"
                ))
            })
    }

    /// The mail saving the editor's fields (`draft`), deleting one occurrence (`draft` None,
    /// `occurrence` given) or deleting the event (both None) would send, for the user to
    /// confirm; nothing is changed.
    pub async fn invitation_plan(
        &self,
        event: Option<EventId>,
        occurrence: Option<OccurrenceRef>,
        draft: Option<&EventDraft>,
    ) -> Result<InvitationPlan, Error> {
        let change = match (event, draft) {
            (None, Some(draft)) => self.created(draft).await?,
            (Some(event), Some(draft)) => {
                let loaded = self.load_event(event).await?;
                self.check_editable(&loaded).await?;
                self.updated(&loaded, occurrence, draft)?.0
            }
            (Some(event), None) => {
                let loaded = self.load_event(event).await?;
                if occurrence.is_none() {
                    return self.deletion_plan(&loaded).await;
                }
                self.check_editable(&loaded).await?;
                without_occurrence(&loaded, occurrence)?
            }
            (None, None) => return Ok(InvitationPlan::default()),
        };
        let organizing = self.organizing(&change.text).await?;
        let Some(organizing) = organizing else {
            return Ok(InvitationPlan::default());
        };
        let from = organizing.sender.as_ref().map(Sender::person);
        let prepared = self
            .store
            .try_run(move |store| {
                organizing.prepare(store, (change.calendar, change.event), change.text, false)
            })
            .await?;
        let organizer_unknown = prepared.organizer_unknown();
        let planned = prepared.plan;
        Ok(InvitationPlan {
            from: (planned.significant && !prepared.server)
                .then_some(from)
                .flatten(),
            invited: planned.invited,
            updated: planned.updated,
            cancelled: planned.removed,
            by_server: prepared.server,
            organizer_unknown: planned.significant && organizer_unknown,
            as_calendar_owner: prepared.mode.google,
        })
    }

    /// The cancellations deleting the event would send.
    async fn deletion_plan(&self, loaded: &Loaded) -> Result<InvitationPlan, Error> {
        let Some(organizing) = self.organizing(&loaded.event.ical).await? else {
            return Ok(InvitationPlan::default());
        };
        let from = organizing.sender.as_ref().map(Sender::person);
        let event = loaded.event.id;
        let (whom, by_server) = self
            .store
            .try_run(move |store| {
                let stored = store.event(event)?;
                if stored.remote_id.starts_with(dav_queue::PENDING) {
                    // The server never had it: nobody heard of it.
                    return Ok((Vec::new(), false));
                }
                let (base, whom) = organizing.told(store, &stored)?;
                let by_server = !organizing.mails_cancellation(store, &stored, base.as_ref())?;
                Ok((whom, by_server))
            })
            .await?;
        Ok(InvitationPlan {
            from: (!whom.is_empty() && !by_server).then_some(from).flatten(),
            cancelled: whom,
            by_server,
            ..InvitationPlan::default()
        })
    }

    /// A new event as the editor's fields make it: with attendees, organized by the identity
    /// that sends for its calendar.
    async fn created(&self, draft: &EventDraft) -> Result<Change, Error> {
        let draft = with_weekday(draft);
        let mut text = event_edit::new_event(&draft, unix_now()).map_err(Error::InvalidEvent)?;
        let calendar = CalendarId(draft.calendar);
        // Only the mail accounts' addresses: an attendee at a calendar address is still
        // written (see the backlog on own addresses among the attendees).
        let me = self.mail_addresses();
        if draft
            .attendees
            .iter()
            .any(|person| !me.contains(&person.email.trim().to_ascii_lowercase()))
        {
            let choices = self.invitation_choices();
            let (stored, scheduling) = self
                .store
                .try_run(move |store| {
                    let stored = store.calendar(calendar)?;
                    let scheduling = scheduling_of(store, calendar, &choices)?;
                    Ok((stored, scheduling))
                })
                .await?;
            let organizer = self.organizer_for(&stored, &scheduling)?.person();
            text = with_attendees(&text, &draft.attendees, &organizer)?;
        }
        Ok(Change {
            calendar,
            event: None,
            text,
        })
    }

    /// The stored event as the editor's fields change it (the series, or one occurrence),
    /// and whether only one occurrence changes. Attendees are those of the series; a change
    /// of one occurrence keeps them.
    fn updated(
        &self,
        loaded: &Loaded,
        occurrence: Option<OccurrenceRef>,
        draft: &EventDraft,
    ) -> Result<(Change, bool), Error> {
        let draft = with_weekday(draft);
        let instance = instance(loaded, occurrence)?;
        let text = &loaded.event.ical;
        let one_occurrence = instance
            .as_ref()
            .is_some_and(|instance| instance.recurrence_id.is_some());
        let mut changed = match &instance {
            Some(instance) if instance.recurrence_id.is_some() => {
                event_edit::edit_occurrence(text, instance, &draft, unix_now())
            }
            _ => event_edit::edit_series(text, &draft, unix_now()),
        }
        .map_err(Error::InvalidEvent)?;
        // The attendees are written only if the user changed them: an untouched list keeps
        // what other apps wrote (say, an attendee of one changed occurrence).
        let addresses = |people: &[Person]| {
            let mut found: Vec<String> = people
                .iter()
                .map(|person| person.email.trim().to_ascii_lowercase())
                .collect();
            found.sort();
            found.dedup();
            found
        };
        let listed: Vec<Person> = imip::master(&loaded.object).map_or_else(Vec::new, |master| {
            master
                .properties(&ICalendarProperty::Attendee)
                .filter_map(imip::person)
                .collect()
        });
        if !one_occurrence && addresses(&draft.attendees) != addresses(&listed) {
            let organizer = match imip::organizer(&loaded.object) {
                Some(organizer) => organizer,
                None => self
                    .organizer_for(&loaded.calendar, &loaded.scheduling)?
                    .person(),
            };
            changed = with_attendees(&changed, &draft.attendees, &organizer)?;
        }
        Ok((
            Change {
                calendar: loaded.calendar.id,
                event: Some(loaded.event.id),
                text: changed,
            },
            one_occurrence,
        ))
    }

    /// Saves the change; for the user's own event with attendees with the mail that tells
    /// them (see [`Organizing::prepare`]), and asks the mail account to send it once the
    /// server has the change.
    async fn save_change(&self, change: Change) -> Result<EventId, Error> {
        let organizing = self.organizing(&change.text).await?;
        self.store_event(change.calendar, change.event, change.text, organizing)
            .await
    }

    /// The user's own event per the ORGANIZER of `text`: who "me" is and who sends for it.
    /// None if someone else (or nobody) organizes it.
    /// Who sends the invitations and answers for each DAV account, as the user chose.
    pub(crate) fn invitation_choices(&self) -> Choices {
        self.config()
            .dav
            .iter()
            .map(|account| {
                let google = hermod_dav::is_google_url(&account.url);
                (account.id.clone(), account.invitations_by, google)
            })
            .collect()
    }

    async fn organizing(&self, text: &str) -> Result<Option<Organizing>, Error> {
        let Some(organizer) = ICalendar::parse(text)
            .ok()
            .and_then(|object| imip::organizer(&object))
        else {
            return Ok(None);
        };
        if !self.all_own_addresses().await?.contains(&organizer.email) {
            return Ok(None);
        }
        // Who "me" is among its attendees: the mail accounts' addresses and the organizer, not
        // every calendar address (another of the user's mailboxes may well be invited).
        let mut me = self.mail_addresses();
        if !me.contains(&organizer.email) {
            me.push(organizer.email.clone());
        }
        Ok(Some(Organizing {
            // None for a calendar address no mail account sends from: the server tells the
            // attendees if it schedules for it, else a change that needs mail is refused.
            sender: self.sender_with(&organizer.email),
            me,
            now: unix_now(),
            least_sequence: 0,
            choices: self.invitation_choices(),
        }))
    }

    /// Who organizes a new event: on a server that schedules, a mail account that can send
    /// from one of the user's calendar addresses there (so that the server schedules for it);
    /// else (and if none can) the mail account whose address is the login of the calendar's
    /// DAV account, else the first mail account that can send, and Hermod mails.
    fn organizer_for(&self, calendar: &StoredCalendar, scheduling: &Mode) -> Result<Sender, Error> {
        let login = self.dav_account(&calendar.account).map_or_else(
            |_| String::new(),
            |account| account.username.trim().to_ascii_lowercase(),
        );
        let senders: Vec<Sender> = self
            .account_configs()
            .iter()
            .filter(|account| account.smtp.is_some())
            .filter_map(sender_of)
            .collect();
        let address = |sender: &Sender| sender.from.email.to_ascii_lowercase();
        let first = |candidates: Vec<&Sender>| {
            candidates
                .iter()
                .find(|sender| address(sender) == login)
                .or_else(|| candidates.first())
                .map(|sender| (*sender).clone())
        };
        let scheduled = senders
            .iter()
            .filter(|sender| {
                scheduling.server
                    && scheduling
                        .addresses
                        .as_ref()
                        .is_some_and(|addresses| addresses.contains(&address(sender)))
            })
            .collect();
        first(scheduled)
            .or_else(|| first(senders.iter().collect()))
            .ok_or_else(|| {
                refused("add a mail account that can send mail to invite people to events")
            })
    }

    /// The mail account that can send and has `address` (lowercase), as the sender.
    fn sender_with(&self, address: &str) -> Option<Sender> {
        self.account_configs()
            .iter()
            .filter(|account| account.smtp.is_some())
            .find(|account| {
                Self::own_addresses(account)
                    .iter()
                    .any(|own| own == address)
            })
            .and_then(sender_of)
    }

    /// Moves the event (a repeating one as the whole series) into another calendar, also one
    /// of another DAV account: here at once; on the servers it is made in the target first, and
    /// only then deleted from the source (see `dav_move.rs`). Events with attendees stay, as
    /// the server could tell the attendees it was cancelled. Returns the event's new id.
    pub async fn move_event(&self, event: EventId, calendar: CalendarId) -> Result<EventId, Error> {
        let loaded = self.load_event(event).await?;
        let me = self.all_own_addresses().await?;
        if !loaded.calendar.read_only && shared(&loaded.object, &me) {
            return Err(Error::DavChange(NOT_MOVABLE.to_owned()));
        }
        let accounts = self.dav_account_ids();
        let overrides = self.calendar_overrides();
        let moved = self
            .store
            .try_run(move |store| {
                crate::dav_move::move_item(
                    store,
                    Item::Event(event),
                    calendar.0,
                    &accounts,
                    &overrides,
                )
            })
            .await?;
        self.nudge_after_move(&moved).await;
        match moved.copy {
            Item::Event(id) => Ok(id),
            Item::Contact(_) => Err(Error::InvalidEvent("the move made no event".to_owned())),
        }
    }

    /// Deletes one occurrence of a series (the whole event if it was the last one); the
    /// attendees of the user's own event get the series without it.
    pub async fn delete_event_occurrence(
        &self,
        event: EventId,
        occurrence: OccurrenceRef,
    ) -> Result<(), Error> {
        let loaded = self.load_event(event).await?;
        self.check_editable(&loaded).await?;
        let change = without_occurrence(&loaded, Some(occurrence))?;
        if !event_edit::has_occurrences(&change.text) {
            return self.delete_event(event).await;
        }
        self.save_change(change).await.map(drop)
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
        let addresses = self.all_own_addresses().await?;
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
        if loaded.calendar.read_only && response == InvitationResponse::Decline {
            // The copy in a read-only calendar stays as it is: only the reply goes, by mail.
            let sending = self.sending_account(&me.email)?;
            let answer = Answer {
                me,
                organizer,
                response,
                reply,
            };
            return self.mail_answer(&sending, &summary, &answer).await;
        }
        // A mail account is needed only if Hermod mails the reply; then it is asked for before
        // the copy changes. The server sends it without one.
        let by_server = replies_by_server(&loaded.scheduling, &me.email, Some(&loaded.object));
        let sending = match self.sending_account(&me.email) {
            Ok(sending) => Some(sending),
            Err(_) if by_server => None,
            Err(error) => return Err(error),
        };
        let respond = Respond {
            me: me.email.clone(),
            uid: loaded.event.uid.clone().unwrap_or_default(),
            calendar: loaded.calendar,
            event: Some(loaded.event),
            copy: Some(copy),
            unanswered: None,
            reply,
        };
        let Some(reply) = self.respond_through_backend(respond).await? else {
            return Ok(());
        };
        let sending = sending.ok_or_else(|| {
            refused("no mail account that can send has the address you were invited at")
        })?;
        let answer = Answer {
            me,
            organizer,
            response,
            reply,
        };
        self.mail_answer(&sending, &summary, &answer).await
    }

    /// Mails the user's `answer` to an invitation from `sending`.
    async fn mail_answer(
        &self,
        sending: &AccountId,
        summary: &str,
        answer: &Answer,
    ) -> Result<(), Error> {
        let mail = ReplyMail {
            account: sending,
            message: None,
            summary,
        };
        self.send_reply(&mail, answer).await
    }

    async fn load_event(&self, event: EventId) -> Result<Loaded, Error> {
        let choices = self.invitation_choices();
        let overrides = self.calendar_overrides();
        let (event, calendar, read_only_here, scheduling) = self
            .store
            .try_run(move |store| {
                let event = store.event(event)?;
                let calendar = overrides.apply(store.calendar(event.calendar)?);
                let here = overrides.read_only_here(&calendar);
                let scheduling = scheduling_of(store, calendar.id, &choices)?;
                Ok((event, calendar, here, scheduling))
            })
            .await?;
        let object = ICalendar::parse(&event.ical).map_err(|_| {
            Error::InvalidEvent("the event is no valid iCalendar object".to_owned())
        })?;
        Ok(Loaded {
            event,
            calendar,
            read_only_here,
            object,
            scheduling,
        })
    }

    /// The user's own event `event`: who sends its cancellations. None if someone else (or
    /// nobody) organizes it.
    pub(crate) async fn organizing_event(
        &self,
        event: EventId,
    ) -> Result<Option<Organizing>, Error> {
        let Ok(loaded) = self.load_event(event).await else {
            // An event that cannot be read is no one's invitation.
            return Ok(None);
        };
        self.organizing(&loaded.event.ical).await
    }

    async fn check_editable(&self, loaded: &Loaded) -> Result<(), Error> {
        match locked(loaded, &self.all_own_addresses().await?) {
            Some(reason) => Err(Error::DavChange(reason.to_owned())),
            None => Ok(()),
        }
    }

    /// The user's own addresses, lowercase: those of every mail account, and of every DAV
    /// account its login if that is an email address and the user's calendar addresses on its
    /// server (the `calendar-user-address-set` the last discovery found). So an event the user
    /// organizes is theirs also with only a calendar account for that address.
    async fn all_own_addresses(&self) -> Result<Vec<String>, Error> {
        let accounts = self.config().dav;
        let logins: Vec<String> = accounts
            .iter()
            .map(|account| account.username.clone())
            .collect();
        let ids: Vec<AccountId> = accounts.into_iter().map(|account| account.id).collect();
        let calendar = self
            .store
            .try_run(move |store| {
                let mut found = Vec::new();
                for id in &ids {
                    if let Some(scheduling) = store.scheduling(id)? {
                        found.extend(scheduling.addresses);
                    }
                }
                Ok(found)
            })
            .await?;
        Ok(own_with(
            self.mail_addresses(),
            logins.iter().chain(&calendar),
        ))
    }

    /// The own addresses of every mail account, lowercase.
    fn mail_addresses(&self) -> Vec<String> {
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

/// The stored event without one occurrence (an EXDATE on the series).
fn without_occurrence(loaded: &Loaded, occurrence: Option<OccurrenceRef>) -> Result<Change, Error> {
    let instance = instance(loaded, occurrence)?
        .filter(|instance| instance.recurrence_id.is_some())
        .ok_or_else(|| Error::InvalidEvent("the event does not repeat".to_owned()))?;
    let text = event_edit::delete_occurrence(&loaded.event.ical, &instance, unix_now())
        .map_err(Error::InvalidEvent)?;
    Ok(Change {
        calendar: loaded.calendar.id,
        event: Some(loaded.event.id),
        text,
    })
}

/// Why the user cannot change the event; None if they can.
fn locked(loaded: &Loaded, me: &[String]) -> Option<&'static str> {
    if loaded.calendar.read_only {
        return Some(if loaded.read_only_here {
            "You made this calendar read-only in Hermod (Settings → Accounts)."
        } else {
            "This calendar is read-only on the server."
        });
    }
    invited(&loaded.object, me).then_some(INVITED)
}

/// Whether someone else (not one of the user's addresses `me`) organizes the event.
fn invited(object: &ICalendar, me: &[String]) -> bool {
    imip::organizer(object).is_some_and(|organizer| !me.contains(&organizer.email))
}

/// The user's addresses: `mail` (the mail accounts') and of `more` those that are email
/// addresses, lowercase, each once.
fn own_with<'a>(mut mail: Vec<String>, more: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    for address in more {
        let address = address.trim().to_ascii_lowercase();
        if address.contains('@') && !mail.contains(&address) {
            mail.push(address);
        }
    }
    mail
}

/// An event as a change would save it: into `calendar`, replacing `event` (None: new).
struct Change {
    calendar: CalendarId,
    event: Option<EventId>,
    text: String,
}

/// The user's own event: who "me" is (lowercase), who sends its mail (None: no mail account
/// that can send has the organizer's address) and the time the mail is written.
pub(crate) struct Organizing {
    me: Vec<String>,
    sender: Option<Sender>,
    now: i64,
    /// The least SEQUENCE the event gets (a version kept over a newer one of the server, see
    /// `dav_queue::keep_mine`); 0 otherwise.
    least_sequence: i64,
    /// Who sends for each DAV account, as the user chose.
    choices: Choices,
}

/// A change of the user's own event made ready to save: its text and the mail that waits with
/// it.
pub(crate) struct Prepared {
    pub(crate) text: String,
    pub(crate) invitations: Option<Invitations>,
    pub(crate) plan: Plan,
    /// The calendar's server tells the attendees itself (RFC 6638), so no mail waits.
    pub(crate) server: bool,
    /// Who tells the attendees for the calendar's account.
    pub(crate) mode: Mode,
}

impl Prepared {
    /// The server schedules, but not for this event's organizer (not one of the user's
    /// calendar addresses there), so Hermod mails.
    fn organizer_unknown(&self) -> bool {
        self.mode.server
            && ICalendar::parse(&self.text).is_ok_and(|event| !organized_for(&self.mode, &event))
    }
}

impl Organizing {
    /// Readies `text` (the event after the user's change) to replace `event` (None: new) in
    /// `calendar`: if others take part now or did before, it is compared with what they last
    /// heard (the base waiting with the queued save, else the stored copy) and gets its
    /// SEQUENCE (raised once per significant change). If the calendar's server schedules, it
    /// tells them, and SCHEDULE-AGENT=CLIENT goes; else the event gets SCHEDULE-AGENT=CLIENT
    /// and the mail of the change is written (with `compose`; else only planned). Runs on the
    /// store's writer thread, in the transaction that saves it.
    pub(crate) fn prepare(
        &self,
        store: &Store,
        (calendar, event): (CalendarId, Option<EventId>),
        text: String,
        compose: bool,
    ) -> Result<Prepared, Error> {
        let scheduling = scheduling_of(store, calendar, &self.choices)?;
        let (waiting, base_text) = heard(store, event)?;
        let base = base_text
            .as_deref()
            .and_then(|base| ICalendar::parse(base).ok());
        let mut new = ICalendar::parse(&text).map_err(|_| {
            Error::InvalidEvent("the event is no valid iCalendar object".to_owned())
        })?;
        let server = server_tells(&scheduling, &new, base.as_ref());
        let others_now = !organizer::others(&new, &self.me).is_empty();
        let others_before = base
            .as_ref()
            .is_some_and(|base| !organizer::others(base, &self.me).is_empty());
        if !(others_now || others_before || waiting.is_some()) {
            return Ok(Prepared {
                text,
                invitations: None,
                plan: Plan::default(),
                server,
                mode: scheduling,
            });
        }
        let plan = organizer::plan(base.as_ref(), &new, &self.me);
        organizer::follow_sequence(
            &mut new,
            base.as_ref(),
            plan.significant,
            self.least_sequence,
        );
        if server {
            // The server tells the attendees once it has the change; mail still waiting from
            // before is dropped, the server's message covers it. What they last heard of
            // stays, for a deletion before the change lands.
            organizer::server_schedules(&mut new);
            return Ok(Prepared {
                text: new.to_string(),
                invitations: Some(Invitations {
                    base: base_text,
                    mail: Vec::new(),
                    significant: plan.significant,
                }),
                plan,
                server,
                mode: scheduling,
            });
        }
        organizer::client_schedules(&mut new);
        let mail = if compose && plan.significant {
            organizer::change_mail(self.sender()?, &plan, &new, self.now)?
        } else {
            Vec::new()
        };
        Ok(Prepared {
            text: new.to_string(),
            invitations: Some(Invitations {
                base: base_text,
                mail,
                significant: plan.significant,
            }),
            plan,
            server,
            mode: scheduling,
        })
    }

    /// Writes the waiting mail of the stored `event` anew after its SEQUENCE went up (kept at
    /// least as high), with the event as it now is.
    pub(crate) fn renew(mut self, store: &Store, event: EventId) -> Result<(), Error> {
        let stored = store.event(event)?;
        self.least_sequence =
            ICalendar::parse(&stored.ical).map_or(0, |object| imip::sequence(&object));
        let prepared = self.prepare(store, (stored.calendar, Some(event)), stored.ical, true)?;
        let renewed = dav_queue::Readers {
            window: ical::window_around(unix_now()),
        }
        .event(stored.remote_id, stored.version, prepared.text);
        store.update_event(event, &renewed)?;
        dav_queue::set_invitations(store, Item::Event(event), prepared.invitations)
    }

    /// The event as its attendees last heard of it and who of them (not the user) are told
    /// when it is deleted.
    pub(crate) fn told(
        &self,
        store: &Store,
        stored: &StoredEvent,
    ) -> Result<(Option<ICalendar>, Vec<Person>), Error> {
        let base_text = match dav_queue::waiting_invitations(store, Item::Event(stored.id))? {
            Some(waiting) => waiting.base,
            None => Some(stored.ical.clone()),
        };
        let base = base_text
            .as_deref()
            .and_then(|base| ICalendar::parse(base).ok());
        let whom = base
            .as_ref()
            .map_or_else(Vec::new, |base| organizer::others(base, &self.me));
        Ok((base, whom))
    }

    /// The cancellations deleting `stored` sends (none for an event the server never had).
    pub(crate) fn cancellations(
        &self,
        store: &Store,
        stored: &StoredEvent,
    ) -> Result<(Vec<InvitationMail>, Option<String>), Error> {
        if stored.remote_id.starts_with(dav_queue::PENDING) {
            return Ok((Vec::new(), None));
        }
        let (base, whom) = self.told(store, stored)?;
        if !self.mails_cancellation(store, stored, base.as_ref())? {
            return Ok((Vec::new(), None));
        }
        match base {
            Some(base) if !whom.is_empty() => {
                let mail = organizer::deletion_mail(self.sender()?, &whom, &base, self.now)?;
                Ok((mail, marked_copy(store, stored.calendar, &base)?))
            }
            _ => Ok((Vec::new(), None)),
        }
    }

    /// Whether Hermod mails the cancellations of deleting `stored`, whose attendees last heard
    /// of `base` (the server's copy): unless the server tells them (see [`server_tells`]).
    fn mails_cancellation(
        &self,
        store: &Store,
        stored: &StoredEvent,
        base: Option<&ICalendar>,
    ) -> Result<bool, Error> {
        let Some(base) = base else {
            return Ok(true);
        };
        let scheduling = scheduling_of(store, stored.calendar, &self.choices)?;
        Ok(!server_tells(&scheduling, base, Some(base)))
    }

    /// The mail account that sends the event's mail, if one can.
    pub(crate) fn sending_account(&self) -> Option<AccountId> {
        self.sender.as_ref().map(|sender| sender.account.clone())
    }

    fn sender(&self) -> Result<&Sender, Error> {
        self.sender.as_ref().ok_or_else(|| {
            refused(
                "no mail account that can send has the organizer's address, so the attendees \
                 could not be told",
            )
        })
    }
}

/// The invitation mail waiting with the queued save of `event`, and what its attendees last
/// heard of it: the base waiting with that save, else the stored copy (None for a new event).
fn heard(
    store: &Store,
    event: Option<EventId>,
) -> Result<(Option<Invitations>, Option<String>), Error> {
    let waiting = match event {
        Some(id) => dav_queue::waiting_invitations(store, Item::Event(id))?,
        None => None,
    };
    let base = match (&waiting, event) {
        (Some(waiting), _) => waiting.base.clone(),
        (None, Some(id)) => Some(store.event(id)?.ical),
        (None, None) => None,
    };
    Ok((waiting, base))
}

/// The copy to put over the user's own event before deleting it when Hermod mails the
/// cancellations: `base` (the server's copy) marked SCHEDULE-AGENT=CLIENT, unless it already
/// is or the server is known not to schedule. A scheduling server decides from the deleted
/// copy whether to cancel by itself (RFC 6638, 3.2.1.3): an unmarked one (made on another
/// device, or scheduled by the server before Hermod took over) would get its cancellation
/// besides Hermod's.
fn marked_copy(
    store: &Store,
    calendar: CalendarId,
    base: &ICalendar,
) -> Result<Option<String>, Error> {
    if organizer::client_scheduled(base) {
        return Ok(None);
    }
    Ok(might_schedule(store, calendar)?.then(|| {
        let mut marked = base.clone();
        organizer::client_schedules(&mut marked);
        marked.to_string()
    }))
}

/// The copy to put over `stored`, an invitation its organizer cancelled, before deleting it:
/// marked SCHEDULE-AGENT=CLIENT on the ORGANIZER, as a scheduling server declines for the user
/// when their copy goes (RFC 6638, 3.2.2.2). None if it is marked already, the server is known
/// not to schedule, or it is Google, which ignores the mark.
pub(crate) fn unanswering_copy(
    store: &Store,
    stored: &StoredEvent,
    choices: &[(AccountId, InvitationsBy, bool)],
) -> Result<Option<String>, Error> {
    if scheduling_of(store, stored.calendar, choices)?.google
        || !might_schedule(store, stored.calendar)?
    {
        return Ok(None);
    }
    let Ok(copy) = ICalendar::parse(&stored.ical) else {
        return Ok(None);
    };
    let mut marked = copy.clone();
    imip::keep_server_from_replying(&mut marked);
    let marked = marked.to_string();
    Ok((marked != copy.to_string()).then_some(marked))
}

/// Whether the server of `calendar` schedules or is not known yet not to.
fn might_schedule(store: &Store, calendar: CalendarId) -> Result<bool, Error> {
    let account = store.calendar(calendar)?.account;
    Ok(store.scheduling(&account)?.is_none_or(|found| found.server))
}

/// Who sends the invitations and answers for each DAV account, as the user chose.
/// (with whether the account is on Google, which always sends them itself).
pub(crate) type Choices = Vec<(AccountId, InvitationsBy, bool)>;

/// Who tells the attendees for a DAV account: the server (`server`), for an ORGANIZER among
/// `addresses` (None: any, as the user chose the server), or Hermod.
#[derive(Debug, Clone, Default)]
pub(crate) struct Mode {
    server: bool,
    addresses: Option<Vec<String>>,
    /// Google: it sends as the calendar's owner and ignores SCHEDULE-AGENT=CLIENT.
    google: bool,
}

/// Who tells the attendees for the DAV account of `calendar`: as the user chose, or by
/// default (Automatic) as the last discovery found out about its server, Hermod if not yet.
pub(crate) fn scheduling_of(
    store: &Store,
    calendar: CalendarId,
    choices: &[(AccountId, InvitationsBy, bool)],
) -> Result<Mode, Error> {
    let account = store.calendar(calendar)?.account;
    let (choice, google) = choices
        .iter()
        .find(|(id, _, _)| *id == account)
        .map_or((InvitationsBy::Automatic, false), |(_, choice, google)| {
            (*choice, *google)
        });
    let found = match choice {
        InvitationsBy::Automatic if !google => store.scheduling(&account)?,
        _ => None,
    };
    Ok(mode_for(choice, google, found))
}

/// Who tells the attendees: as the user chose (`choice`), by default as discovery `found` out
/// about the server. Google always does, for any organizer (as the calendar's owner), and
/// ignores SCHEDULE-AGENT=CLIENT: whatever was chosen or found, Hermod never mails there.
fn mode_for(choice: InvitationsBy, google: bool, found: Option<Scheduling>) -> Mode {
    if google {
        return Mode {
            server: true,
            addresses: None,
            google: true,
        };
    }
    match choice {
        InvitationsBy::Hermod => Mode::default(),
        InvitationsBy::Server => Mode {
            server: true,
            addresses: None,
            google: false,
        },
        InvitationsBy::Automatic => {
            let found = found.unwrap_or_default();
            Mode {
                server: found.server,
                addresses: Some(found.addresses),
                google: false,
            }
        }
    }
}

/// Whether the server sends the user's (`me`) answer to an invitation, so that Hermod mails
/// none: it tells the attendees (see [`Mode`]) for `me`, and the stored copy (`stored`) was not
/// answered by Hermod before (SCHEDULE-AGENT=CLIENT on its organizer, RFC 6638, 3.2.2): an
/// event stays Hermod's to answer for its whole life.
pub(crate) fn replies_by_server(mode: &Mode, me: &str, stored: Option<&ICalendar>) -> bool {
    mode.server
        && mode
            .addresses
            .as_ref()
            .is_none_or(|addresses| addresses.contains(&me.to_ascii_lowercase()))
        && (mode.google || !stored.is_some_and(organizer::client_scheduled))
}

/// Whether the server tells the attendees of `event` (the user's own, as it will be) itself,
/// so that Hermod mails nothing: it schedules, the ORGANIZER is one of the user's calendar
/// addresses there (else it would take the user for an attendee and tell nobody), and the
/// copy the attendees last heard of (`base`, the server's) was not written for Hermod to tell
/// them (SCHEDULE-AGENT=CLIENT: the server then sends neither updates nor cancellations for
/// it, RFC 6638, 3.2). Such an event stays Hermod's to tell for its whole life.
fn server_tells(scheduling: &Mode, event: &ICalendar, base: Option<&ICalendar>) -> bool {
    scheduling.server
        && organized_for(scheduling, event)
        && (scheduling.google || !base.is_some_and(organizer::client_scheduled))
}

/// Whether the ORGANIZER of `event` is one of the user's calendar addresses on the server
/// (any, if the user chose the server).
fn organized_for(scheduling: &Mode, event: &ICalendar) -> bool {
    imip::organizer(event).is_some_and(|organizer| {
        scheduling
            .addresses
            .as_ref()
            .is_none_or(|addresses| addresses.contains(&organizer.email.to_ascii_lowercase()))
    })
}

/// The account's sender, if it has one.
fn sender_of(account: &crate::config::AccountConfig) -> Option<Sender> {
    let sender = account.sender.as_ref()?;
    Some(Sender {
        account: account.id.clone(),
        from: Mailbox {
            name: sender.name.clone(),
            email: sender.email.trim().to_owned(),
        },
    })
}

/// `text` with `attendees` in every event, and `organizer` as the ORGANIZER where there is
/// none (the user organizes an event they invite people to).
fn with_attendees(text: &str, attendees: &[Person], organizer: &Person) -> Result<String, Error> {
    let mut object = ICalendar::parse(text)
        .map_err(|_| Error::InvalidEvent("the event is no valid iCalendar object".to_owned()))?;
    for person in attendees {
        let email = person.email.trim();
        if !email.contains('@')
            || email
                .chars()
                .any(|character| character.is_whitespace() || character == '<' || character == '>')
        {
            return Err(Error::InvalidEvent(format!(
                "“{email}” is no email address"
            )));
        }
    }
    organizer::set_attendees(&mut object, attendees);
    if !attendees.is_empty() {
        organizer::set_organizer(&mut object, organizer);
    }
    Ok(object.to_string())
}

/// Whether others take part in the event, so that deleting it in one calendar could tell
/// them it was cancelled: an organizer that is not the user, or an attendee in the series or
/// in any changed occurrence, with or without an organizer.
fn shared(object: &ICalendar, me: &[String]) -> bool {
    invited(object, me)
        || imip::events(object)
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
        let reply =
            imip::reply(&loaded.object, me, response, unix_now()).ok_or_else(not_invited)?;
        return Ok((copy, reply));
    };
    let (with_override, occurrence) =
        event_edit::with_override(&loaded.event.ical, instance).map_err(Error::InvalidEvent)?;
    let copy =
        imip::occurrence_copy(&with_override, me, response, &occurrence).ok_or_else(not_invited)?;
    let single = event_edit::only_occurrence(&with_override, &occurrence);
    let reply = imip::reply(&single, me, response, unix_now()).ok_or_else(not_invited)?;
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

#[cfg(test)]
mod tests {
    use super::{
        InvitationsBy, Mode, Scheduling, invited, mode_for, own_with, replies_by_server,
        server_tells,
    };
    use calcard::icalendar::ICalendar;

    /// My event organized by `organizer`, marked SCHEDULE-AGENT=CLIENT with `client`.
    fn event(organizer: &str, client: bool) -> ICalendar {
        let agent = if client { ";SCHEDULE-AGENT=CLIENT" } else { "" };
        let text = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//T//EN\r\nBEGIN:VEVENT\r\nUID:u\r\n\
             DTSTAMP:20260101T000000Z\r\nDTSTART:20260101T100000Z\r\n\
             ORGANIZER{agent}:mailto:{organizer}\r\n\
             ATTENDEE{agent}:mailto:bob@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        ICalendar::parse(&text).expect("event")
    }

    fn found(addresses: &[&str]) -> Scheduling {
        Scheduling {
            server: true,
            addresses: addresses
                .iter()
                .map(|address| (*address).to_owned())
                .collect(),
        }
    }

    #[test]
    fn google_sends_whatever_was_chosen() {
        for choice in [
            InvitationsBy::Automatic,
            InvitationsBy::Hermod,
            InvitationsBy::Server,
        ] {
            let mode = mode_for(choice, true, None);
            assert!(mode.server && mode.google, "{choice:?}: {mode:?}");
        }
    }

    #[test]
    fn on_google_an_organizer_it_does_not_list_is_no_reason_to_mail() {
        // Not even an empty address set (not found out yet) is trusted.
        let mode = mode_for(InvitationsBy::Automatic, true, Some(found(&[])));
        let mine = event("someone@example.invalid", false);
        assert!(server_tells(&mode, &mine, None));
        assert!(replies_by_server(&mode, "ada@example.invalid", None));
    }

    #[test]
    fn google_ignores_the_client_mark_so_hermod_never_mails_there() {
        let mode = mode_for(InvitationsBy::Hermod, true, None);
        let marked = event("ada@example.invalid", true);
        assert!(server_tells(&mode, &marked, Some(&marked)));
        assert!(replies_by_server(
            &mode,
            "ada@example.invalid",
            Some(&marked)
        ));
    }

    #[test]
    fn elsewhere_a_marked_event_and_an_unknown_organizer_stay_with_hermod() {
        let mode = mode_for(
            InvitationsBy::Automatic,
            false,
            Some(found(&["ada@example.invalid"])),
        );
        let marked = event("ada@example.invalid", true);
        assert!(!server_tells(&mode, &marked, Some(&marked)));
        assert!(!server_tells(
            &mode,
            &event("other@example.invalid", false),
            None
        ));
        assert!(server_tells(
            &mode,
            &event("ada@example.invalid", false),
            None
        ));
        assert!(!server_tells(
            &Mode::default(),
            &event("ada@example.invalid", false),
            None
        ));
    }

    /// The user's addresses with no mail account: a DAV account whose login is `login` and
    /// whose server lists `calendar` as the user's calendar addresses.
    fn calendar_only(login: &str, calendar: &[&str]) -> Vec<String> {
        let more: Vec<String> = std::iter::once(login)
            .chain(calendar.iter().copied())
            .map(str::to_owned)
            .collect();
        own_with(Vec::new(), &more)
    }

    #[test]
    fn an_event_organized_at_my_calendar_address_is_mine_without_a_mail_account() {
        // A gateway login that is no address of the user's, and the address the server lists.
        let me = calendar_only("ys0704@kit.example", &["Dominik.Fuchss@KIT.example"]);
        assert!(!invited(&event("dominik.fuchss@kit.example", false), &me));
    }

    #[test]
    fn an_event_organized_at_my_calendar_login_is_mine() {
        let me = calendar_only("ada@example.invalid", &[]);
        assert!(!invited(&event("ada@example.invalid", false), &me));
    }

    #[test]
    fn someone_elses_event_stays_an_invitation() {
        let me = calendar_only("ys0704@kit.example", &["dominik.fuchss@kit.example"]);
        for organizer in [
            "group-calendar@kit.example",
            "olga@example.invalid",
            "ys0704@kit.example.invalid",
        ] {
            assert!(invited(&event(organizer, false), &me), "{organizer}");
        }
        assert!(invited(&event("dominik.fuchss@kit.example", false), &[]));
    }

    #[test]
    fn a_login_that_is_no_address_adds_nothing_and_none_is_listed_twice() {
        let mail = vec!["ada@example.invalid".to_owned()];
        let more = vec![
            "ada".to_owned(),
            " ADA@example.invalid ".to_owned(),
            "ada@cal.example.invalid".to_owned(),
        ];
        assert_eq!(
            own_with(mail, &more),
            vec!["ada@example.invalid", "ada@cal.example.invalid"]
        );
    }
}
