//! The intro: three short steps for the first start (add an account, make Hermod the mail app
//! for `mailto:` links, the main keyboard shortcuts). It opens by itself while there is no
//! account and it was never finished or skipped (`intro` in the General preferences);
//! the welcome page and Help → Intro tour open it again.

use crate::dialog::Modal;
use crate::icon::Icon;
use crate::keys;
use crate::self_install::MailLinkCard;
use crate::settings::{Settings, save_general};
use crate::state::Ui;
use hermod_protocol::IntroState;
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Account,
    MailApp,
    Shortcuts,
}

const STEPS: [Step; 3] = [Step::Account, Step::MailApp, Step::Shortcuts];

impl Step {
    fn index(self) -> usize {
        STEPS
            .iter()
            .position(|step| *step == self)
            .unwrap_or_default()
    }

    /// The next step (forward) or the previous one; None past the ends.
    fn neighbour(self, forward: bool) -> Option<Self> {
        let index = self.index();
        let next = if forward {
            index.checked_add(1)
        } else {
            index.checked_sub(1)
        };
        next.and_then(|index| STEPS.get(index).copied())
    }
}

/// The shortcuts the last step shows, spelled for [`keys::label`].
const TOUR: [(&[&str], &str); 8] = [
    (&["C"], "New message"),
    (&["J", "K"], "Next and previous message"),
    (&["E"], "Archive"),
    (&["R"], "Reply"),
    (&["/"], "Search"),
    (&["Mod+1", "Mod+2", "Mod+3"], "Mail, calendar and contacts"),
    (&["Mod+,"], "Settings"),
    (&["?"], "Every shortcut"),
];

/// The step the intro shows; None while it is closed. Provided by the app.
#[derive(Clone, Copy)]
pub(crate) struct Intro {
    step: RwSignal<Option<Step>>,
}

impl Intro {
    pub(crate) fn provide() -> Self {
        let intro = Self {
            step: RwSignal::new(None),
        };
        provide_context(intro);
        intro
    }

    /// Opens the intro at its first step.
    pub(crate) fn start(self) {
        self.step.set(Some(Step::Account));
    }

    /// Closes the intro (finished or skipped); it no longer opens by itself.
    fn finish(self, ui: Ui, settings: Settings) {
        self.step.set(None);
        let intro = settings.general.with_untracked(|general| general.intro);
        if needs_saving(settings.loaded.get_untracked(), intro) {
            save_general(ui, settings, |general| general.intro = IntroState::Done);
        }
    }
}

/// Whether closing the intro saves it as done: once, and only over preferences read from the
/// backend. Before that `general` holds the defaults, and saving would write them over the
/// user's own (Help → Intro tour can be finished before they arrive, or after reading failed).
fn needs_saving(loaded: bool, intro: IntroState) -> bool {
    loaded && intro == IntroState::Due
}

/// The intro dialog. While the add-account dialog it opened is up, it steps aside.
#[component]
pub(crate) fn IntroWizard() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let settings = expect_context::<Settings>();
    let intro = expect_context::<Intro>();
    // Once the preferences and the accounts are known: the first start opens the intro.
    let decided = StoredValue::new(false);
    Effect::new(move |_| {
        if decided.get_value() || !settings.loaded.get() || !ui.accounts_loaded.get() {
            return;
        }
        decided.set_value(true);
        if ui.accounts.with_untracked(Vec::is_empty)
            && settings
                .general
                .with_untracked(|general| general.intro == IntroState::Due)
        {
            intro.start();
        }
    });
    let open =
        Signal::derive(move || intro.step.with(Option::is_some) && !ui.adding_account().get());
    let close = move || {
        // Closed to make room for the add-account dialog: the intro goes on afterwards.
        if !ui.adding_account().get_untracked() {
            intro.finish(ui, settings);
        }
    };
    view! {
        <Modal open on_close=close class="intro-dialog">
            <IntroBody />
        </Modal>
    }
}

