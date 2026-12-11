//! Mail rules in the UI: the Rules section of the settings (the ordered list: add, edit,
//! reorder, turn on and off, delete), "Run rules now" on a folder, "Create rule from this
//! message…" in the reader, and the rule events of the engine. The editor dialog is in
//! `rule_editor.rs`.

use crate::icon::Icon;
use crate::rule_form::{RuleForm, summary};
use crate::state::{NoticeKind, Ui};
use crate::tauri::call;
use crate::toasts::{NewToast, ToastAction};
use hermod_protocol::{EngineEvent, MailRule, MailboxSummary, RuleRun};
use leptos::prelude::*;
use serde::Serialize;
use std::cell::Cell;

thread_local! {
    /// The rules of the main window, for code outside the reactive tree (engine events).
    static CURRENT: Cell<Option<Rules>> = const { Cell::new(None) };
}

/// A rule open in the editor: where it is in the list (None: a new one) and the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Editing {
    pub index: Option<usize>,
    pub form: RuleForm,
}

/// The rules as the backend has them, and the rule being edited.
#[derive(Clone, Copy)]
pub(crate) struct Rules {
    pub list: RwSignal<Vec<MailRule>>,
    pub editing: RwSignal<Option<Editing>>,
}

#[derive(Serialize)]
struct RulesArgument<'a> {
    rules: &'a [MailRule],
}

impl Rules {
    /// Provides the rules (loaded once the backend is there).
    pub(crate) fn provide() -> Self {
        let rules = Self {
            list: RwSignal::new(Vec::new()),
            editing: RwSignal::new(None),
        };
        provide_context(rules);
        CURRENT.with(|current| current.set(Some(rules)));
        rules
    }

    pub(crate) fn current() -> Option<Self> {
        CURRENT.with(Cell::get)
    }

    /// Loads the rules again (a rule may have been turned off).
    pub(crate) fn load(self, ui: Ui) {
        leptos::task::spawn_local(async move {
            if let Some(list) = ui.report(call::<Vec<MailRule>>("list_rules", ()).await) {
                self.list.set(list);
            }
        });
    }

    /// Saves `list` as the rules; the list shows them as saved.
    pub(crate) async fn save(self, list: Vec<MailRule>) -> Result<(), String> {
        let saved = call::<Vec<MailRule>>("set_rules", RulesArgument { rules: &list }).await?;
        self.list.set(saved);
        Ok(())
    }

    /// Saves a change of the list, reporting a failure (the list stays as it was, and the
    /// rows show it so again: a switch the click flipped flips back).
    fn change(self, ui: Ui, change: impl FnOnce(&mut Vec<MailRule>)) {
        let mut list = self.list.get_untracked();
        change(&mut list);
        leptos::task::spawn_local(async move {
            if ui.report(self.save(list).await).is_none() {
                self.list.update(|_| ());
            }
        });
    }

    /// Opens the editor on `form`, a new rule.
    pub(crate) fn create(self, form: RuleForm) {
        self.editing.set(Some(Editing { index: None, form }));
    }
}

/// A rule turned off by the engine, or rules that failed on new mail: the user hears of it.
pub(crate) fn engine_problem(ui: Ui, event: &EngineEvent) {
    let text = match event {
        EngineEvent::RuleDisabled { rule, reason } => {
            format!("The rule “{rule}” was turned off: {reason}")
        }
        EngineEvent::RulesFailed { account, error } => {
            format!("The rules could not sort new mail of {account}: {error}")
        }
        _ => return,
    };
    ui.toast(NewToast::new(NoticeKind::Error, text));
    if let Some(rules) = Rules::current() {
        rules.load(ui);
    }
}

/// Runs the rules on every message in `mailbox` and says what they did.
pub(crate) fn run_on(ui: Ui, mailbox: MailboxSummary) {
    #[derive(Serialize)]
    struct Arguments {
        folder: i64,
    }
    leptos::task::spawn_local(async move {
        let Some(run) =
            ui.report(call::<RuleRun>("run_rules", Arguments { folder: mailbox.id }).await)
        else {
            return;
        };
        let toast = NewToast::new(NoticeKind::Success, run_text(&run, &mailbox.display_name));
        let window = ui.backend().with_untracked(|backend| backend.undo_window);
        match run.action.filter(|_| run.undoable && !window.is_zero()) {
            Some(action) => ui.toast_for(
                toast.with_action(ToastAction::Undo {
                    action,
                    ids: Vec::new(),
                }),
                window,
            ),
            None => ui.toast(toast),
        }
        ui.changed_locally(mailbox.account);
    });
}

/// What a run did, in words.
fn run_text(run: &RuleRun, folder: &str) -> String {
    match run.matched {
        0 => format!(
            "No rule applied to the {} messages in {folder}",
            run.checked
        ),
        1 => format!("Rules handled 1 of {} messages in {folder}", run.checked),
        matched => format!(
            "Rules handled {matched} of {} messages in {folder}",
            run.checked
        ),
    }
}

