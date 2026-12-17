//! Asks for the password of an account the keyring has none for, or whose password the server
//! refused; it goes to the OS keyring, or stays in memory until Hermod quits when the keyring
//! refuses it. "Later" puts the request off; the sidebar footer asks again.

use crate::api;
use crate::dialog::Modal;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use leptos::prelude::*;

#[component]
pub(crate) fn PasswordDialog() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let account = Memo::new(move |_| {
        ui.password_requests()
            .with(|requests| requests.first().cloned())
    });
    let dismiss = move || {
        if let Some(account) = account.get_untracked() {
            ui.postpone_password(&account);
        }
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
    let server = LocalResource::new({
        let account = account.clone();
        move || server_of(account.clone())
    });
    let later_account = account.clone();
    let later = move |_| ui.postpone_password(&later_account);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let account = account.clone();
        let typed = password.get_untracked();
        leptos::task::spawn_local(async move {
            if let Some(Some(keyring_error)) =
                ui.report(api::provide_password(&account, &typed).await)
            {
                ui.notify(
                    NoticeKind::Info,
                    format!(
                        "The OS keyring is unavailable ({keyring_error}); the password of \
                         {account} is kept until Hermod quits."
                    ),
                );
            }
            ui.password_requests()
                .update(|requests| requests.retain(|request| *request != account));
        });
    };
    view! {
        <form class="dialog-body form" on:submit=submit>
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuKeyRound /></div>
                <div>
                    <h3>{title}</h3>
                    <p>"The OS keyring has none, or the server refused the one Hermod had. Until you type it, Hermod does not log in, so the server cannot lock the account."</p>
                </div>
            </div>
            <label>
                "Password"
                <input required autofocus type="password" autocomplete="current-password" bind:value=password />
            </label>
            <p class="hint">
                {move || {
                    server
                        .get()
                        .flatten()
                        .map(|server| format!("Your password goes to {server}. "))
                }}
                "Hermod stores it in the OS keyring; if that refuses it, Hermod keeps it in memory until it quits."
            </p>
            <div class="dialog-actions">
                <button type="button" on:click=later>"Later"</button>
                <button type="submit" class="primary">"Connect"</button>
            </div>
        </form>
    }
}

/// The server the password of `account` is sent to, as the account is configured (not as the
/// request names it): the mail server's host, or the origin of a DAV account's URL.
async fn server_of(account: String) -> Option<String> {
    if let Ok(accounts) = api::list_accounts().await
        && let Some(found) = accounts.into_iter().find(|known| known.id == account)
    {
        return Some(found.host);
    }
    let accounts = crate::dav_api::list_dav_accounts().await.ok()?;
    let found = accounts.into_iter().find(|known| known.id == account)?;
    Some(crate::status::origin_of(&found.url))
}
