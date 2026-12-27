//! The event editor, a dialog over the agenda: title, calendar, start and end (with a time
//! zone, or all-day), location, notes, repetition, a reminder and attendees. A repeating event
//! is changed or deleted for one occurrence or the whole series. Someone else's invitation is
//! answered here (for one occurrence or all). Saving or deleting the user's own event with
//! attendees asks first whether to send them the invitations or cancellations, and the
//! attendees' answers are listed.

use crate::dav_api;
use crate::dialog::Modal;
use crate::event_fields::{DraftForm, ReminderField, RepeatFields, TimeFields};
use crate::event_move::{MoveButton, MoveTarget};
use crate::icon::Icon;
use crate::recipients::RecipientInput;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{
    AnswerSender, Attendee, EventDetails, EventDraft, InvitationPlan, InvitationResponse,
    OccurrenceRef, Participation,
};
use leptos::prelude::*;

/// What the editor is open for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// A new event with these fields.
    New(Box<EventDraft>),
    /// A stored event, opened from one of its occurrences.
    Existing {
        event: i64,
        occurrence: OccurrenceRef,
    },
}

/// Whether a change is about one occurrence or the whole series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Occurrence,
    Series,
}

/// The editor's handle, shared by the agenda (which opens it) and the dialog.
#[derive(Clone, Copy)]
pub(crate) struct EventEditor {
    pub(crate) target: RwSignal<Option<Target>>,
}

impl EventEditor {
    pub(crate) fn new() -> Self {
        Self {
            target: RwSignal::new(None),
        }
    }

    /// Opens the editor for a new event in the default calendar, else the first writable one.
    pub(crate) fn create(self, ui: Ui, start: &str, end: &str) {
        let calendar = ui
            .calendars()
            .with_untracked(|calendars| crate::dav_collections::new_event_calendar(calendars));
        let Some(calendar) = calendar else {
            ui.notify(
                NoticeKind::Info,
                "There is no calendar you can add events to.",
            );
            return;
        };
        self.target.set(Some(Target::New(Box::new(EventDraft {
            calendar,
            summary: String::new(),
            location: String::new(),
            description: String::new(),
            all_day: false,
            start: start.to_owned(),
            end: end.to_owned(),
            time_zone: crate::event_fields::system_zone(),
            repeat: None,
            custom_repeat: false,
            reminder_minutes: Some(15),
            attendees: Vec::new(),
        }))));
    }

    pub(crate) fn close(self) {
        self.target.set(None);
    }
}

#[component]
pub(crate) fn EventEditorDialog() -> impl IntoView {
    let editor = expect_context::<EventEditor>();
    let open = Signal::derive(move || editor.target.with(Option::is_some));
    view! {
        <Modal open on_close=move || editor.close() class="event-dialog">
            {move || match editor.target.get() {
                Some(Target::New(draft)) => view! { <EventForm draft=*draft details=None scope=None /> }.into_any(),
                Some(Target::Existing { event, occurrence }) => view! { <ExistingEvent event occurrence /> }.into_any(),
                None => ().into_any(),
            }}
        </Modal>
    }
}

/// A stored event: its details for the chosen scope, then the form (or, locked, the summary).
#[component]
fn ExistingEvent(event: i64, occurrence: OccurrenceRef) -> impl IntoView {
    let scope = RwSignal::new(Scope::Occurrence);
    let details = LocalResource::new(move || {
        let occurrence = (scope.get() == Scope::Occurrence).then_some(occurrence);
        async move { dav_api::event_details(event, occurrence).await }
    });
    view! {
        <Transition fallback=|| view! { <div class="dialog-body event-loading" /> }>
            {move || details.get().map(|loaded| match loaded {
                Ok(details) => {
                    let scoped = details.recurring.then_some((scope, occurrence));
                    if details.locked.is_some() {
                        view! { <LockedEvent details scope=scoped /> }.into_any()
                    } else {
                        let draft = details.draft.clone();
                        view! { <EventForm draft details=Some(details) scope=scoped /> }.into_any()
                    }
                }
                Err(error) => view! { <div class="dialog-body"><p class="form-error">{error}</p></div> }.into_any(),
            })}
        </Transition>
    }
}

