//! Making Hermod the program for `mailto:` links. No program may set that for the user, so
//! Hermod says where this system keeps the choice: in Settings → General and in the intro.

use crate::icon::Icon;
use leptos::prelude::*;

/// The systems whose way differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum System {
    Mac,
    Windows,
    Linux,
}

/// The system the app runs on, by the webview's user agent.
fn system() -> System {
    let agent = web_sys::window()
        .and_then(|window| window.navigator().user_agent().ok())
        .unwrap_or_default();
    system_of(&agent)
}

fn system_of(agent: &str) -> System {
    if agent.contains("Mac") {
        System::Mac
    } else if agent.contains("Windows") {
        System::Windows
    } else {
        System::Linux
    }
}

/// The steps on `system`.
fn steps(system: System) -> &'static [&'static str] {
    match system {
        System::Mac => &[
            "Open Apple Mail; it has the setting even without an account.",
            "Choose Mail → Settings → General.",
            "Set Default email reader to Hermod.",
        ],
        System::Windows => &[
            "Open Settings → Apps → Default apps.",
            "Find Hermod and make it the default for MAILTO.",
        ],
        System::Linux => &[
            "Choose Hermod as the email app in your desktop's default applications,",
            "or run: xdg-mime default <Hermod's .desktop file> x-scheme-handler/mailto",
        ],
    }
}

/// The steps to make Hermod the mail app on this system, as a numbered list.
#[component]
pub(crate) fn MailAppSteps() -> impl IntoView {
    view! {
        <ol class="mail-app-steps">
            {steps(system()).iter().map(|step| view! { <li>{*step}</li> }).collect_view()}
        </ol>
    }
}

/// The settings row: what the choice does, with the steps.
#[component]
pub(crate) fn MailAppRow() -> impl IntoView {
    view! {
        <div class="setting-row mail-app-row">
            <div class="setting-text">
                <span class="setting-label">
                    <Icon icon=icondata::LuMailCheck />
                    "Use Hermod for mailto: links"
                </span>
                <span class="hint">
                    "A click on an email address in your browser or another app then opens a new message here."
                </span>
                <MailAppSteps />
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_system_gets_its_own_steps() {
        let mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15";
        let windows = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Edg/120";
        let linux = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15";
        assert_eq!(system_of(mac), System::Mac);
        assert_eq!(system_of(windows), System::Windows);
        assert_eq!(system_of(linux), System::Linux);
        assert!(
            steps(System::Mac)
                .iter()
                .any(|step| step.contains("Default email reader"))
        );
        assert!(
            steps(System::Linux)
                .iter()
                .any(|step| step.contains("xdg-mime"))
        );
    }
}
