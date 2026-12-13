//! The rule editor: a dialog over the settings (or the reader, for a rule from a message)
//! with the rule's name, accounts, conditions and actions. Saving sends the whole list.

use crate::dialog::Modal;
use crate::icon::Icon;
use crate::rule_form::{ActionForm, ActionKind, ConditionForm, Field, RuleForm};
use crate::rules::{Editing, Rules};
use crate::settings::{DialogHeading, FormFooter};
use crate::state::{NoticeKind, Ui};
use crate::technical_text::technical_text;
use hermod_protocol::{RuleMatch, TextTest};
use leptos::prelude::*;

/// The editor's dialog; placed once in the main window.
#[component]
pub(crate) fn RuleEditorDialog() -> impl IntoView {
    let rules = expect_context::<Rules>();
    let open = Signal::derive(move || rules.editing.with(Option::is_some));
    view! {
        <Modal open on_close=move || rules.editing.set(None) class="rule-dialog">
            {move || rules.editing.get().map(|editing| view! { <RuleEditor editing /> })}
        </Modal>
    }
}

/// The index in `all` of the option value `value`.
fn chosen<T: Copy>(all: &[T], value: &str) -> Option<T> {
    value
        .parse::<usize>()
        .ok()
        .and_then(|index| all.get(index).copied())
}

#[component]
fn RuleEditor(editing: Editing) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let rules = expect_context::<Rules>();
    let index = editing.index;
    let form = RwSignal::new(editing.form);
    let error = RwSignal::new(None::<String>);
    let done = move || rules.editing.set(None);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let rule = match form.with_untracked(RuleForm::to_rule) {
            Ok(rule) => rule,
            Err(message) => return error.set(Some(message)),
        };
        // By id: the list may have changed since the editor opened (a rule turned off).
        let mut list = rules.list.get_untracked();
        let at = index
            .and(Some(rule.id.as_str()))
            .filter(|id| !id.is_empty())
            .and_then(|id| list.iter().position(|known| known.id == id));
        match at {
            Some(at) => list[at] = rule,
            None => list.push(rule),
        }
        leptos::task::spawn_local(async move {
            match rules.save(list).await {
                Ok(()) => {
                    rules.editing.set(None);
                    ui.notify(NoticeKind::Success, "Rule saved");
                }
                Err(message) => error.set(Some(message)),
            }
        });
    };
    let title = if index.is_some() {
        "Edit rule"
    } else {
        "New rule"
    };
    view! {
        <form class="dialog-body form rule-editor" on:submit=submit novalidate>
            <DialogHeading icon=icondata::LuListFilter title=title text="Which mail it is for, and what happens to it." />
            {move || form.with(|form| form.problem.clone()).map(|problem| view! {
                <p class="rule-problem" role="status"><Icon icon=icondata::LuTriangleAlert />{problem}</p>
            })}
            <label>"Name"
                <input autofocus prop:value=move || form.with(|form| form.name.clone())
                    on:input=move |event| { let name = event_target_value(&event); form.update(|form| form.name = name); } />
            </label>
            <RuleAccounts form />
            <Conditions form />
            <Actions form />
            <label class="check">
                <input type="checkbox" prop:checked=move || form.with(|form| form.enabled)
                    on:change=move |event| { let on = event_target_checked(&event); form.update(|form| form.enabled = on); } />
                "Rule is on"
            </label>
            <FormFooter error done action="Save rule" />
        </form>
    }
}

/// Every account, or chosen ones.
#[component]
fn RuleAccounts(form: RwSignal<RuleForm>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let every = move || form.with(|form| form.every_account);
    let scope = move |all: bool, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || (every() == all).to_string()
                on:click=move |_| form.update(|form| form.every_account = all)>{label}</button>
        }
    };
    let accounts = move || {
        ui.accounts.get().into_iter().map(|account| {
            let id = account.id.clone();
            let checked = {
                let id = id.clone();
                move || form.with(|form| form.accounts.contains(&id))
            };
            let toggle = move |event: leptos::ev::Event| {
                let on = event_target_checked(&event);
                let id = id.clone();
                form.update(|form| {
                    form.accounts.retain(|known| *known != id);
                    if on {
                        form.accounts.push(id);
                    }
                });
            };
            view! {
                <label class="check"><input type="checkbox" prop:checked=checked on:change=toggle />{account.id.clone()}</label>
            }
        }).collect_view()
    };
    view! {
        <div class="rule-accounts">
            <span class="field-label">"Accounts"</span>
            <div class="segmented" role="group" aria-label="Accounts">
                {scope(true, "All accounts")}
                {scope(false, "Chosen accounts")}
            </div>
            <Show when=move || !every()>
                <div class="rule-account-list">{accounts}</div>
            </Show>
        </div>
    }
}