/// "This event" or "All events": for a repeating event only. A click on either runs
/// `on_choose`, which decides whether `scope` changes.
#[component]
fn ScopeChoice(scope: RwSignal<Scope>, on_choose: Callback<Scope>) -> impl IntoView {
    let button = move |value: Scope, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || (scope.get() == value).to_string()
                on:click=move |_| on_choose.run(value)>{label}</button>
        }
    };
    view! {
        <div class="segmented scope-choice" role="group" aria-label="Change">
            {button(Scope::Occurrence, "This event")}
            {button(Scope::Series, "All events")}
        </div>
    }
}

/// Whether the form has changes that would be lost, given its fields as opened and `now` (None:
/// they do not make an event, so something was typed).
fn has_changes(opened: Option<&EventDraft>, now: Option<&EventDraft>) -> bool {
    now.is_none() || opened != now
}

/// Asks before switching between the occurrence and the series, which shows the other one as
/// it is stored, drops the changes made in the form.
#[component]
fn SwitchConfirm(on_discard: Callback<()>, on_keep: Callback<()>) -> impl IntoView {
    let keep = NodeRef::<leptos::html::Button>::new();
    Effect::new(move || {
        if let Some(button) = keep.get() {
            let _ = button.focus();
        }
    });
    view! {
        <div class="banner warning scope-confirm" role="group" aria-label="Discard changes?">
            <Icon icon=icondata::LuTriangleAlert />
            <div class="banner-text">
                <strong>"Switching discards your changes"</strong>
                <p>"To keep them, save the event first."</p>
                <div class="banner-actions">
                    <button type="button" node_ref=keep on:click=move |_| on_keep.run(())>"Keep editing"</button>
                    <button type="button" class="danger-button" on:click=move |_| on_discard.run(())>"Discard changes"</button>
                </div>
            </div>
        </div>
    }
}

/// The occurrence a change or answer is about, given the scope.
pub(crate) fn scoped_occurrence(
    scope: Option<(RwSignal<Scope>, OccurrenceRef)>,
) -> Option<OccurrenceRef> {
    scope.and_then(|(scope, occurrence)| {
        (scope.get_untracked() == Scope::Occurrence).then_some(occurrence)
    })
}

