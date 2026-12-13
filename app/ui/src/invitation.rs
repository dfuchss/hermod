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
            let exists = |id: &i64| calendars.iter().any(|calendar| calendar.id == *id);
            picked
                .get()
                .filter(exists)
                .or(account_calendar.filter(exists))
                .or_else(|| crate::dav_collections::invitation_calendar(calendars))
        })
    });
    let answer = move |response: InvitationResponse| {
        // Only the user's pick is sent: without one the engine chooses as `chosen` shows.
        let calendar = if stored {
            None
        } else {
            picked.get_untracked().filter(|id| {
                ui.calendars()
                    .with_untracked(|calendars| calendars.iter().any(|calendar| calendar.id == *id))
            })
        };
        let done = match response {
            InvitationResponse::Accept => "Accepted; the reply is on its way",
            InvitationResponse::Tentative => "Answered maybe; the reply is on its way",
            InvitationResponse::Decline => "Declined; the reply is on its way",
        };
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
                    disabled=move || busy.get() || guard.blocked()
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