#[component]
fn Conditions(form: RwSignal<RuleForm>) -> impl IntoView {
    let mode = move |mode: RuleMatch, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || form.with(|form| form.mode == mode).to_string()
                on:click=move |_| form.update(|form| form.mode = mode)>{label}</button>
        }
    };
    view! {
        <fieldset class="form-section">
            <legend>"Conditions"</legend>
            <div class="segmented" role="group" aria-label="Match">
                {mode(RuleMatch::All, "All of them")}
                {mode(RuleMatch::Any, "Any of them")}
            </div>
            {move || (0..form.with(|form| form.conditions.len())).map(|index| view! { <ConditionRow form index /> }).collect_view()}
            <button type="button" class="add-row" on:click=move |_| form.update(|form| form.conditions.push(ConditionForm::default()))>
                <Icon icon=icondata::LuPlus />"Add condition"
            </button>
        </fieldset>
    }
}

#[component]
fn ConditionRow(form: RwSignal<RuleForm>, index: usize) -> impl IntoView {
    let read = move |read: fn(&ConditionForm) -> String| {
        move || form.with(|form| form.conditions.get(index).map_or_default(read))
    };
    let write = move |write: fn(&mut ConditionForm, String)| {
        move |event: leptos::ev::Event| {
            let value = event_target_value(&event);
            form.update(|form| {
                if let Some(condition) = form.conditions.get_mut(index) {
                    write(condition, value);
                }
            });
        }
    };
    let field = Memo::new(move |_| {
        form.with(|form| form.conditions.get(index).map(|condition| condition.field))
    });
    let set_field = move |event: leptos::ev::Event| {
        if let Some(field) = chosen(&Field::ALL, &event_target_value(&event)) {
            form.update(|form| {
                if let Some(condition) = form.conditions.get_mut(index) {
                    condition.field = field;
                }
            });
        }
    };
    let fields = Field::ALL.iter().enumerate().map(|(at, choice)| {
        let choice = *choice;
        view! { <option value=at.to_string() selected=move || field.get() == Some(choice)>{choice.label()}</option> }
    }).collect_view();
    let details = move || {
        match field.get() {
        Some(Field::Header) => view! {
            <input {..technical_text()} class="header-name" aria-label="Header field name" placeholder="List-Id" prop:value=read(|c| c.header.clone()) on:input=write(|c, v| c.header = v) />
            <TextTestFields form index />
        }.into_any(),
        Some(field) if field.is_text() => view! { <TextTestFields form index /> }.into_any(),
        Some(field) if field.is_size() => view! {
            <input type="number" min="0" class="size" aria-label="Size in KB" prop:value=read(|c| c.value.clone()) on:input=write(|c, v| c.value = v) />
            <span class="unit">"KB"</span>
        }.into_any(),
        _ => ().into_any(),
    }
    };
    view! {
        <div class="rule-line">
            <select aria-label="Condition" on:change=set_field>{fields}</select>
            {details}
            <button type="button" class="icon-button" aria-label="Remove condition"
                on:click=move |_| form.update(|form| { if index < form.conditions.len() { form.conditions.remove(index); } })>
                <Icon icon=icondata::LuX />
            </button>
        </div>
    }
}

