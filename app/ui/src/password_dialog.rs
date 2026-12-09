//! Asks for the password of an account the keyring has none for; it is kept in memory until
//! Hermod quits.

use crate::api;
use crate::dialog::Modal;
use crate::state::Ui;
use leptos::prelude::*;
use leptos_icons::Icon;

#[component]
pub(crate) fn PasswordDialog() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let account = Memo::new(move |_| {
        ui.password_requests
            .with(|requests| requests.first().cloned())
    });
    let dismiss = move || {
        ui.password_requests.update(|requests| {
            if !requests.is_empty() {
                requests.remove(0);
            }
        });
    };
    view! {
        <Modal open=Signal::derive(move || account.with(Option::is_some)) on_close=dismiss>
            {move || account.get().map(|account| view! { <PasswordForm account/> })}
        </Modal>
    }
}

#[component]
fn PasswordForm(account: String) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let password = RwSignal::new(String::new());
    let title = format!("Password for {account}");
    let later_account = account.clone();
    let later = move |_| {
        ui.password_requests
            .update(|requests| requests.retain(|request| *request != later_account));
    };
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let account = account.clone();
        let typed = password.get_untracked();
        leptos::task::spawn_local(async move {
            ui.report(api::provide_password(&account, &typed).await);
            ui.password_requests
                .update(|requests| requests.retain(|request| *request != account));
        });
    };
    view! {
        <form class="dialog-body form" on:submit=submit>
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuKeyRound /></div>
                <div>
                    <h3>{title}</h3>
                    <p>"The OS keyring has no password for this account."</p>
                </div>
            </div>
            <label>
                "Password"
                <input required autofocus type="password" autocomplete="current-password" bind:value=password />
            </label>
            <p class="hint">"Hermod keeps it in memory until it quits."</p>
            <div class="dialog-actions">
                <button type="button" on:click=later>"Later"</button>
                <button type="submit" class="primary">"Connect"</button>
            </div>
        </form>
    }
}