#[component]
fn EventForm(
    draft: EventDraft,
    details: Option<EventDetails>,
    scope: Option<(RwSignal<Scope>, OccurrenceRef)>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let form = DraftForm::new(&draft);
    // The fields as opened, read like a change would be: "Move to…" saves changes first.
    let pristine = form.draft().ok();
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    // The mail saving would send, waiting for the user's go.
    let confirm = RwSignal::new(None::<(InvitationPlan, EventDraft)>);
    // The scope to switch to once the user gives up the changes made in the form.
    let switching = RwSignal::new(None::<Scope>);
    let choose_scope = {
        let opened = pristine.clone();
        Callback::new(move |chosen: Scope| {
            let Some((scope, _)) = scope else { return };
            if saving.get_untracked() {
                return;
            }
            if scope.get_untracked() == chosen {
                switching.set(None);
            } else if has_changes(opened.as_ref(), form.draft().ok().as_ref()) {
                // One question at a time.
                confirm.set(None);
                switching.set(Some(chosen));
            } else {
                scope.set(chosen);
            }
        })
    };
    let event = details.as_ref().map(|details| details.event);
    let series = scope.is_none_or(|(scope, _)| scope.get_untracked() == Scope::Series);
    // `told`: the attendees are told of the change, by the server (true) or Hermod's mail.
    let store = Callback::new(move |(draft, told): (EventDraft, Option<bool>)| {
        saving.set(true);
        let occurrence = scoped_occurrence(scope);
        leptos::task::spawn_local(async move {
            let result = match event {
                Some(event) => dav_api::update_event(event, occurrence, &draft).await,
                None => dav_api::create_event(&draft).await.map(drop),
            };
            saving.set(false);
            match result {
                Ok(()) => {
                    let saved = match told {
                        Some(true) => "Event saved; your calendar server tells the attendees",
                        Some(false) => "Event saved; the mail goes out once the server has it",
                        None => "Event saved",
                    };
                    ui.notify(NoticeKind::Success, saved);
                    editor.close();
                    ui.load_calendars().await;
                }
                Err(message) => error.set(Some(crate::errors::readable(&message).text)),
            }
        });
    });
    let save = move |submit: leptos::ev::SubmitEvent| {
        submit.prevent_default();
        if saving.get_untracked() || confirm.with_untracked(Option::is_some) {
            return;
        }
        let draft = match form.draft() {
            Ok(draft) => draft,
            Err(problem) => return error.set(Some(problem)),
        };
        saving.set(true);
        error.set(None);
        switching.set(None);
        let occurrence = scoped_occurrence(scope);
        leptos::task::spawn_local(async move {
            match dav_api::invitation_plan(event, occurrence, Some(&draft)).await {
                Ok(plan) if plan.sends() => {
                    saving.set(false);
                    confirm.set(Some((plan, draft)));
                }
                Ok(_) => store.run((draft, None)),
                Err(message) => {
                    saving.set(false);
                    error.set(Some(crate::errors::readable(&message).text));
                }
            }
        });
    };
    let title = if event.is_some() {
        "Edit event"
    } else {
        "New event"
    };
    let pending = details.as_ref().is_some_and(|details| details.pending);
    let answers = details
        .as_ref()
        .map(|details| details.attendees.clone())
        .filter(|attendees| !attendees.is_empty());
    view! {
        <form class="dialog-body form event-form" on:submit=save>
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuCalendarPlus /></div>
                <div class="event-heading">
                    <h3>{title}</h3>
                    {pending.then(|| view! { <p>"A change waits to be saved on the server."</p> })}
                </div>
                {scope.map(|(scope, _)| view! { <ScopeChoice scope on_choose=choose_scope /> })}
            </div>
            {move || switching.get().zip(scope).map(|(chosen, (scope, _))| view! {
                <SwitchConfirm
                    on_discard=Callback::new(move |()| {
                        switching.set(None);
                        scope.set(chosen);
                    })
                    on_keep=Callback::new(move |()| {
                        switching.set(None);
                        crate::keys::focus(".scope-choice [aria-pressed=true]");
                    }) />
            })}
            <input class="event-title-input" placeholder="Title" aria-label="Title" autofocus bind:value=form.summary />
            <TimeFields form />
            <CalendarChoice calendar=form.calendar locked=event.is_some() />
            <label>"Location" <input bind:value=form.location placeholder="Add a place" /></label>
            {series.then(|| view! { <RepeatFields form /> })}
            <ReminderField form />
            {series.then(|| view! {
                <div class="attendees-field">
                    <label for="event-attendees">"Attendees"</label>
                    <RecipientInput id="event-attendees" label="Attendees" value=form.attendees
                        placeholder="Invite people by name or address" on_change=Callback::new(|()| ()) />
                </div>
            })}
            {answers.map(|attendees| view! { <AttendeeList attendees /> })}
            <label>"Notes" <textarea rows="3" bind:value=form.description /></label>
            {move || error.get().map(|error| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{error}</p> })}
            {move || confirm.get().map(|(plan, draft)| {
                let (by_server, notes) = (plan.by_server, !draft.description.trim().is_empty());
                view! {
                    <SendConfirm plan notes
                        on_send=Callback::new(move |()| {
                            confirm.set(None);
                            store.run((draft.clone(), Some(by_server)));
                        })
                        on_back=Callback::new(move |()| confirm.set(None)) />
                }
            })}
            <div class="dialog-actions event-actions">
                {event.map(|event| view! {
                    <div class="actions-start">
                        <DeleteButton event occurrence=scoped_occurrence(scope) />
                        <MoveButton target=MoveTarget { event, calendar: draft.calendar, title: draft.summary.clone(), pristine: pristine.clone() } form scope busy=saving />
                    </div>
                })}
                <button type="button" on:click=move |_| editor.close()>"Cancel"</button>
                <button type="submit" class="primary" disabled=move || saving.get() || confirm.with(Option::is_some)>"Save"</button>
            </div>
        </form>
    }
}

/// "1 person", "3 people".
fn people_count(count: usize) -> String {
    if count == 1 {
        "1 person".to_owned()
    } else {
        format!("{count} people")
    }
}

