//! Adding a DAV account: a CardDAV and CalDAV server (e.g. Nextcloud) with user name and an
//! app password. Its contacts complete addresses in the compose window; its calendars fill the
//! agenda and answer invitations.

use crate::account_dialog::AccountKindPicker;
use crate::api;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use crate::technical_text::technical_text;
use hermod_protocol::{AddedDavAccount, FoundDav, NewDavAccount};
use leptos::prelude::*;

/// `prefill`: a server the address search found (its URL and user name).
#[component]
pub(crate) fn DavAccountForm(contacts: RwSignal<bool>, prefill: Option<FoundDav>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let id = RwSignal::new("Cloud".to_owned());
    let sync_contacts = RwSignal::new(true);
    let sync_calendars = RwSignal::new(true);
    let found = prefill.is_some();
    let (url, username) = prefill.map_or_else(Default::default, |dav| (dav.url, dav.username));
    let (url, username) = (RwSignal::new(url), RwSignal::new(username));
    let password = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let account = NewDavAccount {
            id: id.get_untracked(),
            url: url.get_untracked(),
            username: username.get_untracked(),
            password: password.get_untracked(),
            contacts: sync_contacts.get_untracked(),
            calendars: sync_calendars.get_untracked(),
            invitations_by: hermod_protocol::InvitationsBy::default(),
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            match api::add_dav_account(&account).await {
                Ok(added) => account_added(ui, &added),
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
                    <p>"Hermod syncs your address books and calendars over CardDAV and CalDAV."</p>
                </div>
            </div>
            <AccountKindPicker contacts />
            {found.then(|| view! { <FoundNote /> })}
            <label>"Account name" <input required bind:value=id /></label>
            <ServerFields url username password />
            <SyncChoices sync_contacts sync_calendars />
            <FormError error />
            <div class="dialog-actions">
                <button type="button" on:click=move |_| ui.adding_account().set(false)>"Cancel"</button>
                <button
                    type="submit"
                    class="primary"
                    disabled=move || busy.get() || !(sync_contacts.get() || sync_calendars.get())
                >
                    {move || if busy.get() { "Adding…" } else { "Add account" }}
                </button>
            </div>
        </form>
    }
}

/// The server came from the search for the mail settings.
#[component]
fn FoundNote() -> impl IntoView {
    view! {
        <p class="found-chip">
            <Icon icon=icondata::LuSparkles />
            "Found with your mail settings — please check"
        </p>
    }
}

/// An account was added: say so, close the form and list it in the settings at once (its
/// collections follow when its first sync has found them).
fn account_added(ui: Ui, added: &AddedDavAccount) {
    ui.notify(NoticeKind::Success, added_text(added));
    ui.adding_account().set(false);
    ui.dav_accounts_changed();
}

fn added_text(added: &AddedDavAccount) -> String {
    match &added.keyring_error {
        Some(keyring_error) => format!(
            "Added {}. The OS keyring is unavailable ({keyring_error}); the password is kept \
             until Hermod quits.",
            added.account.id
        ),
        None => format!("Added {}; it syncs in the background.", added.account.id),
    }
}

/// What the account syncs: contacts, calendars or both.
#[component]
fn SyncChoices(sync_contacts: RwSignal<bool>, sync_calendars: RwSignal<bool>) -> impl IntoView {
    view! {
        <fieldset class="form-section">
            <legend>"Sync"</legend>
            <label class="check-row">
                <input type="checkbox" bind:checked=sync_contacts />
                "Contacts, to complete addresses"
            </label>
            <label class="check-row">
                <input type="checkbox" bind:checked=sync_calendars />
                "Calendars, for the agenda and invitations"
            </label>
        </fieldset>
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
                <legend>"Server"</legend>
                <label>
                    "Server address"
                    <input
                        {..technical_text()}
                        required
                        autofocus
                        inputmode="url"
                        placeholder="https://cloud.example.org"
                        bind:value=url
                    />
                </label>
                <div class="row-fields equal">
                    <label>"User name" <input {..technical_text()} required autocomplete="username" bind:value=username /></label>
                    <label>
                        "App password"
                        <input required type="password" autocomplete="current-password" bind:value=password />
                    </label>
                </div>
                <p class="hint">
                    "The server's address is enough; Hermod finds the address books and calendars. Create an app \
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
