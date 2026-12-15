//! The invitation card in the reader: what an invitation, cancellation or reply in the message
//! says (in the viewer's time), how it stands in the calendars, conflicts, and the buttons to
//! answer or apply it. Nothing changes a calendar or sends mail without a click, and a message
//! Hermod can't verify changes a stored event only after a deliberate override.

use crate::api;
use crate::calendar_time::{Placed, event_time_label, safe_color, time_label};
use crate::format;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{
    CancelAction, Invitation, InvitationMethod, InvitationResponse, Participation, Person,
    Recurrence,
};
use leptos::prelude::*;

fn offset(utc: i64) -> i32 {
    format::local_offset_seconds(utc)
}

/// The card for the message's invitation; nothing if it has none.
#[component]
pub(crate) fn InvitationCard(message: i64) -> impl IntoView {
    let revision = RwSignal::new(0_u32);
    let invitation = LocalResource::new(move || {
        revision.track();
        let utc_offset = offset(format::now_seconds());
        // A message without a readable invitation simply shows none.
        async move {
            api::get_invitation(message, utc_offset)
                .await
                .ok()
                .flatten()
        }
    });
    view! {
        <Transition fallback=|| ()>
            {move || {
                invitation
                    .get()
                    .flatten()
                    .map(|invitation| view! { <Card invitation message revision /> })
            }}
        </Transition>
    }
}

fn person(person: &Person) -> String {
    match &person.name {
        Some(name) => format!("{name} <{}>", person.email),
        None => person.email.clone(),
    }
}

fn participation(status: Participation) -> &'static str {
    match status {
        Participation::NeedsAction => "not answered yet",
        Participation::Accepted => "accepted",
        Participation::Tentative => "maybe",
        Participation::Declined => "declined",
        Participation::Delegated => "delegated",
    }
}

#[component]
fn Card(invitation: Invitation, message: i64, revision: RwSignal<u32>) -> impl IntoView {
    let (icon, kind) = match invitation.method {
        InvitationMethod::Request if invitation.stored.is_some() => {
            (icondata::LuCalendarCheck, "Invitation")
        }
        InvitationMethod::Request => (icondata::LuCalendarPlus, "Invitation"),
        InvitationMethod::Cancel => (icondata::LuCalendarX, "Cancelled event"),
        InvitationMethod::Reply => (icondata::LuCalendarCheck, "Answer to your event"),
    };
    let recurrence = match invitation.recurrence {
        Recurrence::Single => None,
        Recurrence::Series => Some("Repeats"),
        Recurrence::Occurrence => Some("One occurrence"),
    };
    let summary = invitation
        .summary
        .clone()
        .unwrap_or_else(|| "(no title)".to_owned());
    let class = match invitation.method {
        InvitationMethod::Cancel => "invitation cancelled",
        _ => "invitation",
    };
    view! {
        <section class=class aria-label=kind>
            <header class="invitation-head">
                <span class="invitation-icon"><Icon icon /></span>
                <div class="invitation-title">
                    <span class="invitation-kind">{kind}</span>
                    <h3>{summary}</h3>
                </div>
                {recurrence.map(|label| view! { <span class="invitation-chip">{label}</span> })}
            </header>
            <Facts invitation=invitation.clone() />
            <Warnings invitation=invitation.clone() />
            <Actions invitation message revision />
        </section>
    }
}

#[component]
fn Facts(invitation: Invitation) -> impl IntoView {
    let when = invitation.time.map(|time| event_time_label(time, offset));
    let answer = invitation
        .replier
        .as_ref()
        .zip(invitation.reply)
        .map(|(replier, reply)| format!("{} {}", person(replier), participation(reply)));
    let standing = invitation.stored.as_ref().map(|stored| {
        let mut text = format!("In {}", stored.calendar_name);
        if let Some(status) = stored.participation {
            let who = if invitation.method == InvitationMethod::Reply {
                "they"
            } else {
                "you"
            };
            text = format!("{text} · {who}: {}", participation(status));
        }
        if stored.cancelled {
            text.push_str(" · cancelled");
        }
        text
    });
    let fact = |icon, label: &'static str, value: Option<String>| {
        value.map(|value| {
            view! {
                <div class="invitation-fact">
                    <dt><Icon icon /><span class="visually-hidden">{label}</span></dt>
                    <dd>{value}</dd>
                </div>
            }
        })
    };
    view! {
        <dl class="invitation-facts">
            {fact(icondata::LuClock, "When", when)}
            {fact(icondata::LuMapPin, "Where", invitation.location.clone())}
            {fact(icondata::LuUser, "Organizer", invitation.organizer.as_ref().map(person))}
            {fact(icondata::LuReply, "Answer", answer)}
            {fact(icondata::LuCalendarDays, "Your calendar", standing)}
        </dl>
        <Conflicts invitation />
    }
}

