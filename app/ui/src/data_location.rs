//! The Location part of Settings > Storage: the folder of the mail data, showing it in the
//! file manager, moving the data to another folder (or back to the default one), and
//! removing the copy a move left behind. The backend asks for the folder and checks it; this
//! shows what it found and asks before anything happens.

use crate::dialog::Modal;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use crate::storage::size_text;
use crate::tauri::call;
use crate::toasts::NewToast;
use gloo_timers::future::TimeoutFuture;
use hermod_protocol::{
    DataDirMoveMode, DataDirMoveProgress, DataDirMoved, DataDirTarget, DataLocation,
};
use leptos::prelude::*;
use serde::Serialize;
use std::cell::Cell;
use std::rc::Rc;

/// How often a running move is asked how far it got.
const POLL_MILLISECONDS: u32 = 300;

/// What the dialog shows.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    Closed,
    /// An empty folder: copy the data there?
    Confirm(DataDirTarget),
    /// A folder with Hermod data: use it as it is?
    UseExisting(DataDirTarget),
    Moving(DataDirMoveProgress),
    Done(DataDirMoved),
    /// Remove the old copy at this path?
    RemoveOld(String),
}

#[derive(Serialize)]
struct ChooseArgument {
    default: bool,
}

#[derive(Serialize)]
struct MoveArguments {
    token: u64,
    mode: DataDirMoveMode,
}

/// The location, the dialog and their actions.
#[derive(Clone, Copy)]
struct Location {
    ui: Ui,
    shown: RwSignal<Option<DataLocation>>,
    step: RwSignal<Step>,
}

impl Location {
    /// A field of the shown location.
    fn field(self, read: fn(&DataLocation) -> Option<String>) -> Option<String> {
        self.shown.with(|shown| shown.as_ref().and_then(read))
    }

    /// `HERMOD_DATA_DIR` names the folder.
    fn overridden(self) -> bool {
        self.shown
            .with(|shown| shown.as_ref().is_some_and(|shown| shown.overridden))
    }

    /// Another folder than the default one is in use (and chosen here).
    fn custom(self) -> bool {
        self.shown.with(|shown| {
            shown
                .as_ref()
                .is_some_and(|shown| shown.path != shown.default_path && !shown.overridden)
        })
    }

    /// No move can start: the folder is set from outside, a restart is due, or the dialog is
    /// open.
    fn fixed(self) -> bool {
        self.overridden()
            || self.field(|shown| shown.next.clone()).is_some()
            || self.step.with(|step| *step != Step::Closed)
    }

    fn load(self) {
        leptos::task::spawn_local(async move {
            if let Some(loaded) = self.ui.report(call("data_location", ()).await) {
                let _ = self.shown.try_set(Some(loaded));
            }
        });
    }

    /// Asks the backend for a folder (or the default one) and shows what it found.
    fn choose(self, default: bool) {
        leptos::task::spawn_local(async move {
            let chosen =
                call::<Option<DataDirTarget>>("choose_data_dir", ChooseArgument { default });
            if let Some(Some(target)) = self.ui.report(chosen.await) {
                let step = if target.existing {
                    Step::UseExisting(target)
                } else {
                    Step::Confirm(target)
                };
                let _ = self.step.try_set(step);
            }
        });
    }

    fn start_move(self, target: &DataDirTarget, mode: DataDirMoveMode) {
        let arguments = MoveArguments {
            token: target.token,
            mode,
        };
        self.step.set(Step::Moving(DataDirMoveProgress::default()));
        let done = Rc::new(Cell::new(false));
        leptos::task::spawn_local(self.follow(Rc::clone(&done)));
        leptos::task::spawn_local(async move {
            let result = call::<DataDirMoved>("move_data_dir", arguments).await;
            done.set(true);
            match result {
                Ok(moved) => {
                    let _ = self.step.try_set(Step::Done(moved));
                }
                Err(error) => {
                    let _ = self.step.try_set(Step::Closed);
                    self.ui.error(&error);
                }
            }
            self.load();
        });
    }

    /// Shows the progress of the running move until `done` is set.
    async fn follow(self, done: Rc<Cell<bool>>) {
        while !done.get() {
            TimeoutFuture::new(POLL_MILLISECONDS).await;
            let progress = call::<DataDirMoveProgress>("data_dir_move_progress", ()).await;
            if let Ok(progress) = progress
                && !done.get()
                && matches!(self.step.get_untracked(), Step::Moving(_))
            {
                let _ = self.step.try_set(Step::Moving(progress));
            }
        }
    }

    fn remove_old(self) {
        self.step.set(Step::Closed);
        leptos::task::spawn_local(async move {
            if let Some(removed) = self
                .ui
                .report(call::<String>("remove_old_data_dir", ()).await)
            {
                let text = format!("Removed the old copy in {removed}");
                self.ui.toast(NewToast::new(NoticeKind::Success, text));
            }
            self.load();
        });
    }

