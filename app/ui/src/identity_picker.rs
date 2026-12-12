//! The From picker of the compose window: a compact button with the sending identity (name,
//! subdued address, the account as a tag when there are several) that opens a list of every
//! address that can send. A select-only combobox: arrows, Home/End and typed letters move,
//! Enter or Space choose, Escape and Tab close; the list never takes the focus.

use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::AccountSummary;
use leptos::prelude::*;
use leptos::web_sys::KeyboardEvent;

/// One address that can send: an identity of an account, or the account's sender.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SendingChoice {
    /// The account and the address, see [`from_value`].
    pub(crate) value: String,
    pub(crate) name: Option<String>,
    pub(crate) email: String,
    pub(crate) account: String,
    /// New mail of the account is from this address.
    pub(crate) default: bool,
}

/// The From choices of an account: its identities, or its sender alone.
pub(crate) fn sending_choices(account: &AccountSummary) -> Vec<SendingChoice> {
    let Some(sender) = account.sender.as_deref() else {
        return Vec::new();
    };
    let named = |name: Option<&str>| {
        name.map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    if account.identities.is_empty() {
        return vec![SendingChoice {
            value: from_value(&account.id, sender),
            name: named(account.sender_name.as_deref()),
            email: sender.to_owned(),
            account: account.id.clone(),
            default: true,
        }];
    }
    account
        .identities
        .iter()
        .map(|identity| SendingChoice {
            value: from_value(&account.id, &identity.email),
            name: named(identity.name.as_deref()),
            email: identity.email.clone(),
            account: account.id.clone(),
            default: identity.default,
        })
        .collect()
}

/// A From choice's value: the account and the address.
pub(crate) fn from_value(account: &str, email: &str) -> String {
    format!("{account}\u{1f}{email}")
}

/// The account and address of a From choice's value.
pub(crate) fn split_from(value: &str) -> (String, Option<String>) {
    match value.split_once('\u{1f}') {
        Some((account, email)) => (account.to_owned(), Some(email.to_owned())),
        None => (value.to_owned(), None),
    }
}

/// The index of the choice that is preselected: the address `from` of account `selected`,
/// else that account's default address, else the first.
fn preselected(choices: &[SendingChoice], selected: &str, from: Option<&str>) -> usize {
    choices
        .iter()
        .position(|choice| {
            choice.account == selected
                && from.map_or(choice.default, |from| {
                    from.eq_ignore_ascii_case(&choice.email)
                })
        })
        .or_else(|| choices.iter().position(|choice| choice.account == selected))
        .unwrap_or(0)
}

/// The state of the open list.
#[derive(Clone, Copy)]
struct Picker {
    choices: StoredValue<Vec<SendingChoice>>,
    chosen: RwSignal<usize>,
    highlighted: RwSignal<usize>,
    open: RwSignal<bool>,
    on_choose: Callback<String>,
}

impl Picker {
    fn count(self) -> usize {
        self.choices.with_value(Vec::len)
    }

    fn show(self) {
        self.highlighted.set(self.chosen.get_untracked());
        self.open.set(true);
    }

    fn choose(self, index: usize) {
        self.open.set(false);
        if index == self.chosen.get_untracked() {
            return;
        }
        if let Some(value) = self
            .choices
            .with_value(|choices| choices.get(index).map(|choice| choice.value.clone()))
        {
            self.chosen.set(index);
            self.on_choose.run(value);
        }
    }

    fn key(self, event: &KeyboardEvent) {
        let count = self.count();
        if count == 0 {
            return;
        }
        let open = self.open.get_untracked();
        let current = self.highlighted.get_untracked();
        match event.key().as_str() {
            "ArrowDown" if open => self.highlighted.set((current + 1).min(count - 1)),
            "ArrowUp" if open => self.highlighted.set(current.saturating_sub(1)),
            "Home" if open => self.highlighted.set(0),
            "End" if open => self.highlighted.set(count - 1),
            "Enter" | " " if open => self.choose(current),
            "ArrowDown" | "ArrowUp" | "Enter" | " " => self.show(),
            // Closes the list, not the compose window.
            "Escape" if open => self.open.set(false),
            "Tab" => {
                self.open.set(false);
                return;
            }
            key if typed_character(event).is_some() => self.type_ahead(key),
            _ => return,
        }
        event.prevent_default();
    }

    /// A letter typed: the list opens on the next choice whose name or address starts with it,
    /// as in a native select.
    fn type_ahead(self, key: &str) {
        if !self.open.get_untracked() {
            self.show();
        }
        let key = key.to_lowercase();
        let count = self.count();
        let from = self.highlighted.get_untracked();
        let found = self.choices.with_value(|choices| {
            (1..=count)
                .map(|step| (from + step) % count)
                .find(|&index| {
                    choices.get(index).is_some_and(|choice| {
                        choice
                            .name
                            .as_deref()
                            .unwrap_or_default()
                            .to_lowercase()
                            .starts_with(&key)
                            || choice.email.to_lowercase().starts_with(&key)
                    })
                })
        });
        if let Some(index) = found {
            self.highlighted.set(index);
        }
    }
}

/// The character a key without Cmd, Ctrl or Alt types, if it types one (not Space).
fn typed_character(event: &KeyboardEvent) -> Option<char> {
    if event.meta_key() || event.ctrl_key() || event.alt_key() {
        return None;
    }
    let key = event.key();
    let mut characters = key.chars();
    let character = characters.next()?;
    (characters.next().is_none() && !character.is_whitespace()).then_some(character)
}

/// The From field: `selected` is the account, `from` its address (None: the default);
/// `on_choose` gets the value ([`from_value`]) of the address picked.
#[component]
pub(crate) fn IdentityPicker(
    selected: String,
    from: Option<String>,
    #[prop(into)] on_choose: Callback<String>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let accounts = ui.accounts.get_untracked();
    let choices: Vec<SendingChoice> = accounts.iter().flat_map(sending_choices).collect();
    let several = accounts
        .iter()
        .filter(|account| account.sender.is_some())
        .count()
        > 1;
    if choices.is_empty() {
        ui.notify(
            NoticeKind::Info,
            "No account can send yet: add one with an email address and SMTP server.",
        );
    }
    let start = preselected(&choices, &selected, from.as_deref());
    let picker = Picker {
        choices: StoredValue::new(choices),
        chosen: RwSignal::new(start),
        highlighted: RwSignal::new(start),
        open: RwSignal::new(false),
        on_choose,
    };
    let current = move || {
        picker
            .choices
            .with_value(|choices| choices.get(picker.chosen.get()).cloned())
    };
    let active = move || {
        picker
            .open
            .get()
            .then(|| format!("compose-from-{}", picker.highlighted.get()))
    };
    view! {
        <div class="identity-picker" class:open=move || picker.open.get()>
            <button
                type="button"
                id="compose-from"
                class="identity-button"
                role="combobox"
                aria-labelledby="compose-from-label"
                aria-haspopup="listbox"
                aria-controls="compose-from-list"
                aria-expanded=move || picker.open.get().to_string()
                aria-activedescendant=active
                disabled=move || picker.count() == 0
                on:click=move |_| if picker.open.get_untracked() { picker.open.set(false) } else { picker.show() }
                on:keydown=move |event| picker.key(&event)
                on:blur=move |_| picker.open.set(false)
            >
                {move || current().map(|choice| view! { <IdentityText choice several /> })}
                <Icon icon=icondata::LuChevronsUpDown />
            </button>
            <Show when=move || picker.open.get()>
                <IdentityList picker several />
            </Show>
        </div>
    }
}

/// Name, address and (with several accounts) the account of a choice.
#[component]
fn IdentityText(choice: SendingChoice, several: bool) -> impl IntoView {
    let (name, address) = match choice.name {
        Some(name) => (name, Some(choice.email)),
        None => (choice.email, None),
    };
    view! {
        <span class="identity-name ellipsis">{name}</span>
        {address.map(|address| view! { <span class="identity-address ellipsis">{address}</span> })}
        {several.then(|| view! { <span class="identity-account">{choice.account}</span> })}
    }
}

#[component]
fn IdentityList(picker: Picker, several: bool) -> impl IntoView {
    let rows = picker.choices.with_value(|choices| {
        choices
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, choice)| {
                let highlighted = move || picker.highlighted.get() == index;
                let chosen = move || picker.chosen.get() == index;
                view! {
                    <li
                        id=format!("compose-from-{index}")
                        role="option"
                        class="picker-option"
                        class:highlighted=highlighted
                        aria-selected=move || chosen().to_string()
                        // A pointer that moves, not mouseenter: the list opening under a
                        // resting pointer keeps the entry the keys chose.
                        on:mousemove=move |_| if picker.highlighted.get_untracked() != index { picker.highlighted.set(index) }
                        // Mousedown, not click: the button keeps its focus.
                        on:mousedown=move |event| {
                            event.prevent_default();
                            picker.choose(index);
                        }
                    >
                        <span class="picker-check">
                            <Show when=chosen><Icon icon=icondata::LuCheck /></Show>
                        </span>
                        <IdentityText choice several />
                    </li>
                }
            })
            .collect_view()
    });
    view! {
        <ul class="picker-menu" id="compose-from-list" role="listbox" aria-labelledby="compose-from-label">
            {rows}
        </ul>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(account: &str, email: &str, default: bool) -> SendingChoice {
        SendingChoice {
            value: from_value(account, email),
            name: None,
            email: email.to_owned(),
            account: account.to_owned(),
            default,
        }
    }

    #[test]
    fn from_values_carry_the_account_and_address() {
        assert_eq!(
            split_from(&from_value("work", "a@example.org")),
            ("work".to_owned(), Some("a@example.org".to_owned()))
        );
    }

    #[test]
    fn the_address_given_or_the_default_is_preselected() {
        let choices = [
            choice("work", "a@example.org", false),
            choice("work", "b@example.org", true),
            choice("home", "c@example.org", true),
        ];
        assert_eq!(preselected(&choices, "work", None), 1);
        assert_eq!(preselected(&choices, "work", Some("A@example.org")), 0);
        assert_eq!(preselected(&choices, "home", Some("x@example.org")), 2);
        assert_eq!(preselected(&choices, "gone", None), 0);
    }

    #[test]
    fn an_account_without_identities_sends_as_its_sender() {
        let account = AccountSummary {
            id: "work".to_owned(),
            username: "robin".to_owned(),
            host: "imap.example.org".to_owned(),
            sender: Some("robin@example.org".to_owned()),
            sender_name: Some(" Robin Hale ".to_owned()),
            pop3: false,
            insecure_local_test: false,
            identities: Vec::new(),
            signatures: Vec::new(),
            signature_position: hermod_protocol::SignaturePosition::default(),
        };
        let choices = sending_choices(&account);
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].name.as_deref(), Some("Robin Hale"));
        assert_eq!(choices[0].email, "robin@example.org");
        assert!(choices[0].default);
        let reading_only = AccountSummary {
            sender: None,
            ..account
        };
        assert_eq!(sending_choices(&reading_only), Vec::new());
    }
}
