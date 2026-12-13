//! "Move to…" in the event editor: the event (a repeating one as the whole series) into another
//! writable calendar. Changes made in the form go along: for the series they are saved and
//! moved in one step; for one occurrence the user chooses to save them first or to move
//! without them.

use crate::dav_api;
use crate::dialog::Modal;
use crate::event_editor::{EventEditor, Scope, scoped_occurrence};
use crate::event_fields::DraftForm;
use crate::icon::Icon;
use crate::move_dialog::{MoveDialog, MoveRequest, calendar_destinations};
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{EventDraft, OccurrenceRef};
use leptos::prelude::*;

/// The event the button moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MoveTarget {
    pub(crate) event: i64,
    pub(crate) calendar: i64,
    pub(crate) title: String,
    /// The form's fields as opened; None if they could not be read.
    pub(crate) pristine: Option<EventDraft>,
}

/// What a move does with the form.
#[derive(Debug, Clone)]
enum Plan {
    /// Nothing changed (or the user leaves the changes): just move.
    Move,
    /// Save the changed series in the target calendar (the backend saves, then moves).
    Series(EventDraft),
    /// Save the changed occurrence, then move the series.
    Occurrence(OccurrenceRef, EventDraft),
}

/// A move waiting for the user's choice about the changes to one occurrence.
#[derive(Debug, Clone)]
struct Asked {
    calendar: i64,
    occurrence: OccurrenceRef,
    draft: EventDraft,
}

#[component]
pub(crate) fn MoveButton(
    target: MoveTarget,
    form: DraftForm,
    scope: Option<(RwSignal<Scope>, OccurrenceRef)>,
    /// The editor is saving or moving: nothing else starts meanwhile.
    busy: RwSignal<bool>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let request = RwSignal::new(None::<MoveRequest>);
    let asked = RwSignal::new(None::<Asked>);
    let (event, current) = (target.event, target.calendar);
    let destinations = Memo::new(move |_| {
        ui.calendars()
            .with(|calendars| calendar_destinations(calendars, current))
    });
    let open = {
        let title = target.title.clone();
        move |_| {
            request.set(Some(MoveRequest {
                title: heading(&title),
                hint: hint(scope.is_some()).to_owned(),
                destinations: destinations.get_untracked(),
            }));
        }
    };
    let pristine = target.pristine;
    let pick = Callback::new(move |calendar: i64| {
        let draft = match form.draft() {
            Ok(draft) => draft,
            Err(problem) => return ui.notify(NoticeKind::Error, problem),
        };
        if pristine.as_ref() == Some(&draft) {
            return run(ui, editor, busy, (event, calendar), Plan::Move);
        }
        // Saving the changes would tell the attendees of them unasked, and an event with
        // attendees does not move anyway: refused before anything is saved.
        let invites = !draft.attendees.is_empty()
            || pristine
                .as_ref()
                .is_some_and(|pristine| !pristine.attendees.is_empty());
        if invites {
            return ui.notify(NoticeKind::Error, WITH_ATTENDEES);
        }
        match scoped_occurrence(scope) {
            None => run(ui, editor, busy, (event, calendar), Plan::Series(draft)),
            Some(occurrence) => asked.set(Some(Asked {
                calendar,
                occurrence,
                draft,
            })),
        }
    });
    view! {
        {move || (!destinations.with(Vec::is_empty)).then(|| view! {
            <button type="button" class="ghost" disabled=move || busy.get() on:click=open.clone()>
                <Icon icon=icondata::LuFolderInput />"Move to…"
            </button>
        })}
        <MoveDialog request on_pick=pick />
        <SaveFirst asked event busy />
    }
}

/// Why changes to an event with attendees do not go along with a move.
const WITH_ATTENDEES: &str = "This event has attendees. Moving it could tell them it was \
     cancelled, so move it in another calendar app. Nothing was saved.";

fn heading(title: &str) -> String {
    if title.trim().is_empty() {
        "Move event".to_owned()
    } else {
        format!("Move “{}”", title.trim())
    }
}

fn hint(recurring: bool) -> &'static str {
    if recurring {
        "Choose the calendar it moves to. All its events move."
    } else {
        "Choose the calendar it moves to."
    }
}

/// Changes to one occurrence and a move of the series: save them first, or move without them.
#[component]
fn SaveFirst(asked: RwSignal<Option<Asked>>, event: i64, busy: RwSignal<bool>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let choose = move |save: bool| {
        let Some(chosen) = asked.get_untracked() else {
            return;
        };
        asked.set(None);
        let plan = if save {
            Plan::Occurrence(chosen.occurrence, chosen.draft)
        } else {
            Plan::Move
        };
        run(ui, editor, busy, (event, chosen.calendar), plan);
    };
    view! {
        <Modal open=Signal::derive(move || asked.with(Option::is_some)) on_close=move || asked.set(None) class="save-first-dialog">
            <div class="dialog-body">
                <div class="dialog-header">
                    <div class="dialog-icon"><Icon icon=icondata::LuFolderInput /></div>
                    <div>
                        <h3>"Save your changes first?"</h3>
                        <p>"Your changes are to this event only. The whole series moves."</p>
                    </div>
                </div>
                <div class="dialog-actions">
                    <button type="button" on:click=move |_| asked.set(None)>"Cancel"</button>
                    <button type="button" on:click=move |_| choose(false)>"Move without changes"</button>
                    <button type="button" class="primary" autofocus on:click=move |_| choose(true)>"Save and move"</button>
                </div>
            </div>
        </Modal>
    }
}

/// Carries out the move of `event` into `calendar` (the pair) the way `plan` says, unless the
/// editor is `busy` saving or moving already.
fn run(
    ui: Ui,
    editor: EventEditor,
    busy: RwSignal<bool>,
    (event, calendar): (i64, i64),
    plan: Plan,
) {
    if busy.get_untracked() {
        return;
    }
    busy.set(true);
    let place = ui.calendars().with_untracked(|calendars| {
        calendars
            .iter()
            .find(|candidate| candidate.id == calendar)
            .map_or_default(|candidate| candidate.name.clone())
    });
    leptos::task::spawn_local(async move {
        let result = match plan {
            Plan::Move => dav_api::move_event(event, calendar).await.map(drop),
            Plan::Series(draft) => {
                let moved = EventDraft { calendar, ..draft };
                dav_api::update_event(event, None, &moved).await
            }
            Plan::Occurrence(occurrence, draft) => {
                match dav_api::update_event(event, Some(occurrence), &draft).await {
                    Ok(()) => dav_api::move_event(event, calendar)
                        .await
                        .map(drop)
                        .map_err(|error| {
                            format!("Your changes were saved, but the event was not moved: {error}")
                        }),
                    Err(error) => Err(error),
                }
            }
        };
        busy.set(false);
        if ui.report(result).is_some() {
            ui.notify(NoticeKind::Success, format!("Event moved to {place}"));
            editor.close();
            ui.load_calendars().await;
        }
    });
}