/// What saving tells the attendees and who does: how many get invitations (new or changed)
/// and how many cancellations, from Hermod's mail or the calendar server.
fn send_question(plan: &InvitationPlan) -> String {
    let invited = plan.invited.len() + plan.updated.len();
    let cancelled = plan.cancelled.len();
    let what = match (invited, cancelled) {
        (0, cancelled) => format!("cancellations to {}", people_count(cancelled)),
        (invited, 0) => format!("invitations to {}", people_count(invited)),
        (invited, cancelled) => format!(
            "invitations to {} and cancellations to {}",
            people_count(invited),
            people_count(cancelled)
        ),
    };
    if plan.by_server {
        format!("Your calendar server will send {what}.")
    } else {
        format!("Hermod will email {what}.")
    }
}

/// Who gets which mail, and from whom.
fn send_details(plan: &InvitationPlan, notes: bool) -> String {
    let name = |person: &hermod_protocol::Person| {
        person.name.clone().unwrap_or_else(|| person.email.clone())
    };
    let mut parts = Vec::new();
    if !plan.invited.is_empty() {
        let names: Vec<String> = plan.invited.iter().map(name).collect();
        parts.push(format!("New: {}", names.join(", ")));
    }
    if !plan.updated.is_empty() {
        let names: Vec<String> = plan.updated.iter().map(name).collect();
        parts.push(format!("Updated: {}", names.join(", ")));
    }
    if !plan.cancelled.is_empty() {
        let names: Vec<String> = plan.cancelled.iter().map(name).collect();
        parts.push(format!("Cancelled: {}", names.join(", ")));
    }
    let from = plan
        .from
        .as_ref()
        .map_or_else(String::new, |from| format!(" From {}.", from.email));
    let notes = if notes { " Notes are included." } else { "" };
    let when = if plan.by_server {
        "It sends them once it has the change."
    } else {
        "The mail goes out once the server has the change."
    };
    let unknown = if plan.as_calendar_owner {
        " Google sends them as the calendar's owner."
    } else if plan.organizer_unknown {
        " Your calendar server does not send for this address, so Hermod does."
    } else {
        ""
    };
    format!("{}.{from}{unknown}{notes} {when}", parts.join(". "))
}

/// Asks before the invitations or cancellations of a change go out.
#[component]
fn SendConfirm(
    plan: InvitationPlan,
    /// The event has notes, which go along.
    notes: bool,
    on_send: Callback<()>,
    on_back: Callback<()>,
) -> impl IntoView {
    let question = send_question(&plan);
    let details = send_details(&plan, notes);
    let send = NodeRef::<leptos::html::Button>::new();
    Effect::new(move || {
        if let Some(button) = send.get() {
            let _ = button.focus();
        }
    });
    view! {
        <div class="banner send-confirm" role="group" aria-label="Send invitations">
            <Icon icon=icondata::LuSend />
            <div class="banner-text">
                <strong>{question}</strong>
                <p>{details}</p>
                <div class="banner-actions">
                    <button type="button" on:click=move |_| on_back.run(())>"Back"</button>
                    <button type="button" class="primary" node_ref=send on:click=move |_| on_send.run(())>"Send"</button>
                </div>
            </div>
        </div>
    }
}

fn answer_text(participation: Participation) -> &'static str {
    match participation {
        Participation::NeedsAction => "No answer yet",
        Participation::Accepted => "Accepted",
        Participation::Tentative => "Maybe",
        Participation::Declined => "Declined",
        Participation::Delegated => "Delegated",
    }
}

fn answer_class(participation: Participation) -> &'static str {
    match participation {
        Participation::NeedsAction => "attendee-status waiting",
        Participation::Accepted => "attendee-status accepted",
        Participation::Tentative => "attendee-status tentative",
        Participation::Declined => "attendee-status declined",
        Participation::Delegated => "attendee-status delegated",
    }
}

/// The attendees with their answers (PARTSTAT).
#[component]
fn AttendeeList(attendees: Vec<Attendee>) -> impl IntoView {
    view! {
        <div class="attendee-answers">
            <span class="attendee-answers-title">"Answers"</span>
            <ul class="attendee-list" aria-label="Answers">
                {attendees.into_iter().map(|attendee| {
                    let name = attendee.person.name.clone().unwrap_or_else(|| attendee.person.email.clone());
                    view! {
                        <li>
                            <span class="attendee-name" title=attendee.person.email.clone()>{name}</span>
                            <span class=answer_class(attendee.participation)>{answer_text(attendee.participation)}</span>
                        </li>
                    }
                }).collect_view()}
            </ul>
        </div>
    }
}

