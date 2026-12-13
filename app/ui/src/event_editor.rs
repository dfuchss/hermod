//! The event editor, a dialog over the agenda: title, calendar, start and end (with a time
//! zone, or all-day), location, notes, repetition and a reminder. A repeating event is changed
//! or deleted for one occurrence or the whole series. Someone else's invitation is answered
//! here (for one occurrence or all); the user's own event with attendees is locked, as Hermod
//! cannot send them updates yet.

use crate::dav_api;
use crate::dialog::Modal;
use crate::event_fields::{DraftForm, ReminderField, RepeatFields, TimeFields};
use crate::icon::Icon;
use crate::move_dialog::{MoveDialog, MoveRequest, calendar_destinations};
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{EventDetails, EventDraft, InvitationResponse, OccurrenceRef, Participation};
use leptos::prelude::*;

/// What the editor is open for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// A new event with these fields.
    New(EventDraft),
    /// A stored event, opened from one of its occurrences.
    Existing {
        event: i64,
        occurrence: OccurrenceRef,
    },
}

/// Whether a change is about one occurrence or the whole series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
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
        self.target.set(Some(Target::New(EventDraft {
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
        })));
    }

    fn close(self) {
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
                Some(Target::New(draft)) => view! { <EventForm draft details=None scope=None /> }.into_any(),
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

/// "This event" or "All events": for a repeating event only.
#[component]
fn ScopeChoice(scope: RwSignal<Scope>) -> impl IntoView {
    let button = move |value: Scope, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || (scope.get() == value).to_string()
                on:click=move |_| scope.set(value)>{label}</button>
        }
    };
    view! {
        <div class="segmented scope-choice" role="group" aria-label="Change">
            {button(Scope::Occurrence, "This event")}
            {button(Scope::Series, "All events")}
        </div>
    }
}

/// The occurrence a change or answer is about, given the scope.
fn scoped_occurrence(scope: Option<(RwSignal<Scope>, OccurrenceRef)>) -> Option<OccurrenceRef> {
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
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let event = details.as_ref().map(|details| details.event);
    let series = scope.is_none_or(|(scope, _)| scope.get_untracked() == Scope::Series);
    let save = move |submit: leptos::ev::SubmitEvent| {
        submit.prevent_default();
        let draft = match form.draft() {
            Ok(draft) => draft,
            Err(problem) => return error.set(Some(problem)),
        };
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
                    ui.notify(NoticeKind::Success, "Event saved");
                    editor.close();
                    ui.load_calendars().await;
                }
                Err(message) => error.set(Some(crate::errors::readable(&message).text)),
            }
        });
    };
    let title = if event.is_some() {
        "Edit event"
    } else {
        "New event"
    };
    let pending = details.as_ref().is_some_and(|details| details.pending);
    view! {
        <form class="dialog-body form event-form" on:submit=save>
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuCalendarPlus /></div>
                <div class="event-heading">
                    <h3>{title}</h3>
                    {pending.then(|| view! { <p>"A change waits to be saved on the server."</p> })}
                </div>
                {scope.map(|(scope, _)| view! { <ScopeChoice scope /> })}
            </div>
            <input class="event-title-input" placeholder="Title" aria-label="Title" autofocus bind:value=form.summary />
            <TimeFields form />
            <CalendarChoice calendar=form.calendar locked=event.is_some() />
            <label>"Location" <input bind:value=form.location placeholder="Add a place" /></label>
            {series.then(|| view! { <RepeatFields form /> })}
            <ReminderField form />
            <label>"Notes" <textarea rows="3" bind:value=form.description /></label>
            {move || error.get().map(|error| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{error}</p> })}
            <div class="dialog-actions event-actions">
                {event.map(|event| view! {
                    <div class="actions-start">
                        <DeleteButton event occurrence=scoped_occurrence(scope) />
                        <MoveButton event calendar=draft.calendar title=draft.summary.clone() recurring=scope.is_some() />
                    </div>
                })}
                <button type="button" on:click=move |_| editor.close()>"Cancel"</button>
                <button type="submit" class="primary" disabled=move || saving.get()>"Save"</button>
            </div>
        </form>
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

