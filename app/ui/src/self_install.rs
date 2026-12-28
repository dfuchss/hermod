//! Hermod's place in the desktop: its menu entry and opening `mailto:` links, by the
//! self-install library. Settings → General shows the library's section, the intro the next step
//! towards opening mail links.

use crate::icon::Icon;
use leptos::prelude::*;
use tauri_self_install_leptos::{
    Action, InstallState, Labels, LinkState, LinkStatus, LinkTarget, MenuEntryState,
    SelfInstallSection, System, use_self_install,
};

/// Provides the installer's state. Debug builds (development, the demo, the UI tests) offer
/// nothing in the backend: they show a sample state and never ask it.
pub(crate) fn provide() {
    if cfg!(debug_assertions) {
        tauri_self_install_leptos::provide_offline_self_install(sample_state());
    } else {
        tauri_self_install_leptos::provide_self_install();
    }
}

/// Hermod in the app menu of a Linux desktop, not yet the mail app.
fn sample_state() -> InstallState {
    InstallState {
        system: System::Linux,
        menu_entry: Some(MenuEntryState::Installed),
        links: vec![LinkState {
            target: mail_links(),
            status: LinkStatus::Registered,
        }],
    }
}

fn mail_links() -> LinkTarget {
    LinkTarget::Scheme("mailto".to_owned())
}

/// The section of Settings → General; nothing where there is nothing to offer.
#[component]
pub(crate) fn DesktopSection() -> impl IntoView {
    view! {
        <div class="self-install">
            <SelfInstallSection labels=labels() />
        </div>
    }
}

fn labels() -> Labels {
    Labels {
        not_installed: "Adds {app} with its icon to your {menu}, for you only.".to_owned(),
        installed: "{app} is in your {menu}, with its icon.".to_owned(),
        scheme: "Mail links".to_owned(),
        not_registered: "Add this {app} to your menu first; then it can open mail links."
            .to_owned(),
        registered: "Make {app} your mail app, and a click on an email address in your browser \
                     or another app opens a new message here."
            .to_owned(),
        is_default: "A click on an email address in your browser or another app opens a new \
                     message here."
            .to_owned(),
        unknown_default: "{app} can open mail links from your browser and other apps.".to_owned(),
        ..Labels::english("Hermod")
    }
}

/// What is next until a click on a mail link opens Hermod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MailLinkStep {
    AddToMenu,
    MakeDefault,
    Done,
    /// Hermod can do nothing here (a package, a build from source, a Mac download that was not
    /// moved yet): the user can.
    SystemSettings,
}

fn mail_link_step(state: &InstallState) -> MailLinkStep {
    let target = mail_links();
    let link = state.links.iter().find(|link| link.target == target);
    match link.map(|link| link.status) {
        Some(LinkStatus::Default) => MailLinkStep::Done,
        Some(LinkStatus::Registered | LinkStatus::Unknown) => MailLinkStep::MakeDefault,
        Some(LinkStatus::NotRegistered) if state.menu_entry.is_some() => MailLinkStep::AddToMenu,
        Some(LinkStatus::NotRegistered) | None => MailLinkStep::SystemSettings,
    }
}

impl MailLinkStep {
    fn text(self, system: System) -> &'static str {
        match (self, system) {
            (Self::AddToMenu, System::Windows) => {
                "First add Hermod to your Start menu, so Windows knows it."
            }
            (Self::AddToMenu, _) => "First add Hermod to your app menu, so your desktop knows it.",
            (Self::MakeDefault, System::Windows) => {
                "Windows lets only you choose: set Hermod as the default for MAILTO in its settings."
            }
            (Self::MakeDefault, _) => "Hermod can open mail links, but is not the default yet.",
            (Self::Done, _) => "Hermod opens mail links.",
            // macOS runs a download from a temporary place until it is moved.
            (Self::SystemSettings, System::MacOs) => {
                "First move Hermod to your Applications folder and start it from there."
            }
            (Self::SystemSettings, _) => {
                "Choose Hermod as the email app in your system's settings for default apps."
            }
        }
    }

    /// The button that takes the step, if Hermod can.
    fn button(self, system: System) -> Option<(&'static str, Action)> {
        match (self, system) {
            (Self::AddToMenu, System::Windows) => Some(("Add to Start menu", Action::Install)),
            (Self::AddToMenu, _) => Some(("Add to app menu", Action::Install)),
            (Self::MakeDefault, System::Windows) => {
                Some(("Open Windows settings…", Action::MakeDefault(mail_links())))
            }
            (Self::MakeDefault, _) => Some(("Set as default", Action::MakeDefault(mail_links()))),
            (Self::Done | Self::SystemSettings, _) => None,
        }
    }
}

/// The intro's card: the next step until Hermod opens mail links, with its button.
#[component]
pub(crate) fn MailLinkCard() -> impl IntoView {
    let install = use_self_install();
    let current = Memo::new(move |_| {
        let state = install.state().get().unwrap_or_default();
        (mail_link_step(&state), state.system)
    });
    let offered = move || {
        install
            .state()
            .with(|state| state.as_ref().is_some_and(InstallState::offers_anything))
    };
    view! {
        <div class="intro-card">
            {move || {
                let (step, system) = current.get();
                let done = step == MailLinkStep::Done;
                view! {
                    <p role="status" class=if done { "intro-added" } else { "intro-mail-links" }>
                        {done.then(|| view! { <Icon icon=icondata::LuCircleCheck /> })}
                        {step.text(system)}
                    </p>
                    {step.button(system).map(|(label, action)| view! {
                        <button type="button" disabled=move || install.busy().get()
                            on:click=move |_| install.run(action.clone())>{label}</button>
                    })}
                }
            }}
            {move || install.error().get().map(|error| view! {
                <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{error}</p>
            })}
        </div>
        <Show when=offered>
            <p class="hint">"You find this in Settings → General too."</p>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(menu_entry: Option<MenuEntryState>, status: Option<LinkStatus>) -> InstallState {
        InstallState {
            menu_entry,
            links: status
                .map(|status| LinkState {
                    target: mail_links(),
                    status,
                })
                .into_iter()
                .collect(),
            ..InstallState::default()
        }
    }

    #[test]
    fn mail_links_need_the_menu_entry_then_the_default() {
        let new = state(
            Some(MenuEntryState::NotInstalled),
            Some(LinkStatus::NotRegistered),
        );
        assert_eq!(mail_link_step(&new), MailLinkStep::AddToMenu);
        let mac = state(None, Some(LinkStatus::Registered));
        assert_eq!(mail_link_step(&mac), MailLinkStep::MakeDefault);
        for (status, step) in [
            (LinkStatus::NotRegistered, MailLinkStep::AddToMenu),
            (LinkStatus::Registered, MailLinkStep::MakeDefault),
            (LinkStatus::Unknown, MailLinkStep::MakeDefault),
            (LinkStatus::Default, MailLinkStep::Done),
        ] {
            let installed = state(Some(MenuEntryState::Installed), Some(status));
            assert_eq!(mail_link_step(&installed), step, "{status:?}");
        }
    }

    #[test]
    fn without_an_offer_the_system_settings_are_the_way() {
        let step = mail_link_step(&InstallState::default());
        assert_eq!(step, MailLinkStep::SystemSettings);
        assert_eq!(step.button(System::Linux), None);
    }

    #[test]
    fn windows_opens_its_settings() {
        let (label, action) = MailLinkStep::MakeDefault.button(System::Windows).unwrap();
        assert_eq!(label, "Open Windows settings…");
        assert_eq!(action, Action::MakeDefault(mail_links()));
    }
}