#[component]
fn CalendarChoice(calendar: RwSignal<i64>, locked: bool) -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <label>
            "Calendar"
            <select disabled=locked on:change=move |event| {
                if let Ok(id) = event_target_value(&event).parse() {
                    calendar.set(id);
                }
            }>
                {move || ui.calendars().get().into_iter()
                    .filter(|candidate| !candidate.read_only || candidate.id == calendar.get_untracked())
                    .map(|candidate| {
                        let selected = candidate.id == calendar.get_untracked();
                        view! { <option value=candidate.id.to_string() selected=selected>{format!("{} · {}", candidate.name, candidate.account)}</option> }
                    })
                    .collect_view()}
            </select>
        </label>
    }
}

/// Deletes the event, or the one occurrence; asks once more before it does, saying who of
/// the attendees of the user's own event gets mail.
#[component]
fn DeleteButton(event: i64, occurrence: Option<OccurrenceRef>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let armed = RwSignal::new(false);
    // Who the deletion tells (asked for once the button is armed): None while asking; the
    // second click deletes only once it is known, so the label said what happens.
    let told = RwSignal::new(None::<Result<InvitationPlan, String>>);
    let label = move || match (armed.get(), occurrence.is_some()) {
        (false, true) => "Delete this event".to_owned(),
        (false, false) => "Delete".to_owned(),
        (true, _) => told.with(|told| match told {
            None => "Checking who would be told…".to_owned(),
            Some(Err(_)) => "Could not check who would be told; click to try again".to_owned(),
            Some(Ok(plan)) => delete_label(plan),
        }),
    };
    let ask = move || {
        told.set(None);
        leptos::task::spawn_local(async move {
            let plan = dav_api::invitation_plan(Some(event), occurrence, None).await;
            told.set(Some(plan));
        });
    };
    let delete = move |_| {
        if !armed.get_untracked() {
            armed.set(true);
            return ask();
        }
        let plan = match told.get_untracked() {
            None => return,
            Some(Err(_)) => return ask(),
            Some(Ok(plan)) => plan,
        };
        let deleted = match (plan.sends(), plan.by_server) {
            (true, true) => "Event deleted; your calendar server tells the attendees",
            (true, false) => "Event deleted; the attendees are told once the server has it",
            (false, _) => "Event deleted",
        };
        leptos::task::spawn_local(async move {
            if ui
                .report(dav_api::delete_event(event, occurrence).await)
                .is_some()
            {
                ui.notify(NoticeKind::Success, deleted);
                editor.close();
                ui.load_calendars().await;
            }
        });
    };
    let checking = move || armed.get() && told.with(Option::is_none);
    view! {
        <button type="button" class="ghost danger-text" class:armed=move || armed.get()
            aria-busy=move || checking().then_some("true") on:click=delete>
            <Icon icon=icondata::LuTrash2 />{label}
        </button>
    }
}

/// The armed delete button: what a second click does, and whom it tells.
fn delete_label(plan: &InvitationPlan) -> String {
    let count = if plan.cancelled.is_empty() {
        plan.invited.len() + plan.updated.len()
    } else {
        plan.cancelled.len()
    };
    match (plan.sends(), plan.cancelled.is_empty(), plan.by_server) {
        (false, _, _) => "Click again to delete".to_owned(),
        (true, false, false) => format!(
            "Click again to delete and send cancellations to {}",
            people_count(count)
        ),
        (true, true, false) => format!("Click again to delete and update {}", people_count(count)),
        (true, _, true) => format!(
            "Click again to delete; your calendar server tells {}",
            people_count(count)
        ),
    }
}

fn participation_text(participation: Participation) -> &'static str {
    match participation {
        Participation::NeedsAction => "You have not answered yet.",
        Participation::Accepted => "You accepted.",
        Participation::Tentative => "You answered maybe.",
        Participation::Declined => "You declined.",
        Participation::Delegated => "You delegated it.",
    }
}