#[component]
fn IntroBody() -> impl IntoView {
    let intro = expect_context::<Intro>();
    let step = move || intro.step.get().unwrap_or(Step::Account);
    let body = NodeRef::<html::Div>::new();
    focus_primary_on_step_change(intro, body);
    view! {
        <div class="dialog-body intro" node_ref=body>
            <div class="intro-progress" role="img" aria-label=move || format!("Step {} of {}", step().index() + 1, STEPS.len())>
                {STEPS.into_iter().map(|dot| view! {
                    <span class="intro-dot" class:done={move || dot.index() < step().index()} class:current={move || dot == step()}></span>
                }).collect_view()}
            </div>
            <div class="intro-steps">
                <StepPanel shown=Step::Account><AccountStep /></StepPanel>
                <StepPanel shown=Step::MailApp><MailAppStep /></StepPanel>
                <StepPanel shown=Step::Shortcuts><ShortcutsStep /></StepPanel>
            </div>
            <IntroActions />
        </div>
    }
}

/// One step. All of them are laid out in the same place and only the current one shows, so the
/// dialog is as tall as the tallest step from the start and keeps its height.
#[component]
fn StepPanel(shown: Step, children: Children) -> impl IntoView {
    let intro = expect_context::<Intro>();
    let hidden = move || intro.step.get().unwrap_or(Step::Account) != shown;
    view! { <div class="intro-step" inert=hidden>{children()}</div> }
}

/// The browser honours `autofocus` only as the dialog opens; a later step's main button is
/// focused here, once the step is drawn. The old one may be gone (Back on the first step).
fn focus_primary_on_step_change(intro: Intro, body: NodeRef<html::Div>) {
    Effect::new(move |_| {
        intro.step.track();
        request_animation_frame(move || {
            let button = body
                .try_get_untracked()
                .flatten()
                .and_then(|body| {
                    body.query_selector("[autofocus]:not([inert] *)")
                        .ok()
                        .flatten()
                })
                .and_then(|found| found.dyn_into::<web_sys::HtmlElement>().ok());
            if let Some(button) = button
                && let Err(error) = button.focus()
            {
                web_sys::console::error_1(&error);
            }
        });
    });
}

/// Whether the first step still waits for its account: "Add account" is its main button then,
/// not "Next".
fn needs_account(step: Step, has_account: bool) -> bool {
    step == Step::Account && !has_account
}

/// Skip, Back and Next (Done at the end).
#[component]
fn IntroActions() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let settings = expect_context::<Settings>();
    let intro = expect_context::<Intro>();
    let step = move || intro.step.get().unwrap_or(Step::Account);
    let go = move |forward: bool| match step().neighbour(forward) {
        Some(next) => intro.step.set(Some(next)),
        None if forward => intro.finish(ui, settings),
        None => {}
    };
    let last = move || step().neighbour(true).is_none();
    let secondary = move || needs_account(step(), !ui.accounts.with(Vec::is_empty));
    view! {
        <div class="dialog-actions intro-actions">
            <Show when=move || !last()>
                <button type="button" class="ghost intro-skip" on:click=move |_| intro.finish(ui, settings)>"Skip"</button>
            </Show>
            <Show when=move || step().neighbour(false).is_some()>
                <button type="button" class="ghost" on:click=move |_| go(false)>
                    <Icon icon=icondata::LuArrowLeft />"Back"
                </button>
            </Show>
            <button type="button" class:primary=move || !secondary() autofocus=move || !secondary()
                on:click=move |_| go(true)>
                {move || if last() { "Done" } else { "Next" }}
                <Show when=move || !last()><Icon icon=icondata::LuArrowRight /></Show>
            </button>
        </div>
    }
}

/// The heading of a step with its icon.
#[component]
fn StepHeader(icon: icondata::Icon, title: &'static str, text: &'static str) -> impl IntoView {
    view! {
        <div class="intro-header">
            <span class="intro-icon"><Icon icon /></span>
            <h3>{title}</h3>
            <p class="dialog-text">{text}</p>
        </div>
    }
}