#[component]
fn Conflicts(invitation: Invitation) -> impl IntoView {
    (!invitation.conflicts.is_empty()).then(|| {
        view! {
            <div class="invitation-conflicts">
                <span class="invitation-conflicts-label">
                    <Icon icon=icondata::LuCalendarClock />
                    "At the same time"
                </span>
                <ul>
                    {invitation
                        .conflicts
                        .into_iter()
                        .map(|item| {
                            let placed = Placed::new(item, offset);
                            let day = placed.start.div_euclid(crate::calendar_time::DAY);
                            let time = time_label(&placed, day);
                            let style = safe_color(placed.item.color.as_deref())
                                .map(|color| format!("--calendar-color: {color}"));
                            view! {
                                <li style=style>
                                    <span class="calendar-dot" aria-hidden="true" />
                                    <span class="ellipsis">
                                        {placed.item.summary.clone().unwrap_or_else(|| "(no title)".to_owned())}
                                    </span>
                                    <span class="muted tabular">{time}</span>
                                </li>
                            }
                        })
                        .collect_view()}
                </ul>
            </div>
        }
    })
}

#[component]
fn Warnings(invitation: Invitation) -> impl IntoView {
    let mismatch = invitation.sender_mismatch.then(|| {
        let sender = invitation.sender.clone().unwrap_or_else(|| "someone".to_owned());
        let expected = match invitation.method {
            InvitationMethod::Reply => "the attendee who answers",
            _ => "the organizer",
        };
        view! {
            <div class="invitation-warning" role="note">
                <Icon icon=icondata::LuTriangleAlert />
                <p>
                    <strong>{format!("Sent by {sender}, not by {expected}.")}</strong>
                    " Anyone can send an invitation in someone else's name; check it before you act on it."
                </p>
            </div>
        }
    });
    let unverified = invitation.unverified.then(|| {
        let who = expected_person(&invitation);
        view! {
            <div class="invitation-warning" role="note">
                <Icon icon=icondata::LuShieldAlert />
                <p>
                    <strong>{format!("Hermod can't verify this came from {who}.")}</strong>
                    " It would change the event in your calendar. Act on it only if you are sure, for example after asking them."
                </p>
            </div>
        }
    });
    let outdated = invitation.outdated.then(|| {
        view! {
            <div class="invitation-warning" role="note">
                <Icon icon=icondata::LuHistory />
                <p>"Your calendar has a newer version of this event; this message is outdated."</p>
            </div>
        }
    });
    view! { {mismatch} {unverified} {outdated} }
}

/// Who should have sent the message: the organizer, or for a reply the answering attendee.
fn expected_person(invitation: &Invitation) -> String {
    let expected = match invitation.method {
        InvitationMethod::Reply => invitation.replier.as_ref(),
        _ => invitation.organizer.as_ref(),
    };
    expected.map_or_else(|| "the organizer".to_owned(), person)
}

/// The deliberate override for a message Hermod can't verify: until it is ticked, the actions
/// that would change the stored event stay disabled. Nothing for a verified message.
#[component]
fn Override(invitation: Invitation, confirmed: RwSignal<bool>) -> impl IntoView {
    invitation.unverified.then(|| {
        let who = expected_person(&invitation);
        view! {
            <label class="invitation-override">
                <input
                    type="checkbox"
                    prop:checked=move || confirmed.get()
                    on:change=move |event| confirmed.set(event_target_checked(&event))
                />
                {format!("I'm sure this came from {who}")}
            </label>
        }
    })
}