/// Deletes the event, or the one occurrence; asks once more before it does.
#[component]
fn DeleteButton(event: i64, occurrence: Option<OccurrenceRef>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let armed = RwSignal::new(false);
    let label = move || match (armed.get(), occurrence.is_some()) {
        (false, true) => "Delete this event",
        (false, false) => "Delete",
        (true, _) => "Click again to delete",
    };
    let delete = move |_| {
        if !armed.get_untracked() {
            armed.set(true);
            return;
        }
        leptos::task::spawn_local(async move {
            if ui
                .report(dav_api::delete_event(event, occurrence).await)
                .is_some()
            {
                ui.notify(NoticeKind::Success, "Event deleted");
                editor.close();
                ui.load_calendars().await;
            }
        });
    };
    view! {
        <button type="button" class="ghost danger-text" class:armed=move || armed.get() on:click=delete>
            <Icon icon=icondata::LuTrash2 />{label}
        </button>
    }
}

/// "Move to…": the event (a repeating one as the whole series) into another writable
/// calendar; nothing if there is none.
#[component]
fn MoveButton(event: i64, calendar: i64, title: String, recurring: bool) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let request = RwSignal::new(None::<MoveRequest>);
    let destinations = Memo::new(move |_| {
        ui.calendars()
            .with(|calendars| calendar_destinations(calendars, calendar))
    });
    let open = move |_| {
        let heading = if title.trim().is_empty() {
            "Move event".to_owned()
        } else {
            format!("Move “{}”", title.trim())
        };
        let hint = if recurring {
            "Choose the calendar it moves to. All its events move."
        } else {
            "Choose the calendar it moves to."
        };
        request.set(Some(MoveRequest {
            title: heading,
            hint: hint.to_owned(),
            destinations: destinations.get_untracked(),
        }));
    };
    let pick = Callback::new(move |target: i64| {
        let place = ui.calendars().with_untracked(|calendars| {
            calendars
                .iter()
                .find(|candidate| candidate.id == target)
                .map_or_default(|candidate| candidate.name.clone())
        });
        leptos::task::spawn_local(async move {
            if ui
                .report(dav_api::move_event(event, target).await)
                .is_some()
            {
                ui.notify(NoticeKind::Success, format!("Event moved to {place}"));
                editor.close();
                ui.load_calendars().await;
            }
        });
    });
    view! {
        {move || (!destinations.with(Vec::is_empty)).then(|| view! {
            <button type="button" class="ghost" on:click=open.clone()>
                <Icon icon=icondata::LuFolderInput />"Move to…"
            </button>
        })}
        <MoveDialog request on_pick=pick />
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
                {scope.map(|(scope, _)| view! { <ScopeChoice scope /> })}
            </div>
            {(!details.draft.location.is_empty()).then(|| view! {
                <p class="event-line"><Icon icon=icondata::LuMapPin />{details.draft.location.clone()}</p>
            })}
            {organizer.map(|organizer| view! { <p class="event-line"><Icon icon=icondata::LuUser />"Organized by " {organizer}</p> })}
            <div class="banner"><Icon icon=icondata::LuLock /><div class="banner-text"><p>{reason}</p></div></div>
            {invited.map(|participation| view! { <AnswerButtons event=details.event participation scope /> })}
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
    scope: Option<(RwSignal<Scope>, OccurrenceRef)>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let busy = RwSignal::new(false);
    let answer = move |response: InvitationResponse| {
        busy.set(true);
        let occurrence = scoped_occurrence(scope);
        leptos::task::spawn_local(async move {
            let result = dav_api::respond_to_event(event, occurrence, response).await;
            busy.set(false);
            if ui.report(result).is_some() {
                ui.notify(
                    NoticeKind::Success,
                    "Answered; the reply waits in the outbox",
                );
                editor.close();
                ui.load_calendars().await;
            }
        });
    };
    let button = move |response: InvitationResponse, label: &'static str| {
        view! { <button type="button" disabled=move || busy.get() on:click=move |_| answer(response)>{label}</button> }
    };
    view! {
        <div class="event-answer">
            <span>{participation_text(participation)}</span>
            <div class="event-answer-buttons">
                {button(InvitationResponse::Accept, "Accept")}
                {button(InvitationResponse::Tentative, "Maybe")}
                {button(InvitationResponse::Decline, "Decline")}
            </div>
        </div>
    }
}