/// The name of a folder of any account, by id.
fn folder_name(ui: Ui, folder: i64) -> Option<String> {
    ui.mailboxes.with(|all| {
        all.values()
            .flatten()
            .find(|mailbox| mailbox.id == folder)
            .map(|mailbox| mailbox.display_name.clone())
    })
}

#[component]
pub(crate) fn RulesSection() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let rules = expect_context::<Rules>();
    rules.load(ui);
    let first_account = move || {
        ui.accounts
            .with_untracked(|accounts| accounts.first().map(|account| account.id.clone()))
    };
    view! {
        <h2>"Rules"</h2>
        <p class="hint">"Rules sort new mail as it arrives in an inbox, top to bottom, before you are notified. Run them on any folder from its menu. A rule runs once on a message."</p>
        <Show
            when=move || rules.list.with(|list| !list.is_empty())
            fallback=|| view! { <p class="rules-empty hint">"No rules yet."</p> }
        >
            <div class="settings-group rule-list" role="list" aria-label="Rules">
                {move || (0..rules.list.with(Vec::len)).map(|index| view! { <RuleRow index /> }).collect_view()}
            </div>
        </Show>
        <button type="button" class="settings-add" on:click=move |_| rules.create(RuleForm::new(first_account()))>
            <Icon icon=icondata::LuPlus />"Add rule"
        </button>
    }
}

/// One rule in the list.
#[component]
fn RuleRow(index: usize) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let rules = expect_context::<Rules>();
    let rule = move || rules.list.with(|list| list.get(index).cloned());
    let Some(current) = rule() else {
        return ().into_any();
    };
    let first = index == 0;
    let last = index + 1 >= rules.list.with_untracked(Vec::len);
    let name = current.name.clone();
    let detail = move || rule().map(|rule| summary(&rule, |folder| folder_name(ui, folder)));
    let problem = current.problem.clone();
    let toggle = move |event: leptos::ev::Event| {
        let on = event_target_checked(&event);
        rules.change(ui, |list| {
            if let Some(rule) = list.get_mut(index) {
                rule.enabled = on;
            }
        });
    };
    let shift = move |to: usize| rules.change(ui, |list| list.swap(index, to));
    let edit = move |_| {
        if let Some(rule) = rule() {
            let form = RuleForm::from_rule(&rule);
            rules.editing.set(Some(Editing {
                index: Some(index),
                form,
            }));
        }
    };
    let remove = move |_| {
        rules.change(ui, |list| {
            if index < list.len() {
                list.remove(index);
            }
        });
    };
    view! {
        <div class="setting-row rule-row" role="listitem" class:off=!current.enabled>
            <input type="checkbox" class="switch" aria-label=format!("Rule {name} on") prop:checked=current.enabled on:change=toggle />
            <div class="setting-text">
                <span class="setting-label">{name.clone()}</span>
                <span class="hint ellipsis">{detail}</span>
                {problem.map(|problem| view! { <span class="rule-problem"><Icon icon=icondata::LuTriangleAlert />{problem}</span> })}
            </div>
            <div class="setting-control row-buttons">
                <button type="button" class="icon-button" aria-label=format!("Move {name} up") disabled=first on:click=move |_| shift(index - 1)>
                    <Icon icon=icondata::LuArrowUp />
                </button>
                <button type="button" class="icon-button" aria-label=format!("Move {name} down") disabled=last on:click=move |_| shift(index + 1)>
                    <Icon icon=icondata::LuArrowDown />
                </button>
                <button type="button" on:click=edit>"Edit"</button>
                <button type="button" class="danger-text" on:click=remove>"Delete"</button>
            </div>
        </div>
    }
    .into_any()
}

/// "Create rule from this message…" in the reader's toolbar.
#[component]
pub(crate) fn CreateRuleButton(
    account: String,
    sender: Option<String>,
    subject: Option<String>,
) -> impl IntoView {
    let rules = expect_context::<Rules>();
    let create = move |_| {
        rules.create(RuleForm::from_message(
            &account,
            sender.as_deref(),
            subject.as_deref(),
        ));
    };
    view! {
        <div class="toolbar-group">
            <button class="icon-button" aria-label="Create rule from this message…" data-tooltip="Create rule from this message…" on:click=create>
                <Icon icon=icondata::LuListFilterPlus />
            </button>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_says_how_much_it_did() {
        let run = |checked, matched| RuleRun {
            checked,
            matched,
            ..RuleRun::default()
        };
        assert_eq!(
            run_text(&run(4, 0), "Inbox"),
            "No rule applied to the 4 messages in Inbox"
        );
        assert_eq!(
            run_text(&run(4, 1), "Inbox"),
            "Rules handled 1 of 4 messages in Inbox"
        );
        assert_eq!(
            run_text(&run(9, 3), "Work"),
            "Rules handled 3 of 9 messages in Work"
        );
    }
}
