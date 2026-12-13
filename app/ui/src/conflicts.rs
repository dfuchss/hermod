//! The changes to contacts and events the server did not take (it changed or deleted the item
//! meanwhile, or refused the change), each with the user's choice: keep mine (save it over
//! the server's version) or take theirs (drop the change). Nothing is overwritten silently.

use crate::dav_api;
use crate::errors::ErrorKind;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{ConflictChoice, DavConflict, DavItemKind, DavProblem};
use leptos::prelude::*;

/// The banner above the contacts and the agenda; nothing while no change waits.
#[component]
pub(crate) fn ConflictBanner() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let conflicts = LocalResource::new(move || {
        ui.dav_revision().track();
        // A failure to list them must not hide the view below.
        async move { dav_api::dav_conflicts().await.unwrap_or_default() }
    });
    view! {
        <Transition fallback=|| ()>
            {move || {
                conflicts.get().filter(|conflicts| !conflicts.is_empty()).map(|conflicts| view! {
                    <div class="conflicts" role="region" aria-label="Changes not saved">
                        {conflicts.into_iter().map(|conflict| view! { <ConflictRow conflict /> }).collect_view()}
                    </div>
                })
            }}
        </Transition>
    }
}

/// What happened, in words; for a contact moved to Local, that its copy there stays.
fn explanation(conflict: &DavConflict) -> String {
    let what = happened(conflict);
    if conflict.deletion && conflict.moved_to_local {
        format!(
            "{what} You moved it to Local: the copy there stays whichever you choose, so \
             keeping theirs leaves the contact in both places."
        )
    } else {
        what
    }
}

/// What happened to the change.
fn happened(conflict: &DavConflict) -> String {
    let what = match conflict.kind {
        DavItemKind::Contact => "contact",
        DavItemKind::Event => "event",
    };
    match (&conflict.problem, conflict.deletion) {
        (DavProblem::ChangedThere, true) => {
            format!("You deleted this {what}, but it was changed on the server meanwhile.")
        }
        (DavProblem::ChangedThere, false) => match conflict.kind {
            DavItemKind::Contact if conflict.keeps_their_changes => {
                "This contact was changed on the server after you edited it. \
                 Keep mine saves the fields you edited and keeps their other changes."
                    .to_owned()
            }
            DavItemKind::Contact => "This contact was changed on the server after you edited it. \
                 Keep mine saves your whole contact over theirs: their changes are lost."
                .to_owned(),
            DavItemKind::Event => "This event was changed on the server after you edited it. \
                 Keep mine saves your whole event over theirs: their changes are lost."
                .to_owned(),
        },
        (DavProblem::DeletedThere, _) => {
            format!("This {what} was deleted on the server after you edited it.")
        }
        (DavProblem::Refused(reason), _) => format!("The server refused the change: {reason}"),
    }
}

/// The two choices' labels for the conflict.
fn choices(conflict: &DavConflict) -> (&'static str, &'static str) {
    match (&conflict.problem, conflict.deletion) {
        (DavProblem::Refused(_), _) => ("Try again", "Discard my change"),
        (DavProblem::DeletedThere, _) => ("Keep mine", "Delete it here too"),
        (DavProblem::ChangedThere, true) => ("Delete anyway", "Keep theirs"),
        (DavProblem::ChangedThere, false) => ("Keep mine", "Keep theirs"),
    }
}

#[component]
fn ConflictRow(conflict: DavConflict) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let busy = RwSignal::new(false);
    let id = conflict.id;
    let notice = crate::toasts::conflict_notice(&conflict.account, &conflict.title).text;
    let notice = StoredValue::new(notice);
    let resolve = move |choice: ConflictChoice| {
        busy.set(true);
        // Read now: the banner may be gone (another view) when the server answers.
        let notice = notice.get_value();
        leptos::task::spawn_local(async move {
            let result = dav_api::resolve_dav_conflict(id, choice).await;
            busy.set(false);
            if ui.report(result).is_some() {
                // Its failure toast no longer applies (and could cover the editor's Save).
                ui.toasts().update(|stack| {
                    stack.dismiss_error(ErrorKind::Conflict, &notice);
                });
                let text = match choice {
                    ConflictChoice::KeepMine => {
                        "Your version is saved when the server is reachable"
                    }
                    ConflictChoice::TakeTheirs => "The server's version is kept",
                };
                ui.notify(NoticeKind::Success, text);
                ui.load_calendars().await;
            }
        });
    };
    let (mine, theirs) = choices(&conflict);
    let icon = match conflict.kind {
        DavItemKind::Contact => icondata::LuContact,
        DavItemKind::Event => icondata::LuCalendarX,
    };
    view! {
        <div class="banner error conflict">
            <Icon icon />
            <div class="banner-text">
                <strong>{format!("“{}” was not saved", conflict.title)}</strong>
                <p>{explanation(&conflict)}</p>
                <div class="banner-actions">
                    <button class="small" disabled=move || busy.get() on:click=move |_| resolve(ConflictChoice::KeepMine)>{mine}</button>
                    <button class="small" disabled=move || busy.get() on:click=move |_| resolve(ConflictChoice::TakeTheirs)>{theirs}</button>
                </div>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conflict(problem: DavProblem, deletion: bool) -> DavConflict {
        DavConflict {
            id: 1,
            account: "cloud".to_owned(),
            kind: DavItemKind::Contact,
            item: None,
            title: "Eve".to_owned(),
            deletion,
            problem,
            keeps_their_changes: true,
            moved_to_local: false,
        }
    }

    #[test]
    fn each_conflict_says_what_happened_and_offers_both_versions() {
        let changed = conflict(DavProblem::ChangedThere, false);
        assert!(explanation(&changed).contains("changed on the server"));
        assert!(explanation(&changed).contains("keeps their other changes"));
        let event = DavConflict {
            kind: DavItemKind::Event,
            ..conflict(DavProblem::ChangedThere, false)
        };
        assert!(explanation(&event).contains("their changes are lost"));
        let unbased = DavConflict {
            keeps_their_changes: false,
            ..changed.clone()
        };
        assert!(!explanation(&unbased).contains("keeps their other changes"));
        assert!(explanation(&unbased).contains("their changes are lost"));
        assert_eq!(choices(&changed), ("Keep mine", "Keep theirs"));
        let refused = conflict(DavProblem::Refused("read-only".to_owned()), false);
        assert!(explanation(&refused).ends_with("read-only"));
        assert_eq!(
            choices(&conflict(DavProblem::ChangedThere, true)).0,
            "Delete anyway"
        );
        let moved = DavConflict {
            moved_to_local: true,
            ..conflict(DavProblem::ChangedThere, true)
        };
        assert!(explanation(&moved).contains("the copy there stays"));
    }
}