    fn reveal(self) {
        leptos::task::spawn_local(async move {
            self.ui.report(call::<()>("reveal_data_dir", ()).await);
        });
    }
}

/// The folder of the mail data and what can be done with it.
#[component]
pub(crate) fn DataLocationSection() -> impl IntoView {
    let location = Location {
        ui: expect_context::<Ui>(),
        shown: RwSignal::new(None),
        step: RwSignal::new(Step::Closed),
    };
    location.load();
    let path = move || location.field(|shown| Some(shown.path.clone()));
    let next = move || location.field(|shown| shown.next.clone());
    let reveal_label = move || location.field(|shown| Some(shown.reveal_label.clone()));
    view! {
        <h3 class="settings-subheading">"Location"</h3>
        <p class="hint settings-subhint">"The folder of the mail, its index and Hermod's other data on this computer. Accounts and settings stay where they are."</p>
        <div class="settings-group data-location">
            <div class="setting-row">
                <div class="setting-text">
                    <span class="setting-label">"Mail data folder"</span>
                    <span class="hint data-path" title=path>{path}</span>
                    <Show when=move || location.overridden()>
                        <span class="hint">"Set by HERMOD_DATA_DIR, which wins over a folder chosen here."</span>
                    </Show>
                    {move || next().map(|next| view! { <span class="hint">{format!("Hermod uses {next} from its next start.")}</span> })}
                </div>
                <div class="setting-control">
                    <button type="button" on:click=move |_| location.reveal()>{reveal_label}</button>
                    <button type="button" disabled=move || location.fixed() on:click=move |_| location.choose(false)>"Move…"</button>
                </div>
            </div>
            <OtherFolders location />
        </div>
        <MoveDialog location />
    }
}

/// The default folder (when another is used) and the old copy (when a move left one).
#[component]
fn OtherFolders(location: Location) -> impl IntoView {
    let default_path = move || location.field(|shown| Some(shown.default_path.clone()));
    let previous = move || location.field(|shown| shown.previous.clone());
    view! {
        <Show when=move || location.custom()>
            <div class="setting-row">
                <div class="setting-text">
                    <span class="setting-label">"Default folder"</span>
                    <span class="hint data-path">{default_path}</span>
                </div>
                <div class="setting-control">
                    <button type="button" disabled=move || location.fixed() on:click=move |_| location.choose(true)>"Reset to default location"</button>
                </div>
            </div>
        </Show>
        {move || previous().map(|old| {
            let asked = old.clone();
            view! {
                <div class="setting-row">
                    <div class="setting-text">
                        <span class="setting-label">"Old copy"</span>
                        <span class="hint data-path">{old}</span>
                        <span class="hint">"Left behind by the last move. Hermod no longer uses it."</span>
                    </div>
                    <div class="setting-control">
                        <button type="button" class="danger-text" on:click=move |_| location.step.set(Step::RemoveOld(asked.clone()))>"Remove old copy"</button>
                    </div>
                </div>
            }
        })}
    }
}

/// Asks before a move, shows its progress and its end, and asks before removing the old copy.
#[component]
fn MoveDialog(location: Location) -> impl IntoView {
    let step = location.step;
    let open = Signal::derive(move || step.with(|step| *step != Step::Closed));
    let close = move || step.set(Step::Closed);
    let default_path = move || {
        location
            .shown
            .with(|shown| shown.as_ref().map(|shown| shown.default_path.clone()))
    };
    view! {
        <Modal open on_close=close class="data-move-dialog">
            <div class="dialog-body">
                {move || match step.get() {
                    Step::Closed => ().into_any(),
                    Step::Confirm(target) => {
                        let back = default_path().as_deref() == Some(target.path.as_str());
                        confirm_view(location, target, back).into_any()
                    }
                    Step::UseExisting(target) => existing_view(location, target).into_any(),
                    Step::Moving(progress) => moving_view(progress).into_any(),
                    Step::Done(moved) => done_view(location, &moved).into_any(),
                    Step::RemoveOld(old) => remove_view(location, old).into_any(),
                }}
            </div>
        </Modal>
    }
}

fn header(title: &'static str, path: String, danger: bool) -> impl IntoView {
    view! {
        <div class="dialog-header">
            <div class="dialog-icon" class:danger-icon=danger><Icon icon=icondata::LuHardDrive /></div>
            <div>
                <h3>{title}</h3>
                <p class="data-path">{path}</p>
            </div>
        </div>
    }
}