/// Runs an action, then reports it and loads the card and the agenda again.
fn act(
    ui: Ui,
    busy: RwSignal<bool>,
    revision: RwSignal<u32>,
    done: &'static str,
    action: impl std::future::Future<Output = Result<(), String>> + 'static,
) {
    busy.set(true);
    leptos::task::spawn_local(async move {
        let result = action.await;
        busy.set(false);
        if ui.report(result).is_some() {
            ui.notify(NoticeKind::Success, done);
            revision.update(|revision| *revision += 1);
            ui.load_calendars().await;
        }
    });
}

#[component]
fn Actions(invitation: Invitation, message: i64, revision: RwSignal<u32>) -> impl IntoView {
    if invitation.outdated {
        return ().into_any();
    }
    let confirmed = RwSignal::new(false);
    let guard = Guard {
        unverified: invitation.unverified,
        confirmed,
    };
    let actions = match invitation.method {
        InvitationMethod::Request if invitation.me.is_some() => {
            view! { <Answer invitation=invitation.clone() message revision guard /> }.into_any()
        }
        InvitationMethod::Request => view! {
            <p class="invitation-note">"You are not among the attendees, so there is nothing to answer."</p>
        }
        .into_any(),
        InvitationMethod::Cancel => {
            view! { <ApplyCancellation invitation=invitation.clone() message revision guard /> }
                .into_any()
        }
        InvitationMethod::Reply => {
            view! { <ApplyReply invitation=invitation.clone() message revision guard /> }.into_any()
        }
    };
    view! {
        <Override invitation confirmed />
        {actions}
    }
    .into_any()
}

/// Whether the actions may run: a message Hermod can't verify needs the override ticked.
#[derive(Clone, Copy)]
struct Guard {
    unverified: bool,
    confirmed: RwSignal<bool>,
}

impl Guard {
    /// The actions wait for the override.
    fn blocked(self) -> bool {
        self.unverified && !self.confirmed.get()
    }

    /// What the engine is told: the user overrode the missing verification.
    fn allow_unverified(self) -> bool {
        self.unverified && self.confirmed.get_untracked()
    }
}

