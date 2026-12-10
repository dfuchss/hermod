//! Adding a contacts account: a CardDAV server (e.g. Nextcloud) with user name and an app
//! password. Its contacts complete addresses in the compose window.

use crate::account_dialog::AccountKindPicker;
use crate::api;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{AddedContactsAccount, NewContactsAccount};
use leptos::prelude::*;
use leptos_icons::Icon;

#[component]
pub(crate) fn ContactsAccountForm(contacts: RwSignal<bool>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let id = RwSignal::new("Contacts".to_owned());
    let url = RwSignal::new(String::new());
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let account = NewContactsAccount {
            id: id.get_untracked(),
            url: url.get_untracked(),
            username: username.get_untracked(),
            password: password.get_untracked(),
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            match api::add_contacts_account(&account).await {
                Ok(added) => {
                    ui.notify(NoticeKind::Success, added_text(&added));
                    ui.adding_account.set(false);
                }
                Err(message) => error.set(Some(message)),
            }
            busy.set(false);
        });
    };
    view! {
        <form class="dialog-body form account-form" on:submit=submit>
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuBookUser /></div>
                <div>
                    <h3>"Add account"</h3>
                    <p>"Hermod syncs your address books over CardDAV."</p>
                </div>
            </div>
            <AccountKindPicker contacts />
            <label>"Account name" <input required bind:value=id /></label>
            <ServerFields url username password />
            <FormError error />
            <div class="dialog-actions">
                <button type="button" on:click=move |_| ui.adding_account.set(false)>"Cancel"</button>
                <button type="submit" class="primary" disabled=busy>
                    {move || if busy.get() { "Adding…" } else { "Add account" }}
                </button>
            </div>
        </form>
    }
}

fn added_text(added: &AddedContactsAccount) -> String {
    match &added.keyring_error {
        Some(keyring_error) => format!(
            "Added {}. The OS keyring is unavailable ({keyring_error}); the password is kept \
             until Hermod quits.",
            added.account.id
        ),
        None => format!(
            "Added {}; its contacts now complete addresses as you type.",
            added.account.id
        ),
    }
}

#[component]
fn ServerFields(
    url: RwSignal<String>,
    username: RwSignal<String>,
    password: RwSignal<String>,
) -> impl IntoView {
    view! {
            <fieldset class="form-section">
                <legend>"Address book server"</legend>
                <label>
                    "Server address"
                    <input
                        required
                        autofocus
                        inputmode="url"
                        placeholder="https://cloud.example.org"
                        bind:value=url
                    />
                </label>
                <div class="row-fields equal">
                    <label>"User name" <input required autocomplete="username" bind:value=username /></label>
                    <label>
                        "App password"
                        <input required type="password" autocomplete="current-password" bind:value=password />
                    </label>
                </div>
                <p class="hint">
                    "The server's address is enough; Hermod finds the address books. Create an app \
                     password in your account's security settings (Nextcloud: Personal settings → \
                     Security) rather than using your login password. Connections use https only."
                </p>
            </fieldset>
    }
}

#[component]
fn FormError(error: RwSignal<Option<String>>) -> impl IntoView {
    move || {
        error.get().map(|message| {
            view! {
                <p class="form-error" role="alert">
                    <Icon icon=icondata::LuCircleAlert />
                    {message}
                </p>
            }
        })
    }
}