/// An event the user cannot change: why, what it is, and (if invited) the answer buttons.
#[component]
fn LockedEvent(
    details: EventDetails,
    scope: Option<(RwSignal<Scope>, OccurrenceRef)>,
) -> impl IntoView {
    let editor = expect_context::<EventEditor>();
    let invited = details.my_participation;
    let answered_by = details.answered_by;
    let reason = details.locked.clone().unwrap_or_default();
    let organizer = details
        .organizer
        .clone()
        .map(|person| person.name.unwrap_or(person.email));
    let when = crate::event_fields::draft_summary(&details.draft);
    view! {
        <div class="dialog-body event-locked">
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuCalendarClock /></div>
                <div class="event-heading">
                    <h3>{details.draft.summary.clone()}</h3>
                    <p>{when}</p>
                </div>
                {scope.map(|(scope, _)| view! {
                    <ScopeChoice scope on_choose=Callback::new(move |chosen| scope.set(chosen)) />
                })}
            </div>
            {(!details.draft.location.is_empty()).then(|| view! {
                <p class="event-line"><Icon icon=icondata::LuMapPin />{details.draft.location.clone()}</p>
            })}
            {organizer.map(|organizer| view! { <p class="event-line"><Icon icon=icondata::LuUser />"Organized by " {organizer}</p> })}
            <div class="banner"><Icon icon=icondata::LuLock /><div class="banner-text"><p>{reason}</p></div></div>
            {invited.map(|participation| view! { <AnswerButtons event=details.event participation answered_by scope /> })}
            <div class="dialog-actions event-actions">
                {invited.is_some().then(|| view! {
                    <div class="actions-start"><DeleteButton event=details.event occurrence=scoped_occurrence(scope) /></div>
                })}
                <button type="button" class="primary" autofocus on:click=move |_| editor.close()>"Close"</button>
            </div>
        </div>
    }
}

#[component]
fn AnswerButtons(
    event: i64,
    participation: Participation,
    answered_by: AnswerSender,
    scope: Option<(RwSignal<Scope>, OccurrenceRef)>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let busy = RwSignal::new(false);
    let by_server = answered_by == AnswerSender::Server;
    let decline_only = answered_by == AnswerSender::DeclineOnly;
    let answer = move |response: InvitationResponse| {
        busy.set(true);
        let occurrence = scoped_occurrence(scope);
        leptos::task::spawn_local(async move {
            let result = dav_api::respond_to_event(event, occurrence, response).await;
            busy.set(false);
            if ui.report(result).is_some() {
                let done = crate::invitation::answered_notice(response, by_server);
                ui.notify(NoticeKind::Success, done);
                editor.close();
                ui.load_calendars().await;
            }
        });
    };
    let button = move |response: InvitationResponse, label: &'static str| {
        let refused = decline_only && response != InvitationResponse::Decline;
        view! { <button type="button" disabled=move || busy.get() || refused on:click=move |_| answer(response)>{label}</button> }
    };
    view! {
        <div class="event-answer">
            <span>{participation_text(participation)}</span>
            <div class="event-answer-buttons">
                {button(InvitationResponse::Accept, "Accept")}
                {button(InvitationResponse::Tentative, "Maybe")}
                {button(InvitationResponse::Decline, "Decline")}
            </div>
            <p class="hint event-answered-by">{if decline_only { crate::invitation::READ_ONLY } else { crate::invitation::answer_note(by_server, true) }}</p>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_changed_form_asks_before_the_scope_switches() {
        let opened = EventDraft {
            calendar: 1,
            summary: "Stand-up".to_owned(),
            location: String::new(),
            description: String::new(),
            all_day: false,
            start: "2027-03-10T09:30".to_owned(),
            end: "2027-03-10T09:45".to_owned(),
            time_zone: None,
            repeat: None,
            custom_repeat: false,
            reminder_minutes: None,
            attendees: Vec::new(),
        };
        let mut typed = opened.clone();
        assert!(!has_changes(Some(&opened), Some(&typed)));
        typed.location = "Room 4".to_owned();
        assert!(has_changes(Some(&opened), Some(&typed)));
        // Fields that do not make an event (the end before the start, say) were typed too.
        assert!(has_changes(Some(&opened), None));
    }
}