#[component]
fn AccountStep() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let intro = expect_context::<Intro>();
    let accounts = move || {
        ui.accounts.with(|accounts| {
            accounts
                .iter()
                .map(|account| account.id.clone())
                .collect::<Vec<_>>()
        })
    };
    // On to the next step: it is there when the add-account dialog closes.
    let add = move |_| {
        intro.step.set(Some(Step::MailApp));
        ui.adding_account().set(true);
    };
    let none = move || needs_account(Step::Account, !ui.accounts.with(Vec::is_empty));
    view! {
        <StepHeader icon=icondata::LuUserPlus title="Add your mail account"
            text="Type your address and Hermod finds the server settings. It keeps a copy of your mail on this computer, so you can read and search offline." />
        <div class="intro-card">
            {move || {
                let added = accounts();
                if added.is_empty() {
                    view! { <p class="hint">"IMAP and POP3; contacts and calendars over CardDAV and CalDAV."</p> }.into_any()
                } else {
                    view! {
                        <p class="intro-added"><Icon icon=icondata::LuCircleCheck />{format!("Added: {}", added.join(", "))}</p>
                    }.into_any()
                }
            }}
            <button type="button" class:primary=none autofocus=none on:click=add>
                <Icon icon=icondata::LuUserPlus />
                {move || if none() { "Add account" } else { "Add another account" }}
            </button>
        </div>
    }
}

#[component]
fn MailAppStep() -> impl IntoView {
    view! {
        <StepHeader icon=icondata::LuMailCheck title="Open mail links in Hermod"
            text="Make Hermod your mail app, and a click on an email address in your browser or another app opens a new message here." />
        <MailLinkCard />
    }
}

#[component]
fn ShortcutsStep() -> impl IntoView {
    let ui = expect_context::<Ui>();
    // Without an account there is no sidebar yet.
    let help = move || {
        if ui.accounts.with(Vec::is_empty) {
            "Once you have an account, Help (?) at the bottom of the sidebar has every shortcut \
             and this tour."
        } else {
            "Help (?) at the bottom of the sidebar has every shortcut and opens this tour again."
        }
    };
    let tour = TOUR
        .iter()
        .map(|(shown, description)| {
            view! {
                <dt>{shown.iter().map(|key| view! { <kbd>{keys::label(key)}</kbd> }).collect_view()}</dt>
                <dd>{*description}</dd>
            }
        })
        .collect_view();
    view! {
        <StepHeader icon=icondata::LuKeyboard title="Work from the keyboard"
            text="Single keys act on the list and the open message, outside text fields." />
        <dl class="intro-shortcuts">{tour}</dl>
        <p class="hint">{help}</p>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_intro_is_saved_once_and_only_over_read_preferences() {
        assert!(needs_saving(true, IntroState::Due));
        assert!(!needs_saving(true, IntroState::Done));
        assert!(!needs_saving(false, IntroState::Due));
    }

    #[test]
    fn adding_the_account_leads_only_the_first_step_without_one() {
        assert!(needs_account(Step::Account, false));
        assert!(!needs_account(Step::Account, true));
        assert!(!needs_account(Step::MailApp, false));
    }

    #[test]
    fn the_steps_run_in_order() {
        assert_eq!(Step::Account.neighbour(true), Some(Step::MailApp));
        assert_eq!(Step::MailApp.neighbour(true), Some(Step::Shortcuts));
        assert_eq!(Step::Shortcuts.neighbour(true), None);
        assert_eq!(Step::Account.neighbour(false), None);
        assert_eq!(Step::Shortcuts.neighbour(false), Some(Step::MailApp));
    }

    #[test]
    fn the_tour_lists_only_real_shortcuts() {
        let listed = |key: &str| {
            crate::shortcuts::SECTIONS
                .iter()
                .flat_map(|(_, shortcuts)| shortcuts.iter())
                .any(|shortcut| shortcut.keys.contains(&key))
        };
        for (shown, _) in TOUR {
            for key in shown {
                let plain = key.to_ascii_lowercase();
                assert!(key.starts_with("Mod+") || listed(&plain), "{key}");
            }
        }
    }
}