#[component]
fn Answer(
    invitation: Invitation,
    message: i64,
    revision: RwSignal<u32>,
    guard: Guard,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let busy = RwSignal::new(false);
    let current = invitation
        .stored
        .as_ref()
        .and_then(|stored| stored.participation)
        .or(invitation.my_participation);
    let stored = invitation.stored.is_some();
    // A new event goes to the calendar the user picked while it exists, else to the one the
    // mail account chose for invitations, else to the default (else the first writable one),
    // followed as it changes while the invitation is open.
    let picked = RwSignal::new(None::<i64>);
    let account_calendar = invitation.target_calendar;
    let chosen = Signal::derive(move || {
        ui.calendars().with(|calendars| {
            let writable = |id: &i64| crate::dav_collections::writable_calendar(calendars, *id);
            picked
                .get()
                .filter(writable)
                .or(account_calendar.filter(writable))
                .or_else(|| crate::dav_collections::invitation_calendar(calendars))
        })
    });
    // Who sends the answer: the server of the event's calendar (or the one picked for it) if
    // it does for this event, else Hermod by mail.
    let server_answers = invitation.server_answers.clone();
    let stored_calendar = invitation.stored.as_ref().map(|stored| stored.calendar);
    let by_server = Signal::derive(move || {
        stored_calendar
            .or_else(|| chosen.get())
            .is_some_and(|calendar| server_answers.contains(&calendar))
    });
    // Not in a calendar and none to put it in: only a decline (mailed) is possible.
    let no_calendar = Signal::derive(move || !stored && chosen.get().is_none());
    // In a read-only calendar: the copy stays as it is, only a decline (mailed) is possible.
    let read_only = Signal::derive(move || {
        stored_calendar.is_some_and(|id| {
            ui.calendars().with(|calendars| {
                calendars
                    .iter()
                    .any(|calendar| calendar.id == id && calendar.read_only)
            })
        })
    });
    let decline_only = Signal::derive(move || no_calendar.get() || read_only.get());
    let answer = move |response: InvitationResponse| {
        // Only the user's pick is sent: without one the engine chooses as `chosen` shows.
        let calendar = if stored {
            None
        } else {
            picked.get_untracked().filter(|id| {
                ui.calendars().with_untracked(|calendars| {
                    crate::dav_collections::writable_calendar(calendars, *id)
                })
            })
        };
        // A declined event that is not stored has no copy for the server to answer from.
        let server =
            by_server.get_untracked() && (stored || response != InvitationResponse::Decline);
        let done = answered_notice(response, server);
        act(
            ui,
            busy,
            revision,
            done,
            api::respond_to_invitation(message, response, calendar, guard.allow_unverified()),
        );
    };
    let button =
        move |response: InvitationResponse, status: Participation, label: &'static str, icon| {
            let class = if response == InvitationResponse::Accept {
                "primary"
            } else {
                ""
            };
            view! {
                <button
                    class=class
                    aria-pressed=(current == Some(status)).to_string()
                    disabled=move || {
                        busy.get()
                            || guard.blocked()
                            || (decline_only.get() && response != InvitationResponse::Decline)
                    }
                    on:click=move |_| answer(response)
                >
                    <Icon icon />
                    {label}
                </button>
            }
        };
    view! {
        <div class="invitation-actions">
            {button(InvitationResponse::Accept, Participation::Accepted, "Accept", icondata::LuCheck)}
            {button(InvitationResponse::Tentative, Participation::Tentative, "Maybe", icondata::LuCircleHelp)}
            {button(InvitationResponse::Decline, Participation::Declined, "Decline", icondata::LuX)}
            <Show when=move || !stored && ui.calendars().with(|calendars| calendars.len() > 1)>
                <CalendarPicker picked chosen />
            </Show>
        </div>
        <p class="invitation-note invitation-answered-by">{move || decline_only_note(no_calendar.get(), read_only.get()).unwrap_or_else(|| answer_note(by_server.get(), stored))}</p>
    }
}

/// Under the answer buttons when the event is in no calendar and none can be written.
const NO_CALENDAR: &str =
    "You have no calendar to add the event to, so you can only decline; Hermod will email that.";

/// Under the answer buttons when the event is in a read-only calendar.
pub(crate) const READ_ONLY: &str =
    "The event's calendar is read-only, so you can only decline; Hermod will email that.";

/// The note when only a decline is possible: no calendar to add the event to (`no_calendar`)
/// or the event in a read-only one (`read_only`); None if any answer is.
pub(crate) fn decline_only_note(no_calendar: bool, read_only: bool) -> Option<&'static str> {
    if no_calendar {
        Some(NO_CALENDAR)
    } else if read_only {
        Some(READ_ONLY)
    } else {
        None
    }
}

/// Who sends the user's answer, under the answer buttons: the calendar server (`by_server`;
/// for an event not `stored` yet, not a decline, which stays out of the calendar) or Hermod.
pub(crate) fn answer_note(by_server: bool, stored: bool) -> &'static str {
    match (by_server, stored) {
        (true, true) => "Your calendar server will send your answer.",
        (true, false) => {
            "Your calendar server will send your answer. Hermod will email a decline, as it does not go into your calendar."
        }
        (false, _) => "Hermod will email your answer.",
    }
}

/// The notice once the user answered `response`, sent by the calendar server (`by_server`)
/// or by Hermod.
pub(crate) fn answered_notice(response: InvitationResponse, by_server: bool) -> &'static str {
    match (response, by_server) {
        (InvitationResponse::Accept, true) => "Accepted; your calendar server sends the reply",
        (InvitationResponse::Tentative, true) => {
            "Answered maybe; your calendar server sends the reply"
        }
        (InvitationResponse::Decline, true) => "Declined; your calendar server sends the reply",
        (InvitationResponse::Accept, false) => "Accepted; Hermod emails the reply",
        (InvitationResponse::Tentative, false) => "Answered maybe; Hermod emails the reply",
        (InvitationResponse::Decline, false) => "Declined; Hermod emails the reply",
    }
}