fn confirm_view(location: Location, target: DataDirTarget, back: bool) -> impl IntoView {
    let title = if back {
        "Move mail data back to the default folder?"
    } else {
        "Move mail data here?"
    };
    let space = format!(
        "Needs about {}; {} are free there.",
        size_text(target.required_bytes),
        size_text(target.free_bytes)
    );
    let path = target.path.clone();
    view! {
        {header(title, path, false)}
        <p class="dialog-text tabular">{space}</p>
        <p class="dialog-text">"Hermod stops syncing, copies the data, checks the copy and restarts on it. The current copy stays where it is until you remove it."</p>
        <div class="dialog-actions">
            <button type="button" on:click=move |_| location.step.set(Step::Closed)>"Cancel"</button>
            <button type="button" class="primary" autofocus on:click=move |_| location.start_move(&target, DataDirMoveMode::Copy)>"Move"</button>
        </div>
    }
}

fn existing_view(location: Location, target: DataDirTarget) -> impl IntoView {
    let path = target.path.clone();
    let replaced = target.clone();
    let (age, newer) = ages(&target);
    let warning = if newer {
        "The data in this folder changed more recently than the data Hermod uses now. Replacing it deletes that newer data for good, including mail and contacts in Local that exist only there."
    } else {
        "The data in this folder may be newer than the data Hermod uses now. Replacing it deletes it for good, including mail and contacts in Local that exist only there."
    };
    view! {
        {header("This folder holds Hermod data already", path, true)}
        <p class="dialog-text">{age}</p>
        <p class="dialog-text"><strong>"Use it as is"</strong>" restarts Hermod on that data and copies nothing. The data Hermod uses now stays where it is but is no longer shown, including mail that exists only there (local folders, drafts, unsent mail) and the contacts in Local."</p>
        <p class="dialog-text"><strong>"Replace it"</strong>" copies the current data there and deletes Hermod's files in the folder, nothing else. "<strong>{warning}</strong></p>
        <div class="dialog-actions">
            <button type="button" class="primary" autofocus on:click=move |_| location.step.set(Step::Closed)>"Cancel"</button>
            <button type="button" on:click=move |_| location.start_move(&target, DataDirMoveMode::UseExisting)>"Use it as is"</button>
            <button type="button" class="danger-button" on:click=move |_| location.start_move(&replaced, DataDirMoveMode::Replace)>"Replace it"</button>
        </div>
    }
}

/// When the data in the folder and the data in use last changed, and whether the folder's is
/// the newer.
fn ages(target: &DataDirTarget) -> (String, bool) {
    match (target.target_modified, target.current_modified) {
        (Some(there), Some(here)) => (
            format!(
                "Its data last changed {}; the data Hermod uses now last changed {}.",
                crate::format::day_time(there),
                crate::format::day_time(here)
            ),
            there > here,
        ),
        _ => (
            "Hermod cannot tell whether it is older or newer than the data it uses now.".to_owned(),
            false,
        ),
    }
}

fn moving_view(progress: DataDirMoveProgress) -> impl IntoView {
    let copied = if progress.total_bytes == 0 {
        "Preparing…".to_owned()
    } else {
        format!(
            "{} of {}",
            size_text(progress.copied_bytes),
            size_text(progress.total_bytes)
        )
    };
    view! {
        <div class="dialog-header">
            <div class="dialog-icon"><Icon icon=icondata::LuHardDrive /></div>
            <div><h3>"Moving mail data…"</h3></div>
        </div>
        <progress class="transfer-progress" aria-label="Copied"
            max=progress.total_bytes.max(1).to_string() value=progress.copied_bytes.to_string()></progress>
        <p class="dialog-text tabular" role="status">{copied}</p>
        <p class="dialog-text">"Hermod restarts once the copy is checked."</p>
    }
}

/// The move is done. A restart follows by itself a moment later (the app holds the store until
/// then), so there is nothing to confirm; only a move without a restart (the demo) has an OK.
fn done_view(location: Location, moved: &DataDirMoved) -> impl IntoView {
    let restarting = moved.restarting;
    let text = if restarting {
        "Hermod restarts in a moment and then uses the new folder."
    } else {
        "Hermod uses the new folder from its next start."
    };
    view! {
        {header("Mail data moved", moved.path.clone(), false)}
        <p class="dialog-text" role="status">{text}</p>
        <Show when=move || !restarting>
            <div class="dialog-actions">
                <button type="button" class="primary" autofocus on:click=move |_| location.step.set(Step::Closed)>"OK"</button>
            </div>
        </Show>
    }
}

fn remove_view(location: Location, old: String) -> impl IntoView {
    view! {
        {header("Remove the old copy?", old, true)}
        <p class="dialog-text">"Hermod no longer uses this folder. Removing it deletes the mail data in it for good."</p>
        <div class="dialog-actions">
            <button type="button" autofocus on:click=move |_| location.step.set(Step::Closed)>"Cancel"</button>
            <button type="button" class="danger-button" on:click=move |_| location.remove_old()>"Remove"</button>
        </div>
    }
}