/// The test and the text of a text condition.
#[component]
fn TextTestFields(form: RwSignal<RuleForm>, index: usize) -> impl IntoView {
    let test = move || form.with(|form| form.conditions.get(index).map(|condition| condition.test));
    let set_test = move |event: leptos::ev::Event| {
        if let Some(test) = chosen(&TextTest::ALL, &event_target_value(&event)) {
            form.update(|form| {
                if let Some(condition) = form.conditions.get_mut(index) {
                    condition.test = test;
                }
            });
        }
    };
    let tests = TextTest::ALL.iter().enumerate().map(|(at, choice)| {
        let choice = *choice;
        view! { <option value=at.to_string() selected=move || test() == Some(choice)>{choice.label()}</option> }
    }).collect_view();
    let placeholder = move || match test() {
        Some(TextTest::Wildcard) => "*@example.org",
        _ => "text",
    };
    view! {
        <select aria-label="Test" on:change=set_test>{tests}</select>
        <input {..technical_text()} class="value" aria-label="Text" placeholder=placeholder
            prop:value=move || form.with(|form| form.conditions.get(index).map_or_default(|c| c.value.clone()))
            on:input=move |event| {
                let value = event_target_value(&event);
                form.update(|form| { if let Some(condition) = form.conditions.get_mut(index) { condition.value = value; } });
            } />
    }
}

#[component]
fn Actions(form: RwSignal<RuleForm>) -> impl IntoView {
    let add = move |_| {
        form.update(|form| {
            form.actions.push(ActionForm {
                kind: ActionKind::MarkRead,
                folder: None,
            });
        });
    };
    view! {
        <fieldset class="form-section">
            <legend>"Actions"</legend>
            {move || (0..form.with(|form| form.actions.len())).map(|index| view! { <ActionRow form index /> }).collect_view()}
            <button type="button" class="add-row" on:click=add><Icon icon=icondata::LuPlus />"Add action"</button>
            <label class="check">
                <input type="checkbox" prop:checked=move || form.with(|form| form.stop)
                    on:change=move |event| { let on = event_target_checked(&event); form.update(|form| form.stop = on); } />
                "Stop processing more rules"
            </label>
        </fieldset>
    }
}

#[component]
fn ActionRow(form: RwSignal<RuleForm>, index: usize) -> impl IntoView {
    let kind =
        Memo::new(move |_| form.with(|form| form.actions.get(index).map(|action| action.kind)));
    let set_kind = move |event: leptos::ev::Event| {
        if let Some(kind) = chosen(&ActionKind::ALL, &event_target_value(&event)) {
            form.update(|form| {
                if let Some(action) = form.actions.get_mut(index) {
                    action.kind = kind;
                }
            });
        }
    };
    let kinds = ActionKind::ALL.iter().enumerate().map(|(at, choice)| {
        let choice = *choice;
        view! { <option value=at.to_string() selected=move || kind.get() == Some(choice)>{choice.label()}</option> }
    }).collect_view();
    view! {
        <div class="rule-line">
            <select aria-label="Action" on:change=set_kind>{kinds}</select>
            <Show when=move || kind.get().is_some_and(ActionKind::needs_folder)>
                <FolderChoice form index />
            </Show>
            <button type="button" class="icon-button" aria-label="Remove action"
                on:click=move |_| form.update(|form| { if index < form.actions.len() { form.actions.remove(index); } })>
                <Icon icon=icondata::LuX />
            </button>
        </div>
    }
}

/// The folder of a move or copy: one of the rule's (only) account.
#[component]
fn FolderChoice(form: RwSignal<RuleForm>, index: usize) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let account = Memo::new(move |_| form.with(|form| form.folder_account().map(str::to_owned)));
    let folder = move || form.with(|form| form.actions.get(index).and_then(|action| action.folder));
    let set_folder = move |event: leptos::ev::Event| {
        let folder = event_target_value(&event).parse::<i64>().ok();
        form.update(|form| {
            if let Some(action) = form.actions.get_mut(index) {
                action.folder = folder;
            }
        });
    };
    move || match account.get() {
        None => {
            view! { <span class="hint">"Choose one account to pick a folder."</span> }.into_any()
        }
        Some(account) => {
            let folders = ui
                .mailboxes
                .with(|all| all.get(&account).cloned().unwrap_or_default());
            view! {
                <select aria-label="Folder" on:change=set_folder>
                    <option value="" selected=move || folder().is_none()>"Choose a folder…"</option>
                    {folders.into_iter().map(|mailbox| {
                        let id = mailbox.id;
                        view! { <option value=id.to_string() selected=move || folder() == Some(id)>{mailbox.display_name}</option> }
                    }).collect_view()}
                </select>
            }.into_any()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_chosen_by_their_index() {
        assert_eq!(chosen(&Field::ALL, "3"), Some(Field::Header));
        assert_eq!(chosen(&Field::ALL, "99"), None);
        assert_eq!(chosen(&TextTest::ALL, "x"), None);
    }
}
