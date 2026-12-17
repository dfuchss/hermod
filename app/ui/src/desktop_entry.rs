//! The app menu entry of Settings → General on Linux: whether Hermod's desktop entry is
//! installed for this copy of Hermod, and installing, updating or removing it. The backend
//! decides whether there is one to offer; on macOS and Windows the row is not shown.

use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use crate::toasts::NewToast;
use hermod_protocol::DesktopEntryState;
use leptos::prelude::*;

crate::tauri::commands! {
    /// The entry's state; `None` where Hermod offers none.
    fn desktop_entry() -> Option<DesktopEntryState>;

    fn install_desktop_entry() -> DesktopEntryState;

    fn uninstall_desktop_entry() -> DesktopEntryState;
}

/// What the row says about `state`.
fn state_text(state: &DesktopEntryState) -> String {
    match state {
        DesktopEntryState::NotInstalled => {
            "Adds Hermod with its icon to your app menu, for you only.".to_owned()
        }
        DesktopEntryState::Installed => "Hermod is in your app menu, with its icon.".to_owned(),
        DesktopEntryState::OtherProgram { program } if program.is_empty() => {
            "The entry in your app menu starts another program, not this Hermod.".to_owned()
        }
        DesktopEntryState::OtherProgram { program } => {
            format!("The entry in your app menu starts {program}, not this Hermod.")
        }
    }
}

/// The install button's label: an entry for another program is updated.
fn install_label(state: &DesktopEntryState) -> &'static str {
    if matches!(state, DesktopEntryState::OtherProgram { .. }) {
        "Update"
    } else {
        "Install"
    }
}

/// The row; nothing unless the backend offers an entry.
#[component]
pub(crate) fn DesktopEntryRow() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let state = RwSignal::new(None::<DesktopEntryState>);
    let busy = RwSignal::new(false);
    leptos::task::spawn_local(async move {
        match desktop_entry().await {
            Ok(found) => {
                let _ = state.try_set(found);
            }
            // Only a page outside the app gets here (no backend): it shows no row.
            Err(error) => leptos::logging::warn!("{error}"),
        }
    });
    let change = move |install: bool| {
        busy.set(true);
        leptos::task::spawn_local(async move {
            let result = if install {
                install_desktop_entry().await
            } else {
                uninstall_desktop_entry().await
            };
            if let Some(changed) = ui.report(result) {
                let done = if install {
                    "Hermod is in your app menu"
                } else {
                    "Removed Hermod from your app menu"
                };
                ui.toast(NewToast::new(NoticeKind::Success, done));
                let _ = state.try_set(Some(changed));
            }
            let _ = busy.try_set(false);
        });
    };
    let is = move |wanted: fn(&DesktopEntryState) -> bool| {
        state.with(|state| state.as_ref().is_some_and(wanted))
    };
    let text = move || state.with(|state| state.as_ref().map(state_text));
    let label = move || state.with(|state| state.as_ref().map_or("Install", install_label));
    view! {
        <Show when=move || state.with(Option::is_some)>
            <div class="setting-row desktop-entry-row">
                <div class="setting-text">
                    <span class="setting-label">
                        <Icon icon=icondata::LuAppWindow />
                        "App menu entry"
                    </span>
                    <span class="hint" role="status">{text}</span>
                </div>
                <div class="setting-control">
                    <Show when=move || !is(|state| *state == DesktopEntryState::Installed)>
                        <button type="button" class="primary" disabled=move || busy.get() on:click=move |_| change(true)>{label}</button>
                    </Show>
                    <Show when=move || !is(|state| *state == DesktopEntryState::NotInstalled)>
                        <button type="button" class="danger-text" disabled=move || busy.get() on:click=move |_| change(false)>"Uninstall"</button>
                    </Show>
                </div>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_row_names_the_other_program_and_offers_an_update() {
        let other = DesktopEntryState::OtherProgram {
            program: "/opt/Hermod.AppImage".to_owned(),
        };
        assert!(state_text(&other).contains("/opt/Hermod.AppImage"));
        assert_eq!(install_label(&other), "Update");
        assert_eq!(install_label(&DesktopEntryState::NotInstalled), "Install");
        let unknown = DesktopEntryState::OtherProgram {
            program: String::new(),
        };
        assert!(state_text(&unknown).contains("another program"));
        assert!(state_text(&DesktopEntryState::Installed).contains("is in your app menu"));
    }
}