#[cfg(test)]
mod tests {
    use super::{NO_CALENDAR, READ_ONLY, answer_note, answered_notice, decline_only_note};
    use hermod_protocol::InvitationResponse;

    #[test]
    fn only_a_decline_is_offered_without_a_calendar_to_write() {
        assert_eq!(decline_only_note(true, false), Some(NO_CALENDAR));
        assert_eq!(decline_only_note(false, true), Some(READ_ONLY));
        assert_eq!(decline_only_note(false, false), None);
    }

    #[test]
    fn the_answer_says_who_sends_it() {
        assert_eq!(
            answer_note(true, true),
            "Your calendar server will send your answer."
        );
        assert!(answer_note(true, false).contains("Hermod will email a decline"));
        assert_eq!(answer_note(false, true), "Hermod will email your answer.");
        assert_eq!(
            answered_notice(InvitationResponse::Decline, true),
            "Declined; your calendar server sends the reply"
        );
        assert_eq!(
            answered_notice(InvitationResponse::Accept, false),
            "Accepted; Hermod emails the reply"
        );
    }
}

#[component]
fn CalendarPicker(picked: RwSignal<Option<i64>>, chosen: Signal<Option<i64>>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <label class="invitation-calendar">
            <span class="muted">"Add to"</span>
            <select
                aria-label="Calendar for the event"
                on:change=move |event| picked.set(event_target_value(&event).parse().ok())
            >
                {move || {
                    ui.calendars()
                        .get()
                        .into_iter()
                        .filter(|calendar| !calendar.read_only)
                        .map(|calendar| {
                            let selected = chosen.get_untracked() == Some(calendar.id);
                            view! {
                                <option value=calendar.id.to_string() selected=selected>
                                    {format!("{} ({})", calendar.name, calendar.account)}
                                </option>
                            }
                        })
                        .collect_view()
                }}
            </select>
        </label>
    }
}

#[component]
fn ApplyCancellation(
    invitation: Invitation,
    message: i64,
    revision: RwSignal<u32>,
    guard: Guard,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let busy = RwSignal::new(false);
    let Some(stored) = invitation.stored else {
        return view! { <p class="invitation-note">"The event is not in your calendars."</p> }
            .into_any();
    };
    let cancel = move |action: CancelAction, done: &'static str| {
        act(
            ui,
            busy,
            revision,
            done,
            api::apply_cancellation(message, action, guard.allow_unverified()),
        );
    };
    view! {
        <div class="invitation-actions">
            <button class="danger-text" disabled=move || busy.get() || guard.blocked() on:click=move |_| cancel(CancelAction::Remove, "Removed from your calendar")>
                <Icon icon=icondata::LuTrash2 />
                "Remove from calendar"
            </button>
            <button disabled=move || busy.get() || guard.blocked() || stored.cancelled on:click=move |_| cancel(CancelAction::MarkCancelled, "Marked as cancelled")>
                <Icon icon=icondata::LuCalendarX />
                "Keep, marked cancelled"
            </button>
        </div>
    }
    .into_any()
}

#[component]
fn ApplyReply(
    invitation: Invitation,
    message: i64,
    revision: RwSignal<u32>,
    guard: Guard,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let busy = RwSignal::new(false);
    let Some(stored) = invitation.stored else {
        return view! { <p class="invitation-note">"The event is not in your calendars."</p> }
            .into_any();
    };
    if stored.participation == invitation.reply {
        return view! { <p class="invitation-note">"Your event already has this answer."</p> }
            .into_any();
    }
    view! {
        <div class="invitation-actions">
            <button
                class="primary"
                disabled=move || busy.get() || guard.blocked()
                on:click=move |_| act(
                    ui,
                    busy,
                    revision,
                    "Your event has the answer now",
                    api::apply_reply(message, guard.allow_unverified()),
                )
            >
                <Icon icon=icondata::LuCalendarCheck />
                "Update my event"
            </button>
        </div>
    }
    .into_any()
}
